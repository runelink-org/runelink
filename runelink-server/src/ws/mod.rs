mod client_manager;
mod federation_manager;
mod handlers;
mod pools;
mod socket_loops;

pub mod error;

pub use client_manager::ClientWsManager;
pub use federation_manager::FederationWsManager;
#[cfg(test)]
pub(crate) use handlers::handle_federation_update;
pub use socket_loops::{client_ws, federation_ws};
