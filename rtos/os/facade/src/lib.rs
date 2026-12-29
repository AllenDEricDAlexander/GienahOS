//! Board-facing compatibility imports. New libraries can depend on
//! gienah-os-core without pulling in a board, shell or product policy.
#![cfg_attr(not(test), no_std)]
#[cfg(test)]
extern crate alloc;

pub use gienah_drivers as drivers;
#[cfg(feature = "iot-base")]
pub use gienah_iot_node as iot;
pub use gienah_os_core::*;
#[cfg(any(test, feature = "shell"))]
pub use gienah_service::shell;

#[cfg(feature = "demo")]
#[path = "../../../../embedded/examples/telemetry/mod.rs"]
pub mod demo;
#[cfg(any(feature = "qemu", test))]
#[path = "../../../sim/mod.rs"]
pub mod qemu_sim;
pub mod runtime;

#[cfg(test)]
mod tests;
