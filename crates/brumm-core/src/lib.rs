//! brumm-core: identity, contact establishment, P2P transport and storage for the brumm
//! messenger, with Olm end-to-end encryption per device pair. UIs talk to it only through [`api::Command`] / [`api::Event`] and [`node::run`].
//! See SPEC.md for the protocol.

#![forbid(unsafe_code)]

pub mod api;
mod backoff;
pub mod call;
pub mod clock;
pub mod conversation;
pub mod crypto;
mod e2ee;
pub mod group;
pub mod identity;
pub mod intro;
pub mod invite;
pub mod link;
pub mod mailbox;
pub mod node;
mod reconcile;
pub mod retention;
mod store;
mod transport;
pub mod voice;
pub mod wire;

#[cfg(target_family = "wasm")]
#[doc(hidden)]
pub use universal_time as __universal_time;

#[cfg(not(target_family = "wasm"))]
pub mod push;
