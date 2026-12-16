#[cfg(unix)]
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use concord_common::sync::lock;
use concord_tun::{
    Congestion, DeviceSource, Finished, SelfExclusion, StartError, Starting, TunOptions, TunRunner,
};
use tokio::task::JoinError;

use super::Engine;
use crate::apply::Applied;
#[cfg(unix)]
use crate::error::Failure;
use crate::faults::{Service, ServiceFault};
#[cfg(unix)]
use crate::tun::{InheritedTun, TunStartError, vpn_options};
use crate::tun::{KeepOffDevice, announce, congestion_of, host_has_ipv6, options_of, start_runner};

/// Every start registers its receipt before awaiting anything, and every close waits for it.
#[derive(Default)]
pub(crate) struct TunSlot {
    runner: Option<TunRunner>,
    last: Option<Finished>,
}

impl TunSlot {
    pub(super) fn stats(&self) -> Option<concord_tun::StatsSnapshot> {
        let stats = self.runner.as_ref()?.stats().snapshot();
        self.running().then_some(stats)
    }

    fn running(&self) -> bool {
        self.runner
            .as_ref()
            .is_some_and(|runner| !runner.is_finished())
    }

    pub(crate) async fn close(&mut self) {
        if let Some(runner) = self.runner.take() {
            runner.stop().await;
        }
        if let Some(last) = &self.last {
            last.wait().await;
        }
    }

    pub(crate) async fn admit(&mut self, starting: Starting) -> Result<(), StartError> {
        self.last = Some(starting.finished());
        let runner = starting.wait().await?;
        announce(&runner);
        self.runner = Some(runner);
        Ok(())
    }
}

impl Engine {
    fn begin_tun(
        &self,
        options: &TunOptions,
        source: DeviceSource,
        congestion: Congestion,
        exclusion: Option<Arc<dyn SelfExclusion>>,
    ) -> Starting {
        start_runner(
            &self.shared.tunnel,
            &self.shared.sockets,
            options,
            source,
            congestion,
            exclusion,
            self.shared.proxy_tasks.tasks(),
        )
    }

    /// `listener.ReCreateTun`: a running device with the same settings is left alone,
    /// and a start that failed is tried again by the next call.
    pub(super) async fn reconcile_tun(&self, applied: &Applied) {
        let ipv6 = applied.general.ipv6 && host_has_ipv6(&concord_platform::interface_addrs());
        let desired = (applied.tun.clone(), applied.tun_inet4, ipv6);
        let mut slot = self.tun.lock().await;
        let same = lock(&self.tun_config).as_ref() == Some(&desired);
        if same && slot.running() {
            return;
        }
        slot.close().await;
        self.faults.set_tun(None);
        {
            let mut held = lock(&self.tun_config);
            *held = Some(desired);
        }
        if !applied.tun.enable {
            return;
        }
        let options = options_of(&applied.tun, applied.tun_inet4, ipv6);
        let congestion = congestion_of(&applied.tun.congestion_controller);
        let exclusion = Arc::new(KeepOffDevice {
            platform: self.shared.platform.clone(),
            sockets: self.shared.sockets.clone(),
            tunnel: self.shared.tunnel.clone(),
            auto_detect: applied.tun.auto_detect_interface,
        });
        let starting = self.begin_tun(&options, DeviceSource::Create, congestion, Some(exclusion));
        if let Err(err) = slot.admit(starting).await {
            let message = format!("Start TUN listening error: {err}");
            tracing::error!("{message}");
            self.faults.set_tun(Some(ServiceFault {
                service: Service::Tun,
                address: applied.tun.device.clone(),
                kind: err.kind,
                message,
            }));
        }
    }

    /// `handleStartTun`: runs TUN on a descriptor the host opened. Takes the
    /// descriptor: it is closed on every failing path. `state` is held throughout, so a
    /// shutdown or stop comes wholly before or wholly after the device and its listeners.
    /// Once admitted, the caller only waits for the outcome.
    /// A request from a lifetime that has ended, or before init, is refused.
    #[cfg(unix)]
    pub async fn start_inherited_tun(
        self: &Arc<Self>,
        fd: OwnedFd,
        tun: InheritedTun,
    ) -> Result<(), TunStartError> {
        let refused = |failure: Failure| TunStartError::Unavailable(failure.to_string());
        let ticket = self.life_ticket().map_err(refused)?;
        self.shared.sockets.protect_held().await;
        let state = self.admitted(ticket).await.map_err(refused)?;
        let engine = Arc::clone(self);
        let started = self.own.spawn_to_end_join(async move {
            {
                let mut slot = engine.tun.lock().await;
                slot.close().await;
                let (options, congestion) = vpn_options(&tun)?;
                let starting =
                    engine.begin_tun(&options, DeviceSource::Adopt(fd), congestion, None);
                slot.admit(starting).await?;
            }
            if engine.running.load(Ordering::SeqCst) {
                if state.is_some() {
                    engine
                        .shared
                        .tunnel
                        .set_status(concord_tunnel::TunnelStatus::Running);
                }
                engine.reset_resolver_connections();
                engine.route.reset(engine.is_running());
            } else {
                engine.start_admitted(&state).await;
            }
            Ok::<_, TunStartError>(())
        });
        started
            .await
            .map_err(rethrow_panic)
            .unwrap_or_else(|_| Err(refused(Failure::core("engine task aborted"))))
    }

    pub async fn stop_vpn_tun(self: &Arc<Self>) {
        let state = self.state.clone().lock_owned().await;
        let engine = Arc::clone(self);
        let stopped = self.own.spawn_to_end_join(async move {
            engine
                .shared
                .tunnel
                .set_status(concord_tunnel::TunnelStatus::Suspended);
            engine.table.close_all();
            engine.tun.lock().await.close().await;
            if engine.running.load(Ordering::SeqCst) {
                engine.stop_admitted().await;
            }
            drop(state);
        });
        if let Err(cancelled) = stopped.await.map_err(rethrow_panic) {
            tracing::warn!("stop vpn tun: {cancelled}");
        }
    }
}

fn rethrow_panic(err: JoinError) -> JoinError {
    match err.try_into_panic() {
        Ok(payload) => std::panic::resume_unwind(payload),
        Err(cancelled) => cancelled,
    }
}
