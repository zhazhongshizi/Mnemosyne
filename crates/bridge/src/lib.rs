#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod control;
pub mod http_client;
pub mod stdio_bridge;

pub use control::{BridgeError, ControlClient};
pub use http_client::{
    LoopbackHttpResponse, LoopbackRequest, UpstreamCallError, send_loopback_http_once,
};
pub use stdio_bridge::{StdioBridgeConfig, run_stdio_bridge, run_stdio_bridge_io};
