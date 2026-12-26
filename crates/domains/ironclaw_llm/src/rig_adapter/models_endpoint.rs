use super::*;

/// Auth scheme applied to a model-discovery request.
#[derive(Clone)]
pub(crate) enum ModelsAuth {
    /// `Authorization: Bearer <key>` (OpenAI-compatible, NEAR AI).
    Bearer(String),
    /// `x-api-key: <key>` plus an `anthropic-version` header (Anthropic).
    AnthropicKey { api_key: String, version: String },
    /// `x-goog-api-key: <key>` (Gemini native API). Kept in a header, never
    /// in the `?key=` query string, so the key cannot leak into URL logs.
    GoogApiKey(String),
    /// No auth header (Ollama).
    None,
}

/// Response body shape returned by a model-discovery endpoint.
#[derive(Clone, Copy)]
pub(crate) enum ModelsShape {
    /// OpenAI: `{ "data": [ { "id": ... } ] }`.
    OpenAiData,
    /// Anthropic `/v1/models`: `{ "data": [ { "id": ... } ], "has_more": bool,
    /// "last_id": "..." }`, paginated with `after_id`.
    AnthropicModels,
    /// Ollama `/api/tags`: `{ "models": [ { "name": ... } ] }`.
    OllamaTags,
    /// Gemini `models.list`: `{ "models": [ { "name": "models/<id>",
    /// "supportedGenerationMethods": … } ] }`. Only models that serve
    /// `generateContent` are kept, and the `models/` prefix is stripped.
    GeminiModels,
}

pub(super) struct NextPage {
    pub(super) param: &'static str,
    pub(super) token: String,
}

/// Connection details for a provider model-discovery request.
#[derive(Clone)]
pub(crate) struct ModelsEndpoint {
    /// Provider id, used for error/log context.
    pub(crate) provider_id: String,
    /// Fully-built request URL (base + discovery path).
    pub(crate) url: String,
    /// Auth scheme for the request.
    pub(crate) auth: ModelsAuth,
    /// Response body shape to parse.
    pub(crate) shape: ModelsShape,
    /// Extra headers applied to every request to this provider.
    pub(crate) extra_headers: reqwest::header::HeaderMap,
}

impl ModelsEndpoint {
    /// Issue the model-discovery `GET` and return the model ids.
    ///
    /// Validates the URL against the baseline SSRF guard, applies the
    /// adapter-specific auth scheme, and parses the adapter-specific response
    /// shape. Network, auth, and parse failures map to `LlmError` so the caller
    /// can surface a real message instead of an empty list.
    pub(crate) async fn fetch_models(&self) -> Result<Vec<String>, LlmError> {
        let validated = crate::url_check::check_models_url(&self.provider_id, &self.url).await?;

        // `check_models_url` validates only the initial URL. Disable redirect
        // following so a host that passes the guard cannot 3xx-redirect the
        // request to a blocked target (e.g. the cloud-metadata IP) — a 3xx is
        // surfaced as a non-success status below instead of being chased. The
        // shared builder also bypasses the proxy for loopback providers.
        let mut builder =
            crate::config::hardened_client_builder(crate::config::AUXILIARY_REQUEST_TIMEOUT_SECS)
                .redirect(reqwest::redirect::Policy::none());
        // Pin the client to the addresses the guard validated, so the
        // connect-time resolver can't rebind the hostname to a blocked IP after
        // the check passed (DNS TOCTOU). `None` for literal-IP / proxy-resolved
        // hosts, where there is nothing to pin.
        if let Some((host, addrs)) = &validated.pin {
            builder = builder.resolve_to_addrs(host, addrs);
        }
        let client = crate::url_check::build_http_client(&self.provider_id, &self.url, builder)?;

        // Paginated shapes (Gemini `nextPageToken`, Anthropic `has_more` +
        // `last_id`) follow continuation cursors on the same validated, pinned
        // client. Continuation pages only change the cursor query parameter,
        // never the host. Bounded so a misbehaving endpoint cannot loop forever.
        const MAX_MODEL_PAGES: usize = 50;
        let mut ids = Vec::new();
        let mut next_page: Option<NextPage> = None;
        for _ in 0..MAX_MODEL_PAGES {
            let url = match &next_page {
                None => self.url.clone(),
                Some(page) => {
                    let mut url =
                        reqwest::Url::parse(&self.url).map_err(|e| LlmError::RequestFailed {
                            provider: self.provider_id.clone(),
                            reason: format!("invalid models URL: {e}"),
                        })?;
                    url.query_pairs_mut().append_pair(page.param, &page.token);
                    url.to_string()
                }
            };
            let body = self.fetch_page(&client, &url).await?;
            let (page_ids, next) = parse_models_page(&self.provider_id, self.shape, &body)?;
            ids.extend(page_ids);
            match next {
                Some(page) if !page.token.is_empty() => next_page = Some(page),
                _ => return Ok(ids),
            }
        }
        Err(LlmError::InvalidResponse {
            provider: self.provider_id.clone(),
            reason: format!("models listing exceeded {MAX_MODEL_PAGES} pages"),
        })
    }

    /// One bounded `GET` of a model-discovery page; returns the raw body.
    async fn fetch_page(&self, client: &reqwest::Client, url: &str) -> Result<Vec<u8>, LlmError> {
        let mut builder = client.get(url).headers(self.extra_headers.clone());
        builder = match &self.auth {
            ModelsAuth::Bearer(key) => builder.bearer_auth(key),
            ModelsAuth::AnthropicKey { api_key, version } => builder
                .header("x-api-key", api_key)
                .header("anthropic-version", version),
            ModelsAuth::GoogApiKey(api_key) => builder.header("x-goog-api-key", api_key),
            ModelsAuth::None => builder,
        };

        let response = builder.send().await.map_err(|e| LlmError::RequestFailed {
            provider: self.provider_id.clone(),
            reason: format!("request to {url} failed: {e}"),
        })?;

        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(LlmError::AuthFailed {
                provider: self.provider_id.clone(),
            });
        }
        if !status.is_success() {
            return Err(LlmError::RequestFailed {
                provider: self.provider_id.clone(),
                reason: format!("{url} returned HTTP {}", status.as_u16()),
            });
        }

