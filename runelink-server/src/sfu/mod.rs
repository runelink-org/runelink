//! The SFU, which forwards the media of calls between their participants, and
//! this host's connection to it.
//!
//! The SFU is a process of its own, `runelink-server sfu`, so that parsing
//! media from the internet can't crash the host. It connects to its host at
//! `/internal/sfu` and does what the host tells it (see [`protocol`]). It
//! knows nothing of users or channels, and the host never sees media.
//!
//! - [`link`] is the host's side: it runs the process and talks to it.
//! - [`process`] is the process: its sockets, and its connection to the host.
//! - [`forwarder`] decides what to do with each packet, without any I/O.
//! - [`audio`] is what forwarding needs to know about audio packets.

mod audio;
mod forwarder;
mod link;
mod process;
mod protocol;

pub use forwarder::CONNECT_TIMEOUT;
pub use link::{SfuEvent, SfuEvents, SfuLink, connect, run_local};
pub use process::run;
pub use protocol::{JoinClaims, MediaEvent};
