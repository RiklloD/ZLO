pub mod shared;
pub(crate) mod production_readiness;

/// `GET uri` against a clone of `router`.
pub async fn send_get(router: &axum::Router, uri: impl AsRef<str>) -> axum::response::Response {
    send_empty(router, axum::http::Method::GET, uri).await
}

/// A request without a body, against a clone of `router`.
pub async fn send_empty(
    router: &axum::Router,
    method: axum::http::Method,
    uri: impl AsRef<str>,
) -> axum::response::Response {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(uri.as_ref());
    let request = request.body(axum::body::Body::empty()).expect("request");
    tower::ServiceExt::oneshot(router.clone(), request)
        .await
        .expect("response")
}

/// A JSON request against a clone of `router`.
pub async fn send_json(
    router: &axum::Router,
    method: axum::http::Method,
    uri: impl AsRef<str>,
    body: impl Into<axum::body::Body>,
) -> axum::response::Response {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(uri.as_ref())
        .header("content-type", "application/json")
        .body(body.into())
        .expect("request");
    tower::ServiceExt::oneshot(router.clone(), request)
        .await
        .expect("response")
}
