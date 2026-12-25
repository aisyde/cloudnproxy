use crate::error::ApiError;
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::collections::BTreeSet;

const ALLOW_METHODS: &str = "GET, POST, PUT, PATCH, DELETE, OPTIONS";
const ALLOW_HEADERS: &str = "Authorization, Content-Type, Accept";

#[derive(Debug, Clone)]
pub struct CorsConfig {
    origins: BTreeSet<String>,
}

impl CorsConfig {
    pub fn new(origins: Vec<String>) -> Result<Self, ApiError> {
        let mut parsed = BTreeSet::new();
        for raw in origins {
            let origin = raw.trim().trim_end_matches('/').to_ascii_lowercase();
            if origin.is_empty() || origin == "*" {
                return Err(ApiError::validation("CORS origin 不能为空或通配符 *"));
            }
            let valid = origin.starts_with("http://") || origin.starts_with("https://");
            let authority = origin.split_once("://").map(|(_, rest)| rest).unwrap_or("");
            if !valid
                || authority.is_empty()
                || authority.chars().any(char::is_whitespace)
                || authority.contains(|c| matches!(c, '/' | '?' | '#'))
            {
                return Err(ApiError::validation(format!("非法 CORS origin：{raw}")));
            }
            parsed.insert(origin);
        }
        Ok(Self { origins: parsed })
    }

    fn allowed_origin<'a>(&self, headers: &'a HeaderMap) -> Option<&'a HeaderValue> {
        let value = headers.get(header::ORIGIN)?;
        let text = value.to_str().ok()?.trim_end_matches('/').to_ascii_lowercase();
        self.origins.contains(&text).then_some(value)
    }

    fn preflight_allowed(&self, headers: &HeaderMap) -> bool {
        if let Some(method) = headers.get("access-control-request-method") {
            let Ok(method) = method.to_str() else {
                return false;
            };
            if !matches!(
                method.to_ascii_uppercase().as_str(),
                "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS"
            ) {
                return false;
            }
        }
        if let Some(headers) = headers.get("access-control-request-headers") {
            let Ok(list) = headers.to_str() else {
                return false;
            };
            let allowed = ["authorization", "content-type", "accept"];
            if list
                .split(',')
                .map(|item| item.trim().to_ascii_lowercase())
                .any(|item| !item.is_empty() && !allowed.contains(&item.as_str()))
            {
                return false;
            }
        }
        true
    }
}

pub async fn cors_middleware(
    state: CorsConfig,
    request: Request<Body>,
    next: Next,
) -> Response {
    if request.method() == Method::OPTIONS {
        let Some(origin) = state.allowed_origin(request.headers()) else {
            return StatusCode::NO_CONTENT.into_response();
        };
        if !state.preflight_allowed(request.headers()) {
            let mut response = ApiError::forbidden("forbidden", "CORS 预检不被允许").into_response();
            apply_headers(response.headers_mut(), origin);
            return response;
        }
        let mut response = StatusCode::NO_CONTENT.into_response();
        apply_headers(response.headers_mut(), origin);
        response.headers_mut().insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("600"),
        );
        return response;
    }

    let origin = state.allowed_origin(request.headers()).cloned();
    let mut response = next.run(request).await;
    if let Some(origin) = origin {
        apply_headers(response.headers_mut(), &origin);
    }
    response
}

fn apply_headers(headers: &mut HeaderMap, origin: &HeaderValue) {
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static(ALLOW_METHODS),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(ALLOW_HEADERS),
    );
    headers.append(
        header::VARY,
        HeaderValue::from_static("Origin"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_and_invalid_origins_are_rejected() {
        assert!(CorsConfig::new(vec!["*".into()]).is_err());
        assert!(CorsConfig::new(vec!["https://console.example.com/path".into()]).is_err());
        assert!(CorsConfig::new(vec!["https://".into()]).is_err());
        assert!(CorsConfig::new(vec!["ftp://example.com".into()]).is_err());
        assert!(CorsConfig::new(vec!["HTTPS://Console.Example.com/".into()]).is_ok());
    }

    #[test]
    fn origin_comparison_is_exact() {
        let config = CorsConfig::new(vec!["https://console.example.com".into()]).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, HeaderValue::from_static("https://console.example.com"));
        assert!(config.allowed_origin(&headers).is_some());
        headers.insert(header::ORIGIN, HeaderValue::from_static("https://evil.example.com"));
        assert!(config.allowed_origin(&headers).is_none());
    }
}
