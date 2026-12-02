use std::{ffi::OsStr, path::Path};

use axum::{
    body::Body,
    extract::State,
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;

use crate::AppState;

#[derive(RustEmbed)]
#[folder = "../../web/dist"]
struct WebAssets;

fn content_type(path: &str) -> &'static str {
    match Path::new(path)
        .extension()
        .and_then(OsStr::to_str)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("json" | "map") => "application/json",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        Some("md") => "text/markdown; charset=utf-8",
        Some("webp") => "image/webp",
        Some("jpg" | "jpeg") => "image/jpeg",
        _ => "application/octet-stream",
    }
}

pub(crate) async fn static_asset(State(state): State<AppState>, uri: Uri) -> Response {
    let requested_path = uri.path().trim_start_matches('/');
    let asset_path = if requested_path.is_empty() {
        "index.html"
    } else {
        requested_path
    };
    let found_requested_asset = WebAssets::get(asset_path);
    let (served_path, asset) = match found_requested_asset {
        Some(asset) => (asset_path, asset),
        None if requested_path.starts_with("api/")
            || requested_path
                .rsplit('/')
                .next()
                .is_some_and(|segment| segment.contains('.')) =>
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        None => match WebAssets::get("index.html") {
            Some(asset) => ("index.html", asset),
            None => return StatusCode::NOT_FOUND.into_response(),
        },
    };
    let mime = content_type(served_path);
    let cache_control = if served_path == "index.html" {
        "no-cache"
    } else if served_path == "senlun-avatar.png"
        || served_path.starts_with("assets/flags/")
        || served_path.starts_with("assets/logo/")
    {
        "public, max-age=3600"
    } else {
        "public, max-age=31536000, immutable"
    };

    let rates_origin = if served_path == "index.html" {
        match state.database(crate::storage::Storage::settings).await {
            Ok(settings) if settings.daily_exchange_rates => " https://api.frankfurter.dev",
            _ => "",
        }
    } else {
        ""
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, cache_control)
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("x-frame-options", "DENY")
        .header(
            "content-security-policy",
            format!(
                "default-src 'self'; connect-src 'self'{rates_origin}; img-src 'self' data: blob:; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self' data:; object-src 'none'; base-uri 'self'; frame-ancestors 'none'"
            ),
        )
        .body(Body::from(asset.data.into_owned()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}
