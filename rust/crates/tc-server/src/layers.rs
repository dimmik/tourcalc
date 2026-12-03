//! What every answer from the router carries, wherever the router runs: how long the browser
//! may keep it, which build gave it, and the CORS policy.
//!
//! Here rather than in `main` so that the Worker (`cloudflare/worker`), which has no `main`,
//! answers the same way - until 02.12.2026 it answered with none of them.

use axum::http::{header, HeaderName, HeaderValue};
use axum::Router;
use tower_http::cors::{AllowHeaders, AllowMethods, AllowOrigin, CorsLayer};
use tower_http::set_header::SetResponseHeaderLayer;

/// The router with the three around it. `build_type` is what `x-tourcalc-version` names.
pub fn around(router: Router, build_type: &str) -> Router {
    // Which build answered, visible in the network tab without asking anybody.
    let version = HeaderValue::from_str(&format!("rust v {build_type}"))
        .unwrap_or_else(|_| HeaderValue::from_static("rust"));
    router
        .layer(axum::middleware::from_fn(cache_headers))
        .layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static("x-tourcalc-version"),
            version,
        ))
        .layer(cors())
}

/// What the browser may keep, and for how long.
///
/// "no-cache" belongs on what can differ between two requests: the app shell, the API.
/// It does *not* belong on the hashed assets - `tc-web-<hash>.wasm` is named after its
/// own contents, so it can be kept until its name changes - and putting it there was
/// what made the C# ask about every framework file on every load, a round trip each,
/// for answers that were always 304.
async fn cache_headers(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let path = request.uri().path().to_owned();
    let is_api = path.starts_with("/api");
    let mut response = next.run(request).await;
    let is_document = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/html"));
    // Every answer says how long it may be kept. Saying nothing is not neutral: a
    // browser then guesses from the file's age, and the guess is what left one
    // client's manifest in front of another client's app.
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(crate::cache_for(&path, is_api, is_document)),
    );
    response
}

/// Anywhere, any method, any header, credentials included - the C#'s policy. It is as open
/// as a policy gets, and it is not what protects anything here: a tour is reached with a
/// token, and a token comes from an access code.
///
/// Everything is *mirrored* rather than answered with `*`, and that is not a preference. A
/// wildcard alongside `Allow-Credentials: true` is invalid CORS and browsers reject it;
/// tower-http refuses to build such a layer at all, which is how this was found - the server
/// would not start. ASP.NET quietly echoes the request in the same situation, so mirroring
/// is also what the C# actually sends.
fn cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::mirror_request())
        .allow_methods(AllowMethods::mirror_request())
        .allow_headers(AllowHeaders::mirror_request())
        .allow_credentials(true)
}
