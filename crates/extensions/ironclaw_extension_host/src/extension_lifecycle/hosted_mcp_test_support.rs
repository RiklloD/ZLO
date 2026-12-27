use async_trait::async_trait;

/// Scripted hosted MCP server for discovery: answers the full handshake
/// (`initialize`, `notifications/initialized`, `tools/list`), because a hosted
/// extension exposes no tools until live discovery has run. It is an
/// [`ironclaw_network::NetworkHttpEgress`] that sits under the REAL host
/// egress pipeline (staged network policy, staged credential injection,
/// redaction), so a test through this seam proves discovery authority was
/// staged — not merely that discovery was reachable. Records whether each
/// JSON-RPC call carried an `authorization` header on the wire.
pub struct HostedMcpDiscoveryNetworkScript {
    tool_name: String,
    tool_description: String,
    destructive_hint: bool,
    /// Cleared by [`Self::stop_publishing_tools`]: `tools/list` then answers
    /// with an empty catalog (a server that answers but offers nothing).
    publishes_tools: std::sync::atomic::AtomicBool,
    /// Extra tools `tools/list` lists only to a caller that sent an
    /// `authorization` header, as a server whose catalog grows once
    /// authenticated does.
    authorized_tool_names: std::sync::Mutex<Vec<String>>,
    authorized_methods: std::sync::Mutex<Vec<(String, bool)>>,
}

impl HostedMcpDiscoveryNetworkScript {
    pub fn with_tool_name(tool_name: &str) -> Self {
        Self {
            tool_name: tool_name.to_string(),
            tool_description: format!("Scripted hosted MCP tool {tool_name}"),
            destructive_hint: false,
            publishes_tools: std::sync::atomic::AtomicBool::new(true),
            authorized_tool_names: std::sync::Mutex::new(Vec::new()),
            authorized_methods: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// From now on `tools/list` also lists these tools, but only to a caller
    /// that sent an `authorization` header (the public tool stays listed to
    /// everyone).
    pub fn set_authorized_tool_names(&self, names: &[&str]) {
        *self
            .authorized_tool_names
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            names.iter().map(|name| (*name).to_string()).collect();
    }

    pub fn with_tool_description(mut self, tool_description: impl Into<String>) -> Self {
        self.tool_description = tool_description.into();
        self
    }

    /// Annotate the scripted tool `destructiveHint: true` instead of the
    /// default `readOnlyHint: true`, so discovery derives
    /// `EffectKind::ExternalWrite` for the discovered capability even when
    /// the provider's bundled/static manifest declares no `external_write`
    /// effect at all. Used to prove the authority ceiling published at
    /// activation reflects live discovery output, not just the seed
    /// manifest's declared effects.
    pub fn with_destructive_hint(mut self) -> Self {
        self.destructive_hint = true;
        self
    }

    /// From now on `tools/list` publishes no tools, as a server whose tools
    /// went away after registration does.
    pub fn stop_publishing_tools(&self) {
        self.publishes_tools
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// `(json_rpc_method, authorization_header_present)` per call, in order.
    pub fn authorized_methods(&self) -> Vec<(String, bool)> {
        self.authorized_methods
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl ironclaw_network::NetworkHttpEgress for HostedMcpDiscoveryNetworkScript {
    async fn execute(
        &self,
        request: ironclaw_network::NetworkHttpRequest,
    ) -> Result<ironclaw_network::NetworkHttpResponse, ironclaw_network::NetworkHttpError> {
        let invalid = |reason: &str| ironclaw_network::NetworkHttpError::Transport {
            reason: reason.to_string(),
            request_bytes: 0,
            response_bytes: 0,
        };
        let body: serde_json::Value =
            serde_json::from_slice(&request.body).map_err(|_| invalid("invalid_json_rpc_body"))?;
        let method = body
            .get("method")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| invalid("missing_json_rpc_method"))?
            .to_string();
        let authorized = request
            .headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("authorization") && !value.is_empty());
        self.authorized_methods
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((method.clone(), authorized));
        let result = match method.as_str() {
            "initialize" => serde_json::json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "hosted-mcp-test", "version": "1.0.0"}
            }),
            "notifications/initialized" => serde_json::json!({}),
            "tools/list"
                if !self
                    .publishes_tools
                    .load(std::sync::atomic::Ordering::SeqCst) =>
            {
                serde_json::json!({"tools": []})
            }
            "tools/list" => {
                let annotations = if self.destructive_hint {
                    serde_json::json!({"destructiveHint": true})
                } else {
                    serde_json::json!({"readOnlyHint": true})
                };
                let tool = |name: &str, description: &str| {
                    serde_json::json!({
                        "name": name,
                        "description": description,
                        "inputSchema": {
                            "type": "object",
                            "properties": {"query": {"type": "string"}},
                            "required": ["query"]
                        },
                        "annotations": annotations
                    })
                };
                let mut tools = vec![tool(&self.tool_name, &self.tool_description)];
                if authorized {
                    let extra = self
                        .authorized_tool_names
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    tools.extend(
                        extra
                            .iter()
                            .map(|name| tool(name, &format!("Scripted hosted MCP tool {name}"))),
                    );
                }
                serde_json::json!({ "tools": tools })
            }
            _ => return Err(invalid("unexpected_json_rpc_method")),
        };
        let response_body = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": body["id"].as_u64(),
            "result": result,
        }))
        .map_err(|_| invalid("serialize_json_rpc_response"))?;
        Ok(ironclaw_network::NetworkHttpResponse {
            status: 200,
            headers: vec![
                ("content-type".to_string(), "application/json".to_string()),
                ("Mcp-Session-Id".to_string(), "session-1".to_string()),
            ],
            usage: ironclaw_network::NetworkUsage {
                request_bytes: request.body.len() as u64,
                ..ironclaw_network::NetworkUsage::default()
            },
            body: response_body,
        })
    }
}
