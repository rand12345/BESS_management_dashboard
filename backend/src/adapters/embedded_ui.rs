use axum::{
    body::Body,
    extract::Request,
    http::{header, Method, StatusCode},
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "$BESS_EMBED_DIR"]
struct Ui;

pub async fn serve(request: Request) -> Response {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let requested = request.uri().path().trim_start_matches('/');
    let file = Ui::get(requested).or_else(|| {
        (!requested.starts_with("assets/")
            && !requested.starts_with("icons/")
            && !requested
                .rsplit('/')
                .next()
                .is_some_and(|name| name.contains('.')))
        .then(|| Ui::get("index.html"))
        .flatten()
    });
    let Some(file) = file else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let digest = file
        .metadata
        .sha256_hash()
        .map(|byte| format!("{byte:02x}"))
        .join("");
    let etag = format!("\"{digest}\"");
    let matches = request
        .headers()
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .any(|value| {
            value.to_str().is_ok_and(|tags| {
                tags.split(',').any(|tag| {
                    let tag = tag.trim();
                    tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag
                })
            })
        });
    let cache = if is_hashed_asset(requested) {
        "public, max-age=31536000, immutable"
    } else if requested.starts_with("icons/") {
        "public, max-age=86400"
    } else {
        "no-cache"
    };
    let mut response = Response::builder()
        .header(header::ETAG, etag)
        .header(header::CACHE_CONTROL, cache);
    if matches {
        return response
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .unwrap();
    }
    let content_type = match requested {
        "manifest.webmanifest" => "application/manifest+json",
        _ => file.metadata.mimetype(),
    };
    response = response
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, file.data.len());
    let body = if request.method() == Method::HEAD {
        Body::empty()
    } else {
        match file.data {
            std::borrow::Cow::Borrowed(bytes) => Body::from(bytes),
            std::borrow::Cow::Owned(bytes) => Body::from(bytes),
        }
    };
    response.body(body).unwrap()
}

fn is_hashed_asset(path: &str) -> bool {
    let Some((stem, _)) = path
        .strip_prefix("assets/")
        .and_then(|file| file.rsplit_once('.'))
    else {
        return false;
    };
    // Vite appends a dash and eight URL-safe hash characters before the extension.
    let bytes = stem.as_bytes();
    bytes.len().checked_sub(9).is_some_and(|start| {
        bytes[start] == b'-'
            && bytes[start + 1..]
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    })
}
