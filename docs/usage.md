# Using Concord

## Building

Concord is built from source. The Rust toolchain is pinned in `rust-toolchain.toml` and installed by `rustup` on
first use. Run cargo from the repository root:

```sh
cargo build --release -p concord-desktop
```

The executable is written to `target/release/concord` (`concord.exe` on Windows). A release build uses link-time
optimisation and takes several minutes.

On Windows the build compiles BoringSSL from source and also needs:

- CMake, the MSVC build tools and LLVM (for `libclang`);
- NASM on x86_64;
- `clang-cl` and Ninja on ARM64.

The Tailscale node is a Go library the build makes with the executable: cargo leaves it in the build's `OUT_DIR`,
and `cargo xtask dist` puts it beside the core. It needs the Go release named by the `toolchain`
line of `crates/tsnet/go/go.mod` and a C compiler for cgo (clang on macOS, MinGW on Windows). Without them the build
warns and Concord runs without Tailscale.

Android's `libconcord.so` is built by the embedding application with the Android NDK.

## Running

```sh
concord run -c config.yaml
```

Concord loads the profile, opens the listeners it declares (`mixed-port`, `port`, `socks-port`, `redir-port`,
`tproxy-port`, `tun`, `listeners`, `tunnels`, `ss-config`, `vmess-config`) and logs to standard error at the profile's
`log-level`. Ctrl-C or SIGTERM stops it. `-f` is accepted for `-c`, as mihomo spells it.

TUN needs the privileges the platform requires to create a device and change routes.

### Running As A Server

A profile whose `listeners` declare protocol servers runs as a server with the same command; there is no separate
mode. A minimal Shadowsocks and VMess server:

```yaml
log-level: info
listeners:
  - name: ss-in
    type: shadowsocks
    port: 8388
    cipher: 2022-blake3-aes-128-gcm
    password: <base64 key of 16 bytes>
  - name: vmess-in
    type: vmess
    port: 10086
    certificate: certs/server.crt
    private-key: certs/server.key
    users:
      - username: alice
        uuid: <uuid>
rules:
  - MATCH,DIRECT
```

`listen` defaults to every address, as in mihomo, and `allow-lan` does not narrow a named listener. `certificate`,
`private-key` and `ech-key` take inline PEM or a path inside the home directory (watched and reloaded automatically
when the file changes); a path that leaves it or goes through a
symbolic link is refused, as provider paths are. Compatible `ECH KEYS` PEM keypairs for `ech-key` can be generated
with `mihomo generate ech-keypair <public_name>`. For automatic ECH retry (`retry_configs`) to work on clients that
consume `retry_configs` (such as Concord and sing-box; mihomo does not consume `retry_configs`) when holding a stale
ECH config, the listener's `certificate` must also cover that `public_name` (for example as a Subject Alternative
Name), because the client verifies the outer handshake certificate against `public_name` before accepting the
server's `retry_configs`. Rules see each connection's listener as `IN-NAME` and its user as
`IN-USER`; a listener's `proxy` or `rule` sends its connections to that node or sub-rule. A port that cannot be bound
is logged and tried again on the next reload while the other ports serve. [compatibility.md](compatibility.md)
lists the types and options served.

