pub mod auth;
pub mod capture;
pub mod client;
pub mod mcp;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const SERVER_NAME: &str = "shardx-zero-cdp-mcp";
