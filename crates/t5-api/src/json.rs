//! 自定义 JSON / Query 提取与参数校验，统一返回 RFC 9457 Problem Details。

use crate::dto::SpeedUrlDeleteQuery;
use crate::error::ApiError;
use axum::extract::{FromRequest, Request};
use axum::http::header;
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::time::Duration;

pub const MAX_BODY_BYTES: usize = 1024 * 1024;
const BODY_DRAIN_LIMIT: usize = 8 * 1024 * 1024;
const BODY_DRAIN_TIMEOUT: Duration = Duration::from_millis(750);

async fn drain_oversized_body(mut body: axum::body::Body, mut drained: usize) {
    let deadline = tokio::time::Instant::now() + BODY_DRAIN_TIMEOUT;
    while drained < BODY_DRAIN_LIMIT {
        let next = tokio::time::timeout_at(deadline, body.frame()).await;
        let frame = match next {
            Ok(Some(Ok(frame))) => frame,
            _ => break,
        };
        if let Ok(data) = frame.into_data() {
            drained = drained.saturating_add(data.len());
        }
    }
}

async fn read_body_limited(mut body: axum::body::Body) -> Result<axum::body::Bytes, ApiError> {
    let mut out = Vec::new();
    loop {
        match body.frame().await {
            None => return Ok(out.into()),
            Some(Err(_)) => return Err(ApiError::payload_too_large()),
            Some(Ok(frame)) => {
                let Ok(data) = frame.into_data() else {
                    continue;
                };
                if out.len().saturating_add(data.len()) > MAX_BODY_BYTES {
                    drain_oversized_body(body, out.len().saturating_add(data.len())).await;
                    return Err(ApiError::payload_too_large());
                }
                out.extend_from_slice(&data);
            }
        }
    }
}

pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, _state: &S) -> Result<Self, Self::Rejection> {
        let declared_len = req
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<usize>().ok());
        if let Some(len) = declared_len {
            if len > MAX_BODY_BYTES {
                drain_oversized_body(req.into_body(), len).await;
                return Err(ApiError::payload_too_large());
            }
        }
        let content_type_ok = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| {
                s.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            })
            .unwrap_or(false);
        if !content_type_ok {
            return Err(ApiError::malformed_json());
        }
        let bytes = read_body_limited(req.into_body()).await?;
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return Err(ApiError::malformed_json());
        }
        match serde_json::from_slice::<T>(&bytes) {
            Ok(value) => Ok(Self(value)),
            Err(err) if err.is_syntax() || err.is_eof() => Err(ApiError::malformed_json()),
            Err(_) => Err(ApiError::validation(
                "字段缺失、包含未知字段或字段类型不正确",
            )),
        }
    }
}

