//! The callbacks through which `lightning-net` and `lightning-bridge` reach the application
//! layer. Both are built before `LightningService` exists, so they cannot call into it.

mod bridge;
mod control;

pub(crate) use bridge::CoreBridgeDelegate;
pub(crate) use control::CoreControlDelegate;
