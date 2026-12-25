use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use std::path::{Path, PathBuf};

const INDEX_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self' http: https:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";

struct EmbeddedAsset {
    body: &'static str,
    content_type: &'static str,
    cache_control: &'static str,
    html: bool,
}

fn embedded(path: &str) -> Option<EmbeddedAsset> {
    let no_store = "no-store";
    let revalidate = "no-cache";
    let asset = match path {
        "/" | "/index.html" => EmbeddedAsset {
            body: include_str!("../../../web/index.html"),
            content_type: "text/html; charset=utf-8",
            cache_control: no_store,
            html: true,
        },
        "/runtime-config.js" => EmbeddedAsset {
            body: include_str!("../../../web/runtime-config.js"),
            content_type: "application/javascript; charset=utf-8",
            cache_control: no_store,
            html: false,
        },
        "/css/style.css" => EmbeddedAsset {
            body: include_str!("../../../web/css/style.css"),
            content_type: "text/css; charset=utf-8",
            cache_control: revalidate,
            html: false,
        },
        "/js/api.js" => text_asset(include_str!("../../../web/js/api.js"), "application/javascript; charset=utf-8", revalidate),
        "/js/connection.js" => text_asset(include_str!("../../../web/js/connection.js"), "application/javascript; charset=utf-8", revalidate),
        "/js/core.js" => text_asset(include_str!("../../../web/js/core.js"), "application/javascript; charset=utf-8", revalidate),
        "/js/events.js" => text_asset(include_str!("../../../web/js/events.js"), "application/javascript; charset=utf-8", revalidate),
        "/js/sync.js" => text_asset(include_str!("../../../web/js/sync.js"), "application/javascript; charset=utf-8", revalidate),
        "/js/state.js" => text_asset(include_str!("../../../web/js/state.js"), "application/javascript; charset=utf-8", revalidate),
        "/js/util.js" => text_asset(include_str!("../../../web/js/util.js"), "application/javascript; charset=utf-8", revalidate),
        "/js/main.js" => text_asset(include_str!("../../../web/js/main.js"), "application/javascript; charset=utf-8", revalidate),
        "/js/views/overview.js" => text_asset(include_str!("../../../web/js/views/overview.js"), "application/javascript; charset=utf-8", revalidate),
        "/js/views/nodes.js" => text_asset(include_str!("../../../web/js/views/nodes.js"), "application/javascript; charset=utf-8", revalidate),
        "/js/views/connection.js" => text_asset(include_str!("../../../web/js/views/connection.js"), "application/javascript; charset=utf-8", revalidate),
        "/js/views/logs.js" => text_asset(include_str!("../../../web/js/views/logs.js"), "application/javascript; charset=utf-8", revalidate),
        "/js/views/settings.js" => text_asset(include_str!("../../../web/js/views/settings.js"), "application/javascript; charset=utf-8", revalidate),
        _ => return None,
    };
    Some(asset)
}

fn text_asset(body: &'static str, content_type: &'static str, cache_control: &'static str) -> EmbeddedAsset {
    EmbeddedAsset {
        body,
        content_type,
        cache_control,
        html: false,
    }
}

