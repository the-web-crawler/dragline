//! Dragline core.
//!
//! The pieces, bottom up:
//!
//! * [`wire`]: one encrypted *link* (Noise XX over any byte stream).
//! * [`session`]: the per-peer session that outlives links. Reliable messages are
//!   numbered, acknowledged and replayed on whichever link is alive, so a Wi-Fi to
//!   cellular switch loses nothing.
//! * [`ladder`]: every way of reaching a peer, ranked, raced, and re-probed so the
//!   session climbs back to the best rung when it returns.
//! * [`node`]: identity, the paired-device store, listeners, discovery, pairing.
//! * [`fs`]: the file service both ends run.

pub mod discovery;
pub mod fs;
pub mod identity;
pub mod ladder;
pub mod msg;
pub mod net;
pub mod node;
pub mod pairing;
pub mod relay;
pub mod session;
pub mod store;
pub mod wire;

pub use msg::{Class, Msg};
pub use node::{Event, LinkInfo, Node, NodeConfig, PeerInfo};
pub use store::Kind;

/// Default TCP port a node listens on.
pub const DEFAULT_PORT: u16 = 47120;
/// UDP port for LAN beacons.
pub const BEACON_PORT: u16 = 47121;
/// Phone-side loopback port that `adb reverse` maps to the desktop (the USB rung).
pub const USB_PORT: u16 = 47122;
/// Default port of a relay.
pub const RELAY_PORT: u16 = 47123;
/// Wire protocol version, sent in the link hello.
pub const PROTOCOL: u32 = 1;
