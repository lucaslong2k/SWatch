use std::io::Read;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use flate2::read::GzDecoder;
use rust_embed::Embed;

#[derive(Embed)]
#[folder = "web/dist"]
struct WebAssets;

fn accepts_gzip(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| {
            raw.split(',').any(|part| {
                let mut segs = part.trim().split(';');
                let enc = segs.next().unwrap_or("").trim();
                let zero_q = segs.any(|p| p.trim().eq_ignore_ascii_case("q=0"));
                enc.eq_ignore_ascii_case("gzip") && !zero_q
            })
        })
}

fn gunzip_bytes(compressed: &[u8]) -> Option<Vec<u8>> {
    let mut decoder = GzDecoder::new(compressed);
    let mut out = Vec::with_capacity(compressed.len().saturating_mul(3));
    decoder.read_to_end(&mut out).ok()?;
    Some(out)
}

fn load_asset(path: &str, client_gzip: bool) -> Option<(Vec<u8>, bool)> {
    let gz_path = format!("{path}.gz");
    if let Some(content) = WebAssets::get(&gz_path) {
        if client_gzip {
            return Some((content.data.into_owned(), true));
        }
        let plain = gunzip_bytes(&content.data)?;
        return Some((plain, false));
    }
    WebAssets::get(path).map(|c| (c.data.into_owned(), false))
}

pub async fn serve_spa(headers: HeaderMap, uri: Uri) -> impl IntoResponse {
    let raw_path = uri.path().trim_start_matches('/');
    if raw_path.starts_with("api/") {
        return (StatusCode::NOT_FOUND, "API endpoint not found").into_response();
    }

    let path = if raw_path.is_empty() {
        "index.html"
    } else if raw_path == "favicon.ico" {
        "favicon.svg"
    } else {
        raw_path
    };

    let client_gzip = accepts_gzip(&headers);
    if let Some((bytes, is_gzipped)) = load_asset(path, client_gzip) {
        return asset_response(path, bytes, is_gzipped);
    }

    if (!path.contains('.') || path.starts_with("s/"))
        && let Some((bytes, is_gzipped)) = load_asset("index.html", client_gzip)
    {
        return asset_response("index.html", bytes, is_gzipped);
    }

    (StatusCode::NOT_FOUND, "Not Found").into_response()
}

fn asset_response(path: &str, bytes: Vec<u8>, is_gzipped: bool) -> Response {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let cache = if path == "index.html" {
        "no-cache"
    } else {
        "public, max-age=31536000, immutable"
    };
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime.as_ref())
        .header(header::CACHE_CONTROL, cache)
        .header(header::VARY, "Accept-Encoding");
    if is_gzipped {
        builder = builder.header(header::CONTENT_ENCODING, "gzip");
    }
    builder
        .body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(test)]
mod tests {
    use http_body_util::BodyExt;

    use super::*;

    #[tokio::test]
    async fn serve_spa_returns_index_html_200_for_all_spa_routes_and_404_for_missing_api_or_assets()
    {
        let spa_routes = [
            "/",
            "/overview",
            "/live",
            "/timeline?cam=2&ts=1730000000000",
            "/events",
            "/cameras",
            "/recordings",
            "/storage",
            "/health",
            "/plugins",
            "/notifications",
            "/settings",
            "/s/token123",
        ];

        let mut gzip_headers = HeaderMap::new();
        gzip_headers.insert(
            header::ACCEPT_ENCODING,
            "gzip, deflate, br".parse().unwrap(),
        );

        for route in spa_routes {
            let uri: Uri = route.parse().expect("valid test SPA URI");
            let resp = serve_spa(HeaderMap::new(), uri.clone())
                .await
                .into_response();
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "expected 200 OK for SPA route {route}"
            );
            let ct = resp
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert!(
                ct.starts_with("text/html"),
                "expected text/html for SPA route {route}, got {ct}"
            );
            let cc = resp
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert_eq!(
                cc, "no-cache",
                "expected Cache-Control: no-cache for SPA route {route}"
            );
            assert!(resp.headers().get(header::CONTENT_ENCODING).is_none());
            let plain_bytes = resp.into_body().collect().await.unwrap().to_bytes();
            assert!(
                String::from_utf8_lossy(&plain_bytes).contains("<html"),
                "expected decoded HTML for {route}"
            );

            let gz_resp = serve_spa(gzip_headers.clone(), uri).await.into_response();
            assert_eq!(gz_resp.status(), StatusCode::OK);
            assert_eq!(
                gz_resp
                    .headers()
                    .get(header::CONTENT_ENCODING)
                    .and_then(|v| v.to_str().ok()),
                Some("gzip")
            );
            let gz_bytes = gz_resp.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(gunzip_bytes(&gz_bytes).unwrap(), plain_bytes.as_ref());
        }

        for not_found in ["/api/unknown", "/missing.js"] {
            let uri: Uri = not_found.parse().expect("valid test 404 URI");
            let resp = serve_spa(HeaderMap::new(), uri).await.into_response();
            assert_eq!(
                resp.status(),
                StatusCode::NOT_FOUND,
                "expected 404 Not Found for {not_found}"
            );
        }
    }
}
