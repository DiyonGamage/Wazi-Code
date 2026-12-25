//! Egress helpers shared by the desktop app:
//!
//! - [`proxy`]: parse, redact and format user-supplied proxy URLs (`http`, `https`,
//!   `socks5`, `socks5h`).
//! - [`pool`]: proxy pools (one URL per line or a `{session}` template) for per-exit rotation.
//! - [`gateway`]: a stable loopback HTTP proxy gateway that forwards `CONNECT` tunnels and plain
//!   HTTP requests through an upstream HTTP(S) or SOCKS5 proxy whose address can be swapped
//!   without restarting the bundled engine, while draining old idle tunnels.
//! - [`bridge`]: a loopback HTTP proxy that forwards `CONNECT` tunnels and plain absolute-URI
//!   HTTP requests through an upstream SOCKS5 proxy, so the bundled engine only ever needs
//!   `HTTP_PROXY=http://127.0.0.1:<port>`.
//! - [`ledger`]: a persistent bucket/candidate health ledger for egress-bucket quota limits,
//!   IP reputation blocks and per-candidate transport cooldowns.
//! - [`wireguard`]: validate a user-supplied WireGuard `.conf` (full-tunnel) and derive its
//!   tunnel/service name.
//! - [`tor`]: talk to Tor's control port (`AUTHENTICATE` + `SIGNAL NEWNYM`), trying a password,
//!   empty authentication, then cookie files.

pub mod bridge;
pub mod gateway;
pub mod ledger;
pub mod pool;
pub mod proxy;
pub mod tor;
pub mod wireguard;