The server is the `concord` executable built as in [Building](#building); no separate server package is released.
`-d` sets the home directory the certificate paths and provider files are read from, and SIGHUP reloads the profile
as below. Ports below 1024 need the privilege the platform asks for, `CAP_NET_BIND_SERVICE` on Linux.

### Checking A Profile

```sh
concord -t -c config.yaml
```

Loads the profile without running it and prints what applying it would report as JSON,
`{"warnings": [{"level", "code", "path", "message"}]}`, where `level` is `warning` for what changes behaviour and
`info` for the rest, or `{"error": "..."}` with exit status 1 when it does not load. An entry about one profile key
also names it in `key`, which for a DNS upstream carries its index. One about a node or listener has `subject`
(`{"kind", "name"}`), whose name opens `message`; any other entry has none. `--android` checks it as the Android build
loads it. While `mitm` is enabled, each of its lines that cannot be
read is skipped and reported (`mitm_line`, with the line of the profile); jq and cron expressions, scripts and the
files a line names are checked when the section is applied.

### Reloading

On macOS and Linux, SIGHUP reads the profile again. A profile that fails validation leaves the running configuration
in place, and the error is logged.

## Smart Groups

Use a `smart` group to pick a member for new connections from both URL tests and recent traffic. For example,
this group prefers `East` by dividing its delay by 1.5. Replace the member names and test URL with your own.

```yaml
proxy-groups:
  - name: Auto
    type: smart
    proxies: [East, West]
    url: https://example.org/
    interval: 300
    tolerance: 20
    policy-priority: '^East$:1.5'
```

The dashboard's `now` shows the first choice for a new site. Lower scores win. The group starts with the median
successful probe delay, applies the priority factor and adds a penalty for failures. It keeps the previous choice
while it is within `tolerance` milliseconds of the best. Selecting a member manually pins it until you clear the
selection or the member is ejected. The dashboard shows the pin as `fixed`.

- **Slow connections across sites.** Two consecutive slow TCP dials through the same member to different sites
  raise its delay to at least the shorter of the two times, before applying the priority factor. Each dial must
  succeed, take more than three times the probe delay and exceed it by more than `tolerance`. A normal dial clears
  the correction. It also expires after one `interval` without fresh confirmation (300 seconds without a schedule).
  This affects both new TCP sites and UDP.
- **One slow site.** TCP remembers a member for an hour after each use, by registrable domain or destination IP.
  Faster probes elsewhere alone leave it there. If two dials in a row or two TLS first responses in a row exceed
  both thresholds above against the site's best time on that member, the next connection can try the default or
  runner-up. The group takes the shorter of the two slow times and divides it by the current member's priority
  factor. The alternative's score must beat that value by more than `tolerance`. If the new member is also slow,
  the site stops trying alternatives for slowness until that same measure recovers. UDP keeps no per-site history.

A dial or first response counts only while the site keeps the same binding to that member from the start of
the dial. A retry or a manual pin can use a member outside that binding. When the user-space TUN stack takes
over a connection, its byte totals confirm a response without giving the group a first-response time.
Existing connections keep running. Learning stays in memory and resets on a network or membership change.
If two providers use the same member name, the group skips latency learning for that name. Give members unique
names to let the group learn from each one. Transfer speed after the first byte has no effect.
See [compatibility](compatibility.md) for unsupported model and data collection options.

## The Home Directory

The home directory (`-d`, default `~/.config/concord`) holds:

- `config.yaml`, the working copy of the profile, which Concord replaces with the `-c` file on every start and
  reload. Edit the `-c` file, not this copy;
- provider caches;
- geodata.

### Geodata

`GEOIP` reads `Country.mmdb` (or `geoip.metadb`), `IP-ASN` reads `ASN.mmdb` and `GEOSITE` reads `GeoSite.dat` from
the home directory. A file that a rule needs and the directory lacks is downloaded from the profile's `geox-url`,
which defaults to the `MetaCubeX/meta-rules-dat` releases. Files placed there beforehand are used as they are.

## Dashboards

The profile's `external-controller` and `secret` serve the Clash REST API, so dashboards such as metacubexd, zashboard
and yacd connect as they do to other Clash cores. [compatibility.md](compatibility.md) lists the endpoints that differ.

## Embedding

An application can run Concord as a child process on desktop or load `libconcord.so` on Android, and drive it through
the JSON-RPC 2.0 API described in [`schema/api.json`](../schema/api.json): configuration, connections, traffic, logs
and DNS queries, with cancellation and live streams.

## MITM Resource Limits

When `mitm.enable` is true, Concord uses the same defaults on every platform. Any field set to a positive value
under `mitm.limits` overrides the default; zero or less keeps it.

| Setting | Default | Notes |
| --- | --- | --- |
| `script-concurrency` | `4` | Engine-wide script concurrency shared by HTTP, task, and hook scripts (Surge runs 2 at a time) |
| `max-body-size` (`B`) | `10 MiB` | Surge's macOS `max-size` default; responses over `max-size` pass through untouched (original encoding and bytes) unless a module sets `max-size`. A request body rewrite follows Surge instead: it reads up to 32 MiB and the exchange fails past that, and a chunked or `Expect: 100-continue` request is not rewritten |
| `body-buffer` | `80 MiB` (`2 * C * B`) | Shared request/response body permit pool |
| `script-memory` | `480 MiB` (`12 * C * B`) | Total live QuickJS heap pool; per-slot runtime limit is `script-memory / script-concurrency` (`12 * B`, `120 MiB`). Scripts are compiled to bytecode as a config loads, outside this pool, at most two compile runtimes at a time (each capped at the candidate single-slot size, from trusted user-installed modules) |
| `capture-entries` | `2000` | Maximum retained HTTP capture records |
| `capture-bytes` | `64 MiB` | Capture body byte cap |
| `certificate-cache` | `1024` | Forged leaf certificate LRU capacity |
| `max-sessions` | `0` (unbounded) | Maximum concurrent decrypted TLS sessions |

Fixed MITM script and UI product limits across both platforms:

- Persistent script store total cap (`$persistentStore`): `8 MiB` of live keys and values; the JSON file that holds them can be larger.
- Persistent script store per-value cap (`$persistentStore.write`): `4 MiB` on both desktop and Android (Surge documents `4 MB` on iOS and `32 MB` on Mac).
- Maximum per-request/response script timeout: `60 s` (default `5 s`).
- Maximum cron/event/generic task script timeout: `3600 s`.
- Maximum `console.log` lines retained for manual script run output: `200`.

Body buffering and jq:

- Body buffering and rewriting: wire bytes are copied into one buffer, decoded once the wire body is all in, and
  rewritten into a bounded replacement. An engine-wide FIFO `BodyPool` shared across MITM reloads enforces `body-buffer` (`2 * C * B`) dynamically without per-generation overlap; each admitted body reserves `Content-Length` (when known and unencoded) or `max-body-size` at admission and tops up incrementally via `BodyLease::ensure` to the largest sum of the buffers alive at once (wire frames, decoded text, rewrite input and output). A body that already holds budget never queues for more; when the pool cannot give it at once, the body passes on as it came. The body of an uncompressed message is one copy that the rewrite, the script and the wire share. A script takes its body as a value in its own heap, which `script-memory` bounds, and a `$httpClient` response stays charged until the script engine has it. Text that is not UTF-8 is repaired in a copy charged to the pool; when the pool has no room the script is skipped, and, as after any script failure, a message whose body was decoded for it goes on compressed as it came, under its `Content-Encoding`. The buffers a TLS ClientHello is read into are charged to the same pool; when it has no room, the connection is relayed undecrypted, so a very small or full `body-buffer` decrypts no TLS (a browser's ClientHello takes a few KiB of free room; the two buffers MITM grows for the largest accepted take 128 KiB). Request-phase permits release once the outbound request finishes sending instead of lingering across a streaming response, a prefix collected from a body that turns out not to fit keeps its permits until it has been handed on or dropped, and rewrite `Overflow`/`Timeout` fallbacks retain raw-frame permits until both the worker and wire transmission complete (discarding partial rewrites, bypassing downstream body processing in that direction, and forwarding the original wire bytes, `Content-Encoding`, length or chunked framing, and trailers untouched, though DATA frames already collected may be joined, hop-by-hop fields go as on any message, a `Content-Encoding` that `Connection` names among them, and a `Trailer` declaring fields that never came goes). The optional gzip header fields are held outside the pool, each below 64 KiB: the extra field is allocated at its declared length as soon as that length is read, before its bytes arrive. Transport `Bytes` retention after `poll_frame`, backing-capacity headroom and enlarged script outputs are outside the pool's account.
- jq evaluation:
  - Remote JSON nesting depth is pre-scanned in `O(n)` time and `O(1)` stack on every JSON parse entry point (outer body input and native `fromjson`), matching `serde_json`'s default depth boundary (`128`: up to `127` nested containers accepted, `128` rejected). Native `fromjson` streams lazily and stops on the first parse error. A filter's output nested `128` deep or more passes the body on as it came, since `jaq-json` serializes by recursion.
  - jq runs on a dedicated `"mitm-jq"` thread with an explicit `8 MiB` stack (analogue to the Linux/macOS default main-thread stack) so Tokio worker stack configuration cannot cause recursion overflow. Concurrent jq threads (including timed-out evaluations still unwinding) are bounded engine-wide to `script-concurrency` (`C`), and their parse trees share `128 MiB`, estimated from the body before a thread starts (its bytes, plus `80 B` a value, `128 B` an object and `48 B` a member); a body whose estimate is larger than the whole share runs alone. Requests unable to get a slot and room within the body wait window bypass untouched.
  - Untrusted remote JSON input is bounded by `max-body-size` (`B`, matching Surge's `body-json-jq` over full `max-size`), with no separate jq input cap; the process memory watchdog provides the backstop. The `128 MiB` share covers the parse tree of the body as it arrives (`jaq-json 2.0.3`). Outside it are what `fromjson` parses out of a string, the spare room a long string with escapes can keep (as much again as its text), the spare room of arrays and objects that have just grown, a body an earlier rule of the same chain grew, serialization into the capped output (`jaq-json` formats a `BigInt` into a temporary string before the cap can refuse it), and allocator-size-class / full-concurrency whole-process bounds.
  - Filter-constructed intermediates come from trusted user-installed module configurations (`jaq-core 3.1.2` provides no memory hook). The rewrite timeout (`5 s`) only abandons waiting and forwards the original body immediately; the evaluation thread runs to completion and holds its `BodyLease` permits, its `jq` concurrency slot and its share of the `128 MiB` until it exits.

Fixed MITM certificate and connection limits:

- Forged leaf certificates are valid for `45` days from issue, or until the CA expires if that is sooner, backdated `1 h` so a client whose clock runs up to an hour slow still accepts them, and are reissued once `15` days old or when the device clock is set back before their issue. That is short enough for apps built on Chromium or Cronet, YouTube among them, which hold a CA in Android's system store to the lifetime limit of public certificates. A generated CA is valid for `10` years. A client that connects again may resume its TLS session with MITM, which keeps up to `256` such sessions for each CA; a replaced CA or a reissued certificate takes a full handshake, and whether the connection is decrypted is decided anew each time. Applying a profile (a module update that changes content included), turning MITM off and replacing the CA drop those sessions; stopping and starting the proxy, or a change of `mitmTrustedCa` alone, keeps them. A client that has stopped trusting the CA may go on resuming until then: apply the profile again or restart the Concord process to have it check a certificate, or turn MITM off to stop decrypting.
- A connection MITM covers is relayed as is, undecrypted, when its first byte takes over `5 s` to arrive, or the rest of its TLS ClientHello (or the start of its HTTP request) another `10 s`.
- Connecting to the upstream and completing its TLS handshake is given `15 s`, past which the connection is relayed as is; the client's TLS handshake that follows, including signing its leaf, is given another `15 s`, past which the connection is closed.
- A decrypted HTTP/1.1 or HTTP/2 client connection is closed after `30 s` with no request under way; a request head still arriving counts as idle, so a client sending one slowly is closed too. HTTP/2 connections used to stay open up to `5 min` idle; a client opens a new one when it next sends a request.
- A decrypted connection with a request under way is not closed for lack of progress, since a silent long poll or event stream looks the same as a stalled one. It holds its `max-sessions` slot until either side or MITM ends it; connections past the limit are relayed undecrypted.
- `$httpClient` follows up to `20` redirects, as browsers do, turning only a `POST` into a `GET` on `301` and `302`; its `timeout` (default `5 s`) bounds the whole request, the upstream TLS handshake included. A `timeout` below `300` is in seconds, as in Surge; `300` or more is in milliseconds, as in Loon.

MITM memory pressure levels, reported by the host through `core.setPressure` or raised by the memory watchdog; each
level adds to the ones below it, and new work runs again once the level is back down. A level the host reports holds
for 60 s from the last such report; a lower one, `0` included, does not lift it sooner.

- `1`: no HTTP, cron or event script starts, nor one run by hand. An HTTP request or response goes on unchanged, a
  cron or event run is skipped rather than put off, and a script run by hand answers with the reason. `SCRIPT` rules
  and `dns` scripts run at every level, since skipping one could route around what it rejects.
- `2`: bodies are not rewritten, and capture keeps none, dropping those it holds.
- `3`: new connections are not intercepted.
