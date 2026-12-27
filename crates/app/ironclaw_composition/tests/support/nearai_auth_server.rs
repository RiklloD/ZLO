//! Loopback NEAR AI stand-in server for `nearai_bootstrap` unit tests.
//! Lives outside `src/` because `reborn_product_api_crates_do_not_bind_http_ingress`
//! forbids binding HTTP listeners under `crates/app/ironclaw_composition/src`.

use std::sync::Arc;

use axum::{Json, http::header, response::IntoResponse};

/// A NEAR AI stand-in that answers every request and reports the
/// `Authorization` header of the first chat completion.
pub(super) async fn start_nearai_auth_capture_server()
-> (String, tokio::sync::oneshot::Receiver<String>) {
    let (auth_tx, auth_rx) = tokio::sync::oneshot::channel();
    let auth_tx = Arc::new(std::sync::Mutex::new(Some(auth_tx)));
    let router = axum::Router::new().fallback(move |request: axum::extract::Request| async move {
        if !request.uri().path().ends_with("/v1/chat/completions") {
            return Json(serde_json::json!({"data": []})).into_response();
        }
        let authorization = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        if let Some(auth_tx) = auth_tx.lock().expect("sender lock").take() {
            drop(auth_tx.send(authorization));
        }
        let body = axum::body::to_bytes(request.into_body(), usize::MAX)
            .await
            .expect("request body");
        let body: serde_json::Value = serde_json::from_slice(&body).expect("JSON request body");
        let usage =
            serde_json::json!({"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2});
        if body["stream"] == true {
            let chunk = serde_json::json!({
                "choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}],
                "usage": usage,
            });
            return (
                [(header::CONTENT_TYPE, "text/event-stream")],
                format!("data: {chunk}\n\ndata: [DONE]\n\n"),
            )
                .into_response();
        }
        Json(serde_json::json!({
            "choices": [{
                "message": {"role": "assistant", "content": "ok"},
                "finish_reason": "stop",
            }],
            "usage": usage,
        }))
        .into_response()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test server binds");
    let base_url = format!("http://{}", listener.local_addr().expect("local addr"));
    tokio::spawn(async move { axum::serve(listener, router).await });
    (base_url, auth_rx)
}
