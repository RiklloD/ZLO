use super::*;

#[test]
fn parse_models_response_openai_extracts_ids() {
    let body =
        br#"{"object":"list","data":[{"id":"gpt-4o","object":"model"},{"id":"gpt-4o-mini"}]}"#;
    let models = parse_models_response("openai", ModelsShape::OpenAiData, body).expect("parses");
    assert_eq!(models, vec!["gpt-4o", "gpt-4o-mini"]);
}

#[test]
fn parse_models_response_ollama_extracts_names() {
    let body = br#"{"models":[{"name":"llama3.2:latest"},{"name":"qwen2.5"}]}"#;
    let models = parse_models_response("ollama", ModelsShape::OllamaTags, body).expect("parses");
    assert_eq!(models, vec!["llama3.2:latest", "qwen2.5"]);
}

#[test]
fn parse_models_response_drops_blank_ids_and_tolerates_missing_data() {
    let with_blank = br#"{"data":[{"id":"a"},{"id":"  "},{"id":""}]}"#;
    assert_eq!(
        parse_models_response("openai", ModelsShape::OpenAiData, with_blank).expect("parses"),
        vec!["a"]
    );
    // A successful response with no `data` key yields an empty list, not an error.
    let no_data = br#"{"object":"list"}"#;
    assert!(
        parse_models_response("openai", ModelsShape::OpenAiData, no_data)
            .expect("parses")
            .is_empty()
    );
}

#[test]
fn parse_models_response_rejects_malformed_json() {
    let err =
        parse_models_response("openai", ModelsShape::OpenAiData, b"not json").expect_err("rejects");
    assert!(matches!(err, LlmError::InvalidResponse { .. }));
}

// Serve one canned HTTP response on a loopback port and return the endpoint
// pointed at it. The response is written verbatim, so callers control the
// status line and headers.
async fn endpoint_against_canned_response(raw_response: &'static str) -> ModelsEndpoint {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            #[expect(
                clippy::let_underscore_must_use,
                reason = "mock-server socket I/O; a broken exchange fails the client-side assertion instead"
            )]
            let _ = sock.read(&mut buf).await;
            #[expect(
                clippy::let_underscore_must_use,
                reason = "mock-server socket I/O; a broken exchange fails the client-side assertion instead"
            )]
            let _ = sock.write_all(raw_response.as_bytes()).await;
            #[expect(
                clippy::let_underscore_must_use,
                reason = "mock-server socket I/O; a broken exchange fails the client-side assertion instead"
            )]
            let _ = sock.flush().await;
        }
    });
    ModelsEndpoint {
        provider_id: "p".to_string(),
        url: format!("http://{addr}/models"),
        auth: ModelsAuth::Bearer("k".to_string()),
        shape: ModelsShape::OpenAiData,
        extra_headers: reqwest::header::HeaderMap::new(),
    }
}

#[tokio::test]
async fn fetch_models_maps_401_to_auth_failed() {
    let endpoint =
        endpoint_against_canned_response("HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
            .await;
    let err = endpoint.fetch_models().await.expect_err("401 is an error");
    assert!(matches!(err, LlmError::AuthFailed { .. }), "got {err:?}");
}

#[tokio::test]
async fn fetch_models_maps_403_to_auth_failed() {
    let endpoint =
        endpoint_against_canned_response("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
            .await;
    let err = endpoint.fetch_models().await.expect_err("403 is an error");
    assert!(matches!(err, LlmError::AuthFailed { .. }), "got {err:?}");
}

#[tokio::test]
async fn fetch_models_does_not_follow_redirects() {
    // A host that passed the SSRF guard must not be able to 3xx-redirect the
    // request elsewhere (e.g. the metadata IP). With redirects disabled the
    // 301 surfaces as a non-success status, not a followed hop.
    let endpoint = endpoint_against_canned_response(
            "HTTP/1.1 301 Moved Permanently\r\nLocation: http://169.254.169.254/\r\nContent-Length: 0\r\n\r\n",
        )
        .await;
    let err = endpoint
        .fetch_models()
        .await
        .expect_err("redirect is not followed");
    assert!(matches!(err, LlmError::RequestFailed { .. }), "got {err:?}");
}

#[test]
fn parse_models_response_gemini_strips_prefix_and_keeps_chat_models() {
    // Gemini `models.list`: ids carry a `models/` prefix, and the catalogue
    // mixes chat models with embedding/video models that cannot serve
    // `generateContent`.
    let body = br#"{"models":[
        {"name":"models/gemini-4-hydrogen","supportedGenerationMethods":["generateContent","countTokens"]},
        {"name":"models/gemini-embedding-2","supportedGenerationMethods":["embedContent"]},
        {"name":"models/gemini-4-carbon","supportedGenerationMethods":["generateContent"]},
        {"name":"models/veo-4","supportedGenerationMethods":["predictLongRunning"]},
        {"name":"models/gemini-3.8-flash"}
    ],"nextPageToken":"abc"}"#;
    let models = parse_models_response("gemini", ModelsShape::GeminiModels, body).expect("parses");
    assert_eq!(
        models,
        vec!["gemini-4-hydrogen", "gemini-4-carbon", "gemini-3.8-flash"]
    );
}