        // Bound the body: a model list is a few KB, but an operator-configured
        // (or compromised) endpoint could slow-drip megabytes within the 30s
        // timeout. Reject a declared oversize length up front, then stream with
        // a hard cap so memory stays bounded even when content-length is absent.
        use futures::StreamExt;
        const MAX_MODELS_BODY_BYTES: usize = 4 * 1024 * 1024;
        if let Some(len) = response.content_length()
            && len > MAX_MODELS_BODY_BYTES as u64
        {
            return Err(LlmError::InvalidResponse {
                provider: self.provider_id.clone(),
                reason: format!("models response too large ({len} bytes)"),
            });
        }
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| LlmError::StreamInterrupted {
                provider: self.provider_id.clone(),
                reason: format!("could not read models response: {e}"),
            })?;
            if body.len() + chunk.len() > MAX_MODELS_BODY_BYTES {
                return Err(LlmError::InvalidResponse {
                    provider: self.provider_id.clone(),
                    reason: "models response exceeded 4 MiB cap".to_string(),
                });
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

/// Model ids on one page. See [`parse_models_page`].
#[cfg(test)]
pub(super) fn parse_models_response(
    provider_id: &str,
    shape: ModelsShape,
    body: &[u8],
) -> Result<Vec<String>, LlmError> {
    parse_models_page(provider_id, shape, body).map(|(ids, _)| ids)
}

/// Extract model ids, plus the continuation token for paginated shapes, from
/// one model-discovery response body. Empty/whitespace ids are dropped.
///
/// Split out from the HTTP call so the parsing contract is unit-testable
/// without a live endpoint. `ModelsShape` selects the JSON shape:
/// OpenAI/Anthropic `{ "data": [{ "id" }] }` vs Ollama
/// `{ "models": [{ "name" }] }` vs Gemini `{ "models": [{ "name": "models/…" }] }`.
pub(super) fn parse_models_page(
    provider_id: &str,
    shape: ModelsShape,
    body: &[u8],
) -> Result<(Vec<String>, Option<NextPage>), LlmError> {
    #[derive(serde::Deserialize)]
    struct OpenAiResponse {
        #[serde(default)]
        data: Vec<OpenAiEntry>,
    }
    #[derive(serde::Deserialize)]
    struct AnthropicResponse {
        #[serde(default)]
        data: Vec<OpenAiEntry>,
        #[serde(default)]
        has_more: bool,
        #[serde(default)]
        last_id: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct OpenAiEntry {
        id: String,
    }
    #[derive(serde::Deserialize)]
    struct OllamaResponse {
        #[serde(default)]
        models: Vec<OllamaEntry>,
    }
    #[derive(serde::Deserialize)]
    struct OllamaEntry {
        name: String,
    }

    #[derive(serde::Deserialize)]
    struct GeminiResponse {
        #[serde(default)]
        models: Vec<GeminiEntry>,
        #[serde(default, rename = "nextPageToken")]
        next_page_token: Option<String>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct GeminiEntry {
        name: String,
        /// Absent on some entries; treated as "no restriction".
        supported_generation_methods: Option<Vec<String>>,
    }

    let parse_err = |e: serde_json::Error| LlmError::InvalidResponse {
        provider: provider_id.to_string(),
        reason: format!("could not parse models response: {e}"),
    };

    let (ids, next) = match shape {
        ModelsShape::OpenAiData => (
            serde_json::from_slice::<OpenAiResponse>(body)
                .map_err(parse_err)?
                .data
                .into_iter()
                .map(|entry| entry.id)
                .collect::<Vec<_>>(),
            None,
        ),
        ModelsShape::AnthropicModels => {
            let page = serde_json::from_slice::<AnthropicResponse>(body).map_err(parse_err)?;
            let ids = page
                .data
                .into_iter()
                .map(|entry| entry.id)
                .collect::<Vec<_>>();
            let next = page
                .has_more
                .then_some(page.last_id)
                .flatten()
                .filter(|id| !id.trim().is_empty())
                .map(|token| NextPage {
                    param: "after_id",
                    token,
                });
            (ids, next)
        }
        ModelsShape::OllamaTags => (
            serde_json::from_slice::<OllamaResponse>(body)
                .map_err(parse_err)?
                .models
                .into_iter()
                .map(|entry| entry.name)
                .collect::<Vec<_>>(),
            None,
        ),
        ModelsShape::GeminiModels => {
            let page = serde_json::from_slice::<GeminiResponse>(body).map_err(parse_err)?;
            let ids = page
                .models
                .into_iter()
                .filter(|entry| {
                    entry
                        .supported_generation_methods
                        .as_ref()
                        .is_none_or(|methods| methods.iter().any(|m| m == "generateContent"))
                })
                .map(|entry| {
                    entry
                        .name
                        .strip_prefix("models/")
                        .map(str::to_string)
                        .unwrap_or(entry.name)
                })
                .collect::<Vec<_>>();
            let next = page
                .next_page_token
                .filter(|t| !t.trim().is_empty())
                .map(|token| NextPage {
                    param: "pageToken",
                    token,
                });
            (ids, next)
        }
    };

    Ok((
        ids.into_iter().filter(|id| !id.trim().is_empty()).collect(),
        next,
    ))
}
