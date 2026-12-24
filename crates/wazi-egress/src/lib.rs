//! Zero-dependency egress helpers shared by the desktop app:
//!
//! - [`proxy`]: parse, redact and format user-supplied proxy URLs (`http`, `https`,
//!   `socks5`, `socks5h`).
//! - [`bridge`]: a loopback HTTP proxy that forwards `CONNECT` tunnels and plain absolute-URI
//!   HTTP requests through an upstream SOCKS5 proxy, so the bundled engine only ever needs
//!   `HTTP_PROXY=http://127.0.0.1:<port>`.
//! - [`wireguard`]: validate a user-supplied WireGuard `.conf` (full-tunnel) and derive its
//!   tunnel/service name.
//! - [`tor`]: talk to Tor's control port (`AUTHENTICATE` + `SIGNAL NEWNYM`), trying a password,
//!   empty authentication, then cookie files.

pub mod bridge;
pub mod proxy;
pub mod tor;
pub mod wireguard;
