//! CloudNProxy `/api/v1` HTTP API、认证与 SSE 服务。

pub mod auth;
pub mod cors;
pub mod dto;
pub mod error;
pub mod json;
pub mod mapping;
pub mod sse;
pub mod static_files;
pub mod timefmt;
pub mod trusted_proxy;

mod routes;
mod routes_core;
mod server;

#[cfg(test)]
mod http_tests;

pub use error::{ApiError, Problem};
pub use server::{build_router, start, AppState, ServerHandle};
pub use trusted_proxy::TrustedProxies;

pub const API_VERSION: &str = "v1";