pub async fn serve_path(request_path: &str, static_dir: Option<&str>) -> Response {
    let clean = request_path.split('?').next().unwrap_or("/");
    if clean == "/favicon.ico" {
        return StatusCode::NO_CONTENT.into_response();
    }
    if let Some(dir) = static_dir.map(str::trim).filter(|value| !value.is_empty()) {
        return serve_external(clean, Path::new(dir)).await;
    }
    match embedded(clean) {
        Some(asset) => {
            let mut response = (StatusCode::OK, [(header::CONTENT_TYPE, asset.content_type)], asset.body).into_response();
            let headers = response.headers_mut();
            headers.insert(header::CACHE_CONTROL, asset.cache_control.parse().unwrap());
            headers.insert("x-content-type-options", "nosniff".parse().unwrap());
            headers.insert("referrer-policy", "no-referrer".parse().unwrap());
            if asset.html {
                headers.insert("content-security-policy", INDEX_CSP.parse().unwrap());
            }
            response
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn serve_external(url_path: &str, root: &Path) -> Response {
    let relative = match sanitize_relative(url_path) {
        Some(path) => path,
        None => return StatusCode::BAD_REQUEST.into_response(),
    };
    let candidate = root.join(relative);
    let canonical_root = match tokio::fs::canonicalize(root).await {
        Ok(path) => path,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let canonical_file = match tokio::fs::canonicalize(&candidate).await {
        Ok(path) => path,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    if !canonical_file.starts_with(&canonical_root) || !canonical_file.is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let bytes = match tokio::fs::read(&canonical_file).await {
        Ok(bytes) => bytes,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let content_type = content_type_for(&canonical_file);
    let cache = if matches!(canonical_file.extension().and_then(|s| s.to_str()), Some("html" | "js") ) && canonical_file.file_name().and_then(|s| s.to_str()) == Some("runtime-config.js") {
        "no-store"
    } else if canonical_file.extension().and_then(|s| s.to_str()) == Some("html") {
        "no-store"
    } else {
        "no-cache"
    };
    let mut response = (StatusCode::OK, [(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, cache)], bytes).into_response();
    response.headers_mut().insert("x-content-type-options", "nosniff".parse().unwrap());
    response.headers_mut().insert("referrer-policy", "no-referrer".parse().unwrap());
    if canonical_file.extension().and_then(|s| s.to_str()) == Some("html") {
        response.headers_mut().insert("content-security-policy", INDEX_CSP.parse().unwrap());
    }
    response
}

fn sanitize_relative(url_path: &str) -> Option<PathBuf> {
    let trimmed = url_path.trim_start_matches('/');
    let path = if trimmed.is_empty() { "index.html" } else { trimmed };
    let mut result = PathBuf::new();
    for part in Path::new(path).components() {
        match part {
            std::path::Component::Normal(segment) => result.push(segment),
            _ => return None,
        }
    }
    Some(result)
}

fn content_type_for(path: &Path) -> &'static str {
    match path.extension().and_then(|s| s.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traversal_is_rejected() {
        assert!(sanitize_relative("/../secret").is_none());
        assert!(sanitize_relative("/js/../../secret").is_none());
        assert!(sanitize_relative("/js/main.js").is_some());
        assert_eq!(sanitize_relative("/").unwrap(), PathBuf::from("index.html"));
    }

    fn normalize_path(base_dir: &str, relative: &str) -> String {
        let mut parts: Vec<&str> = if base_dir.is_empty() {
            Vec::new()
        } else {
            base_dir.split('/').collect()
        };
        for seg in relative.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        format!("/{}", parts.join("/"))
    }

    #[test]
    fn all_module_imports_and_html_assets_are_embedded() {
        let index = match embedded("/index.html") {
            Some(a) => a.body,
            None => panic!("index.html missing"),
        };
        for needle in ["src=\"", "href=\""] {
            let mut rest = index;
            while let Some(pos) = rest.find(needle) {
                let after = &rest[pos + needle.len()..];
                if let Some(end) = after.find('"') {
                    let raw = &after[..end];
                    if let Some(rel) = raw.strip_prefix("./").or_else(|| raw.strip_prefix('/')) {
                        if !raw.starts_with("data:") && embedded(&format!("/{rel}")).is_some() {
                            // ok
                        } else if !raw.starts_with("data:") {
                            panic!("index.html references unembedded asset: {raw}");
                        }
                        let _ = after[end..].len();
                    }
                    rest = &after[end..];
                } else {
                    break;
                }
            }
        }

        let mut stack = vec!["/js/main.js".to_string()];
        let mut visited = std::collections::BTreeSet::new();
        while let Some(path) = stack.pop() {
            if !visited.insert(path.clone()) {
                continue;
            }
            let asset = embedded(&path).unwrap_or_else(|| panic!("未内嵌的 JS 模块：{path}"));
            let base_dir = path.rsplit_once('/').map(|(d, _)| d).unwrap_or("").trim_start_matches('/').to_string();
            // 覆盖 `from "..."`、`import("...")` 以及副作用导入 `import "..."`
            let mut specs: Vec<String> = Vec::new();
            for marker in ["from \"", "from '", "import(\"", "import '"] {
                let quote = if marker.contains('\"') { "\"" } else { "'" };
                let mut rest = asset.body;
                while let Some(pos) = rest.find(marker) {
                    let after = &rest[pos + marker.len()..];
                    if let Some(end) = after.find(quote) {
                        specs.push(after[..end].to_string());
                        rest = &after[end..];
                    } else {
                        break;
                    }
                }
            }
            // 行首或空白后的副作用 `import "..."`（排除已被 from/import( 捕获的情况无需去重，结果一致）
            for line in asset.body.lines() {
                let trimmed = line.trim_start();
                if let Some(rest_line) = trimmed.strip_prefix("import ") {
                    let rest_line = rest_line.trim_start();
                    if let Some(after) = rest_line.strip_prefix('"').or_else(|| rest_line.strip_prefix('\'')) {
                        if let Some(end) = after.find(|c| c == '"' || c == '\'') {
                            specs.push(after[..end].to_string());
                        }
                    }
                }
            }
            for spec in specs {
                if spec.starts_with('.') {
                    let resolved = normalize_path(&base_dir, &spec);
                    assert!(embedded(&resolved).is_some(), "{path} 引用了未内嵌模块 {resolved}");
                    stack.push(resolved);
                }
            }
        }
        assert!(visited.len() >= 12, "内嵌模块数量异常：{:?}", visited);
    }

    #[tokio::test]
    async fn embedded_static_responses_have_security_headers() {
        let resp = serve_path("/index.html", None).await;
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
        let csp = resp.headers()["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("connect-src 'self' http: https:"), "{csp}");
        assert_eq!(csp, INDEX_CSP);
        // 内嵌 HTML meta CSP 与响应头 CSP 的 connect-src 不冲突（跨源 API 不被交集拦截）
        assert!(INDEX_CSP.contains("connect-src 'self' http: https:"));
        let runtime = serve_path("/runtime-config.js", None).await;
        assert_eq!(runtime.headers()[header::CACHE_CONTROL], "no-store");
    }
}
