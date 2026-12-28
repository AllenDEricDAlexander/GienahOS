//! Reusable motor H-bridge and actuator mapping helpers.

pub mod tb6612;

pub use tb6612::{Tb6612BridgeMap, Tb6612ChannelConfig, Tb6612DualOutput};