/// Caller-level: the `gemini` (API key) factory must wire live discovery, so
/// new Google models reach the picker without an app update. Drives the real
/// factory against a loopback "proxy" mounted at `/v1` (rig-core appends
/// `/v1beta/...` to the base for completions, so discovery must too) and
/// serves two pages to prove `nextPageToken` is followed.
#[tokio::test]
async fn gemini_factory_lists_models_from_models_endpoint() {
    use secrecy::SecretString;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("addr");
    let (req_tx, mut req_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        let pages = [
            r#"{"models":[{"name":"models/gemini-4-hydrogen","supportedGenerationMethods":["generateContent"]},{"name":"models/text-embedding-5","supportedGenerationMethods":["embedContent"]}],"nextPageToken":"p2/=&"}"#,
            r#"{"models":[{"name":"models/gemini-4-carbon","supportedGenerationMethods":["generateContent"]}]}"#,
        ];
        for body in pages {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test may have finished reading the captured request already"
            )]
            let _ = req_tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            #[expect(
                clippy::let_underscore_must_use,
                reason = "mock-server socket I/O; a broken exchange fails the client-side assertion instead"
            )]
            let _ = sock.write_all(resp.as_bytes()).await;
            #[expect(
                clippy::let_underscore_must_use,
                reason = "mock-server socket I/O; a broken exchange fails the client-side assertion instead"
            )]
            let _ = sock.flush().await;
        }
    });

    let config = crate::config::RegistryProviderConfig::generic(
        crate::registry::ProviderProtocol::Gemini,
        "gemini",
        Some(SecretString::from("test-gemini-key".to_string())),
        format!("http://{addr}/v1"),
        "gemini-2.5-flash",
    );
    let provider = crate::create_gemini_from_registry(&config, 30).expect("provider builds");
    let models = provider.list_models().await.expect("lists models");
    assert_eq!(models, vec!["gemini-4-hydrogen", "gemini-4-carbon"]);

    let first = req_rx.recv().await.expect("first request");
    let second = req_rx.recv().await.expect("second request");
    let line = |r: &str| r.lines().next().unwrap_or_default().to_string();
    assert!(
        line(&first).starts_with("GET /v1/v1beta/models?pageSize=1000 "),
        "unexpected first request line: {}",
        line(&first)
    );
    assert!(
        line(&second).starts_with("GET /v1/v1beta/models?pageSize=1000&pageToken=p2%2F%3D%26 "),
        "unexpected second request line: {}",
        line(&second)
    );
    for request in [&first, &second] {
        assert!(
            request
                .to_ascii_lowercase()
                .contains("x-goog-api-key: test-gemini-key"),
            "API key must travel in the x-goog-api-key header: {request}"
        );
        assert!(
            !line(request).contains("test-gemini-key"),
            "API key must never be put in the URL"
        );
    }
}