/// 解析 query string 为键值对，支持百分号编码与 `+` 空格。
pub fn parse_query_pairs(query: Option<&str>) -> Result<Vec<(String, String)>, ApiError> {
    let mut out = Vec::new();
    let Some(q) = query else {
        return Ok(out);
    };
    for pair in q.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let key = percent_decode(k).ok_or_else(|| ApiError::validation("查询参数编码无效"))?;
        let value = percent_decode(v).ok_or_else(|| ApiError::validation("查询参数编码无效"))?;
        out.push((key, value));
    }
    Ok(out)
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = hex_val(bytes[i + 1])?;
                let lo = hex_val(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogFilter {
    pub limit: usize,
    pub level: Option<String>,
    pub q: Option<String>,
}

pub fn parse_log_filter(query: Option<&str>) -> Result<LogFilter, ApiError> {
    let pairs = parse_query_pairs(query)?;
    let mut limit = 200usize;
    let mut level = None;
    let mut q = None;
    for (key, value) in pairs {
        match key.as_str() {
            "limit" => {
                let parsed: usize = value
                    .trim()
                    .parse()
                    .map_err(|_| ApiError::validation("limit 必须是 1-2000 的整数"))?;
                if !(1..=2000).contains(&parsed) {
                    return Err(ApiError::validation("limit 必须在 1-2000 之间"));
                }
                limit = parsed;
            }
            "level" => {
                let norm = value.trim().to_ascii_uppercase();
                if !matches!(norm.as_str(), "TRACE" | "DEBUG" | "INFO" | "WARN" | "ERROR") {
                    return Err(ApiError::validation("level 必须是 trace/debug/info/warn/error 之一"));
                }
                level = Some(norm);
            }
            "q" => q = Some(value),
            _ => return Err(ApiError::validation(format!("未知查询参数：{key}"))),
        }
    }
    Ok(LogFilter { limit, level, q })
}

pub fn parse_speed_url_delete_query(query: Option<&str>) -> Result<SpeedUrlDeleteQuery, ApiError> {
    let pairs = parse_query_pairs(query)?;
    let mut url = None;
    for (key, value) in pairs {
        match key.as_str() {
            "url" => url = Some(value),
            _ => return Err(ApiError::validation(format!("未知查询参数：{key}"))),
        }
    }
    let url = url.ok_or_else(|| ApiError::validation("缺少查询参数 url"))?;
    let chars = url.chars().count();
    if chars == 0 || chars > 2048 {
        return Err(ApiError::validation("url 长度必须在 1-2048 字符之间"));
    }
    Ok(SpeedUrlDeleteQuery { url })
}

/// 校验测速链接：仅允许 http:// 或 https://，长度不超过 2048。
pub fn validate_speed_url(raw: &str) -> Result<String, ApiError> {
    let url = raw.trim();
    let chars = url.chars().count();
    if chars == 0 || chars > 2048 {
        return Err(ApiError::new(
            axum::http::StatusCode::BAD_REQUEST,
            "invalid_speed_url",
            "测速链接不能为空且长度不能超过 2048",
        ));
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) || url.chars().any(char::is_whitespace) {
        return Err(ApiError::new(
            axum::http::StatusCode::BAD_REQUEST,
            "invalid_speed_url",
            "测速链接必须以 http:// 或 https:// 开头且不含空白字符",
        ));
    }
    Ok(url.to_string())
}

/// 判断请求是否指向内部 API 命名空间（不进入静态回退）。
pub fn is_api_path(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

/// 构造空对象 JSON（用于允许省略 body 的解析请求）。
pub fn empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde::Deserialize;

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Sample {
        #[allow(dead_code)]
        a: u32,
    }

    #[test]
    fn query_decoding_and_validation() {
        let pairs = parse_query_pairs(Some("url=https%3A%2F%2Fa.com%2F%3Fx%3D1%2B2&q=a+b")).unwrap();
        assert_eq!(pairs[0].1, "https://a.com/?x=1+2");
        assert_eq!(pairs[1].1, "a b");
        assert!(parse_query_pairs(Some("url=%ZZ")).is_err());

        assert_eq!(parse_log_filter(None).unwrap().limit, 200);
        assert_eq!(parse_log_filter(Some("limit=1")).unwrap().limit, 1);
        assert_eq!(parse_log_filter(Some("limit=2000")).unwrap().limit, 2000);
        assert!(parse_log_filter(Some("limit=0")).is_err());
        assert!(parse_log_filter(Some("limit=2001")).is_err());
        assert!(parse_log_filter(Some("limit=abc")).is_err());
        assert!(parse_speed_url_delete_query(Some("url=https%3A%2F%2Fexample.com")).is_ok());
        assert!(parse_speed_url_delete_query(None).is_err());
        assert!(parse_speed_url_delete_query(Some("url=")).is_err());
        let long_url = format!("url={}", "a".repeat(2049));
        assert!(parse_speed_url_delete_query(Some(&long_url)).is_err());
        let max_url = format!("url={}", "a".repeat(2048));
        assert!(parse_speed_url_delete_query(Some(&max_url)).is_ok());

        assert_eq!(parse_log_filter(Some("level=info")).unwrap().level.as_deref(), Some("INFO"));
        assert_eq!(parse_log_filter(Some("level=Warn")).unwrap().level.as_deref(), Some("WARN"));
        for bad in ["level=", "level=WARNING", "level=bogus", "level=   "] {
            assert!(parse_log_filter(Some(bad)).is_err(), "{bad} 应返回 400");
        }
    }

    #[test]
    fn speed_url_rules() {
        assert!(validate_speed_url("https://example.com/a").is_ok());
        assert!(validate_speed_url("ftp://example.com/a").is_err());
        assert!(validate_speed_url("javascript:alert(1)").is_err());
        assert!(validate_speed_url(&format!("https://example.com/{}", "a".repeat(2048))).is_err());
        // 多字节 Unicode 按字符数而非字节数计 maxLength：字节数 >2048 但字符数 =2048 应通过
        let prefix = "https://example.com/";
        let unicode_2048 = format!("{}{}", prefix, "中".repeat(2048 - prefix.chars().count()));
        assert!(unicode_2048.len() > 2048);
        assert_eq!(unicode_2048.chars().count(), 2048);
        assert!(validate_speed_url(&unicode_2048).is_ok());
        let unicode_2049 = format!("{}中", unicode_2048);
        assert!(validate_speed_url(&unicode_2049).is_err());
    }

    #[tokio::test]
    async fn json_extractor_classifies_errors_and_size() {
        let req = Request::builder()
            .header(header::CONTENT_TYPE, "application/json; charset=UTF-8")
            .body(Body::from(r#"{"a":1}"#))
            .unwrap();
        assert_eq!(ApiJson::<Sample>::from_request(req, &()).await.unwrap().0.a, 1);

        let req = Request::builder()
            .header(header::CONTENT_TYPE, "Application/JSON")
            .body(Body::from("{bad"))
            .unwrap();
        let err = ApiJson::<Sample>::from_request(req, &()).await.err().unwrap();
        assert_eq!(err.code, "malformed_json");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);

        for body in [r#"{"a":"x"}"#, r#"{"a":1,"b":2}"#, r#"{}"#] {
            let req = Request::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap();
            let err = ApiJson::<Sample>::from_request(req, &()).await.err().unwrap();
            assert_eq!(err.code, "validation_failed");
        }

        // 缺失或非 application/json Content-Type -> 400 malformed_json
        for ct in [None, Some("text/plain"), Some("application/xml")] {
            let mut b = Request::builder().body(Body::from(r#"{"a":1}"#)).unwrap();
            if let Some(ct) = ct {
                b.headers_mut().insert(header::CONTENT_TYPE, ct.parse().unwrap());
            }
            let err = ApiJson::<Sample>::from_request(b, &()).await.err().unwrap();
            assert_eq!(err.code, "malformed_json");
            assert_eq!(err.status, StatusCode::BAD_REQUEST);
        }

        let big = " ".repeat(MAX_BODY_BYTES + 1);
        let req = Request::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(big))
            .unwrap();
        let err = ApiJson::<Sample>::from_request(req, &()).await.err().unwrap();
        assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(err.code, "payload_too_large");

        // Content-Length 超限优先返回 413
        let req = Request::builder()
            .header(header::CONTENT_LENGTH, (MAX_BODY_BYTES + 10).to_string())
            .body(Body::from("{}"))
            .unwrap();
        let err = ApiJson::<Sample>::from_request(req, &()).await.err().unwrap();
        assert_eq!(err.code, "payload_too_large");
    }

    #[tokio::test]
    async fn json_extractor_drains_chunked_oversize_body() {
        let chunk = axum::body::Bytes::from(vec![b' '; 64 * 1024]);
        let stream = tokio_stream::iter(
            (0..20).map(move |_| Ok::<_, std::io::Error>(chunk.clone())),
        );
        let req = Request::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(stream))
            .unwrap();
        let err = ApiJson::<Sample>::from_request(req, &()).await.err().unwrap();
        assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(err.code, "payload_too_large");
    }

    #[tokio::test]
    async fn json_extractor_drains_declared_oversize_body() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let reads = Arc::new(AtomicUsize::new(0));
        let seen = reads.clone();
        let chunk = axum::body::Bytes::from(vec![b' '; 64 * 1024]);
        let stream = tokio_stream::iter((0..20).map(move |_| {
            seen.fetch_add(1, Ordering::Relaxed);
            Ok::<_, std::io::Error>(chunk.clone())
        }));
        let req = Request::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_LENGTH, (20 * 64 * 1024).to_string())
            .body(Body::from_stream(stream))
            .unwrap();
        let err = ApiJson::<Sample>::from_request(req, &()).await.err().unwrap();
        assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(err.code, "payload_too_large");
        assert_eq!(reads.load(Ordering::Relaxed), 20);
    }
}
