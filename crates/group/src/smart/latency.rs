use std::sync::Arc;
use std::time::Duration;

use super::{SITE_TTL, Settings, Stamp};

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Delay(u64);

impl Delay {
    fn measured(elapsed: Duration) -> Self {
        Self(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX))
    }

    fn millis(self) -> f64 {
        self.0 as f64 / 1_000_000.0
    }

    fn slow(self, reference: Self, tolerance: u16) -> bool {
        // The first RFC 6298 estimate is R + 4(R/2). Compare before rounding to milliseconds.
        reference.0 != 0
            && self.0 > reference.0.saturating_mul(3)
            && self.0 - reference.0 > u64::from(tolerance) * 1_000_000
    }
}

pub(super) struct SlowDials {
    members: u64,
    site: Arc<str>,
    last: Delay,
    at: Stamp,
    confirmed: Option<(Delay, Stamp)>,
}

impl SlowDials {
    fn observe(
        slot: &mut Option<Box<Self>>,
        now: Stamp,
        site: &Arc<str>,
        members: u64,
        delay: Delay,
        interval: Duration,
    ) -> bool {
        let Some(last) = slot
            .as_mut()
            .filter(|last| last.members == members && now.since(&last.at) < interval)
        else {
            *slot = Some(Box::new(Self {
                members,
                site: site.clone(),
                last: delay,
                at: now,
                confirmed: None,
            }));
            return false;
        };
        let independent = last.site != *site;
        if independent {
            last.confirmed = Some((delay.min(last.last), now));
            last.site = site.clone();
        }
        last.at = now;
        last.last = delay;
        independent
    }

    pub fn floor(
        &self,
        members: Option<u64>,
        now: Stamp,
        interval: Duration,
    ) -> Option<(f64, Duration)> {
        let (delay, confirmed) = self.confirmed?;
        let age = now.since(&confirmed);
        (Some(self.members) == members && age < interval).then(|| (delay.millis(), interval - age))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Measure {
    Dial,
    Reply,
}

#[derive(Default)]
struct History {
    best: Delay,
    last_slow: Delay,
    pair: Delay,
}

impl History {
    fn add(&mut self, delay: Delay, tolerance: u16) {
        if delay.0 != 0 && (self.best.0 == 0 || delay < self.best) {
            self.best = delay;
        }
        let slow = if delay.slow(self.best, tolerance) {
            delay
        } else {
            Delay::default()
        };
        self.pair = self.last_slow.min(slow);
        self.last_slow = slow;
    }
}

#[derive(Clone, Copy)]
pub(super) struct Trial {
    measure: Measure,
    reference: Delay,
}

enum Phase {
    Watching { dial: History, reply: History },
    Trying(Trial),
}

pub(super) struct SiteLatency {
    members: u64,
    since: Stamp,
    first_flow: u64,
    pub probe_ms: Option<u16>,
    phase: Phase,
}

impl SiteLatency {
    pub fn new(members: u64, now: Stamp, first_flow: u64, trial: Option<Trial>) -> Self {
        Self {
            members,
            since: now,
            first_flow,
            probe_ms: None,
            phase: trial.map_or_else(Self::watch, Phase::Trying),
        }
    }

    fn watch() -> Phase {
        Phase::Watching {
            dial: History::default(),
            reply: History::default(),
        }
    }

    pub fn current(&self, members: Option<u64>, now: Stamp) -> bool {
        Some(self.members) == members && now.since(&self.since) < SITE_TTL
    }

    pub fn accepts(&self, id: u64, members: Option<u64>, now: Stamp) -> bool {
        id >= self.first_flow && self.current(members, now)
    }

    pub fn dial(
        &mut self,
        now: Stamp,
        site: &Arc<str>,
        elapsed: Duration,
        slot: &mut Option<Box<SlowDials>>,
        settings: &Settings,
    ) -> bool {
        let delay = Delay::measured(elapsed);
        self.observe(Measure::Dial, delay, settings.tolerance_ms);
        let slow = self.probe_ms.is_some_and(|ms| {
            delay.slow(
                Delay::measured(Duration::from_millis(ms.into())),
                settings.tolerance_ms,
            )
        });
        if !slow {
            return slot.take().is_some_and(|dials| {
                dials
                    .floor(Some(self.members), now, settings.half_life)
                    .is_some()
            });
        }
        SlowDials::observe(slot, now, site, self.members, delay, settings.half_life)
    }

    pub fn reply(&mut self, elapsed: Duration, tolerance: u16) {
        self.observe(Measure::Reply, Delay::measured(elapsed), tolerance);
    }

    fn observe(&mut self, measure: Measure, delay: Delay, tolerance: u16) {
        if let Phase::Trying(trial) = self.phase {
            if trial.measure != measure || delay.slow(trial.reference, tolerance) {
                return;
            }
            self.phase = Self::watch();
        }
        if let Phase::Watching { dial, reply } = &mut self.phase {
            match measure {
                Measure::Dial => dial.add(delay, tolerance),
                Measure::Reply => reply.add(delay, tolerance),
            }
        }
    }

    pub fn slowdown(&self, members: Option<u64>, now: Stamp) -> Option<(Trial, f64)> {
        let Phase::Watching { dial, reply } = &self.phase else {
            return None;
        };
        let (measure, history) = if dial.pair > reply.pair {
            (Measure::Dial, dial)
        } else {
            (Measure::Reply, reply)
        };
        if history.pair.0 == 0 || !self.current(members, now) {
            return None;
        }
        Some((
            Trial {
                measure,
                reference: history.best,
            },
            history.pair.millis(),
        ))
    }
}