#[test]
fn parse_models_page_returns_gemini_continuation_token() {
    let body = br#"{"models":[{"name":"models/gemini-4-argon"}],"nextPageToken":"abc"}"#;
    let (ids, next) = parse_models_page("gemini", ModelsShape::GeminiModels, body).expect("parses");
    assert_eq!(ids, vec!["gemini-4-argon"]);
    let next = next.expect("continuation page");
    assert_eq!(next.param, "pageToken");
    assert_eq!(next.token, "abc");
    let (_, none) =
        parse_models_page("gemini", ModelsShape::OpenAiData, br#"{"data":[]}"#).expect("parses");
    assert!(none.is_none());
}

#[tokio::test]
async fn anthropic_factory_paginates_models_endpoint() {
    use secrecy::SecretString;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("addr");
    let (req_tx, mut req_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        let pages = [
            r#"{"data":[{"id":"claude-opus-5-6"},{"id":"claude-sonnet-5-6"}],"has_more":true,"last_id":"claude-sonnet-5-6"}"#,
            r#"{"data":[{"id":"claude-opus-5-5"}],"has_more":false,"last_id":"claude-opus-5-5"}"#,
        ];
        for body in pages {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test may have finished reading the captured request already"
            )]
            let _ = req_tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            #[expect(
                clippy::let_underscore_must_use,
                reason = "mock-server socket I/O; a broken exchange fails the client-side assertion instead"
            )]
            let _ = sock.write_all(resp.as_bytes()).await;
            #[expect(
                clippy::let_underscore_must_use,
                reason = "mock-server socket I/O; a broken exchange fails the client-side assertion instead"
            )]
            let _ = sock.flush().await;
        }
    });

    let config = crate::config::RegistryProviderConfig::generic(
        crate::registry::ProviderProtocol::Anthropic,
        "anthropic",
        Some(SecretString::from("test-anthropic-key".to_string())),
        format!("http://{addr}"),
        "claude-opus-5-6",
    );
    let provider = crate::create_anthropic_from_registry(&config, 30).expect("provider builds");
    let models = provider.list_models().await.expect("lists models");
    assert_eq!(
        models,
        vec!["claude-opus-5-6", "claude-sonnet-5-6", "claude-opus-5-5"]
    );

    let first = req_rx.recv().await.expect("first request");
    let second = req_rx.recv().await.expect("second request");
    let line = |r: &str| r.lines().next().unwrap_or_default().to_string();
    assert!(
        line(&first).starts_with("GET /v1/models?limit=1000 "),
        "unexpected first request line: {}",
        line(&first)
    );
    assert!(
        line(&second).starts_with("GET /v1/models?limit=1000&after_id=claude-sonnet-5-6 "),
        "unexpected second request line: {}",
        line(&second)
    );
}

#[tokio::test]
async fn openrouter_and_deepseek_factories_list_models() {
    use secrecy::SecretString;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn serve_once(body: &'static str) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = vec![0u8; 4096];
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "mock-server socket I/O; a broken exchange fails the client-side assertion instead"
                )]
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "mock-server socket I/O; a broken exchange fails the client-side assertion instead"
                )]
                let _ = sock.write_all(resp.as_bytes()).await;
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "mock-server socket I/O; a broken exchange fails the client-side assertion instead"
                )]
                let _ = sock.flush().await;
            }
        });
        addr
    }

    let or_addr = serve_once(r#"{"data":[{"id":"anthropic/claude-opus-5-6"}]}"#).await;
    let or_cfg = crate::config::RegistryProviderConfig::generic(
        crate::registry::ProviderProtocol::OpenRouter,
        "openrouter",
        Some(SecretString::from("sk-or-test".to_string())),
        format!("http://{or_addr}/api/v1"),
        "openai/gpt-4o",
    );
    let or_provider =
        crate::create_openrouter_from_registry(&or_cfg, 30).expect("openrouter builds");
    assert_eq!(
        or_provider.list_models().await.expect("openrouter models"),
        vec!["anthropic/claude-opus-5-6"]
    );

    let ds_addr =
        serve_once(r#"{"data":[{"id":"deepseek-chat"},{"id":"deepseek-reasoner"}]}"#).await;
    let ds_cfg = crate::config::RegistryProviderConfig::generic(
        crate::registry::ProviderProtocol::DeepSeek,
        "deepseek",
        Some(SecretString::from("sk-ds-test".to_string())),
        format!("http://{ds_addr}"),
        "deepseek-chat",
    );
    let ds_provider = crate::create_deepseek_from_registry(&ds_cfg, 30).expect("deepseek builds");
    assert_eq!(
        ds_provider.list_models().await.expect("deepseek models"),
        vec!["deepseek-chat", "deepseek-reasoner"]
    );
}
