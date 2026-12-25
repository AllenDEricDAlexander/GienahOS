//! Gienah Node management console.
mod auth;
mod routes;
mod runtime;

#[path = "../../assets/ui_assets.rs"]
pub mod ui_assets;

pub use routes::{handle_http_request, HttpAction};
pub use runtime::HttpRuntime;
