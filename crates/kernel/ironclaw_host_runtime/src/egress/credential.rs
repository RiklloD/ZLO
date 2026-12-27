use base64::Engine;
use ironclaw_host_api::{
    http::{
        RuntimeCredentialInjection, RuntimeCredentialSource, RuntimeCredentialTarget,
        RuntimeHttpEgressError, RuntimeHttpEgressRequest,
    },
    ids::{CapabilityId, SecretHandle},
    runtime::RuntimeKind,
};
use ironclaw_network::is_rfc3986_unreserved_segment;
use ironclaw_safety::redaction_values_for_secret;
use ironclaw_secrets::SecretMaterial;
use secrecy::{
    ExposeSecret,
    zeroize::{Zeroize, Zeroizing},
};

use crate::obligations::RuntimeSecretInjectionStore;

#[derive(Clone, PartialEq, Eq)]
struct CredentialCacheKey {
    capability_id: CapabilityId,
    handle: SecretHandle,
}

struct CredentialCacheEntry {
    key: CredentialCacheKey,
    /// Resolved secret material kept inside `SecretString` so the bytes are
    /// zeroized when this entry, and its enclosing `Vec`, are dropped at the
    /// end of the egress call. Holding plaintext as `String` here instead
    /// would leave the credential on the heap for the duration of the request,
    /// defeating `SecretMaterial::ZeroizeOnDrop`.
    value: Option<SecretMaterial>,
}

/// The capability whose staged obligation supplies this credential. Staged
/// obligations are the only source; a request that names the secret store
/// directly is refused.
fn staged_capability(
    injection: &RuntimeCredentialInjection,
) -> Result<&CapabilityId, RuntimeHttpEgressError> {
    match &injection.source {
        RuntimeCredentialSource::StagedObligation { capability_id } => Ok(capability_id),
        RuntimeCredentialSource::SecretStoreLease => Err(RuntimeHttpEgressError::Credential {
            reason: "direct secret-store leases are unavailable for production runtime egress"
                .to_string(),
        }),
    }
}

pub(crate) fn validate_sources_for_request(
    request: &RuntimeHttpEgressRequest,
) -> Result<(), RuntimeHttpEgressError> {
    for injection in &request.credential_injections {
        if staged_capability(injection)? != &request.capability_id {
            return Err(RuntimeHttpEgressError::Credential {
                reason: "staged credential capability does not match request capability"
                    .to_string(),
            });
        }
    }
    Ok(())
}

pub(crate) fn apply_credential_injections(
    secret_injections: Option<&RuntimeSecretInjectionStore>,
    request: &mut RuntimeHttpEgressRequest,
) -> Result<Vec<String>, RuntimeHttpEgressError> {
    let mut redaction_values = Vec::new();
    let mut credential_materials = Vec::new();
    let mut parsed_url = None;
    let credential_injections = std::mem::take(&mut request.credential_injections);
    let post_injection_body_limit = credential_injections
        .iter()
        .filter_map(|injection| match &injection.target {
            RuntimeCredentialTarget::BodyJsonPointer {
                post_injection_body_limit_bytes,
                ..
            } => *post_injection_body_limit_bytes,
            _ => None,
        })
        .min();
    for injection in &credential_injections {
        let value = match credential_value_for_injection(
            &mut credential_materials,
            secret_injections,
            request,
            injection,
        ) {
            Ok(value) => value,
            Err(error) => {
                restore_staged_secrets(secret_injections, request, &mut credential_materials);
                request.credential_injections = credential_injections;
                return Err(error);
            }
        };
        let Some(value) = value else {
            continue;
        };
        // Borrow the plaintext only for the narrow window where the
        // egress code needs it (header/query injection + redaction-token
        // generation). The `SecretMaterial` stays inside the cache; the
        // exposed `&str` does not outlive this loop iteration. Plaintext
        // does land in `request.headers` and `redaction_values` after
        // injection because the network layer and response-body scanner
        // consume raw bytes, but the cache itself never holds a non-zeroizing
        // copy.
        let plaintext = value.expose_secret();
        let derived_redaction_values = match apply_credential_injection(
            request,
            &mut parsed_url,
            &injection.target,
            plaintext,
        ) {
            Ok(values) => values,
            Err(error) => {
                restore_staged_secrets(secret_injections, request, &mut credential_materials);
                request.credential_injections = credential_injections;
                return Err(error);
            }
        };
        redaction_values.extend(redaction_values_for_secret(plaintext));
        redaction_values.extend(derived_redaction_values);
    }
    if let Some(url) = parsed_url {
        request.url = url.to_string();
    }
    if post_injection_body_limit.is_some_and(|limit| request.body.len() as u64 > limit) {
        let request_bytes = request.body.len() as u64;
        restore_staged_secrets(secret_injections, request, &mut credential_materials);
        request.credential_injections = credential_injections;
        request.body.zeroize();
        return Err(RuntimeHttpEgressError::Request {
            reason: "post-injection request body exceeds its approved limit".to_string(),
            request_bytes,
            response_bytes: 0,
        });
    }
    Ok(redaction_values)
}

fn restore_staged_secrets(
    secret_injections: Option<&RuntimeSecretInjectionStore>,
    request: &RuntimeHttpEgressRequest,
    cache: &mut Vec<CredentialCacheEntry>,
) {
    if runtime_reuses_staged_credentials(request.runtime) {
        return;
    }
    let Some(secret_injections) = secret_injections else {
        return;
    };
    for entry in cache.drain(..) {
        let CredentialCacheKey {
            capability_id,
            handle,
        } = entry.key;
        let Some(material) = entry.value else {
            continue;
        };
        if let Err(error) =
            secret_injections.insert(&request.scope, &capability_id, &handle, material)
        {
            tracing::debug!(
                error = ?error,
                capability_id = %capability_id,
                "runtime HTTP egress failed to restore staged secret after injection failure"
            );
        }
    }
}

fn credential_value_for_injection<'cache>(
    cache: &'cache mut Vec<CredentialCacheEntry>,
    secret_injections: Option<&RuntimeSecretInjectionStore>,
    request: &RuntimeHttpEgressRequest,
    injection: &RuntimeCredentialInjection,
) -> Result<Option<&'cache SecretMaterial>, RuntimeHttpEgressError> {
    let capability_id = staged_capability(injection)?;
    let key = CredentialCacheKey {
        capability_id: capability_id.clone(),
        handle: injection.handle.clone(),
    };
    if let Some(idx) = cache.iter().position(|entry| entry.key == key) {
        // Negative cache hit (missing optional credential on a prior pass)
        // must still error out if *this* injection marks the same handle as
        // required. `required` is per-injection, not per-cache-entry.
        if cache[idx].value.is_none() && injection.required {
            return Err(RuntimeHttpEgressError::Credential {
                reason: "required credential is unavailable".to_string(),
            });
        }
        return Ok(cache[idx].value.as_ref());
    }

    let value = staged_secret_for_injection(secret_injections, request, capability_id, injection)?;
    let pushed_index = cache.len();
    cache.push(CredentialCacheEntry { key, value });
    Ok(cache[pushed_index].value.as_ref())
}

fn staged_secret_for_injection(
    secret_injections: Option<&RuntimeSecretInjectionStore>,
    request: &RuntimeHttpEgressRequest,
    capability_id: &CapabilityId,
    injection: &RuntimeCredentialInjection,
) -> Result<Option<SecretMaterial>, RuntimeHttpEgressError> {
    let Some(secret_injections) = secret_injections else {
        return missing_runtime_credential(injection.required);
    };
    let material = if runtime_reuses_staged_credentials(request.runtime) {
        secret_injections.clone_material(&request.scope, capability_id, &injection.handle)
    } else {
        secret_injections.take(&request.scope, capability_id, &injection.handle)
    };
    match material {
        Ok(Some(material)) => Ok(Some(material)),
        Ok(None) => missing_runtime_credential(injection.required),
        Err(_) => Err(RuntimeHttpEgressError::Credential {
            reason: "runtime credential injection store unavailable".to_string(),
        }),
    }
}

fn runtime_reuses_staged_credentials(runtime: RuntimeKind) -> bool {
    // Multi-call runtimes borrow invocation-scoped staged credentials until
    // the capability dispatch completes or aborts. A sandboxed shell
    // invocation makes many outbound calls (e.g. `npm install` hitting a
    // registry repeatedly), so it belongs in this set too — single-use
    // (`take`) would 403 every call after the first.
    matches!(
        runtime,
        RuntimeKind::Mcp | RuntimeKind::Wasm | RuntimeKind::Sandbox
    )
}

fn missing_runtime_credential(
    required: bool,
) -> Result<Option<SecretMaterial>, RuntimeHttpEgressError> {
    if required {
        Err(RuntimeHttpEgressError::Credential {
            reason: "required credential is unavailable".to_string(),
        })
    } else {
        Ok(None)
    }
}

fn apply_credential_injection(
    request: &mut RuntimeHttpEgressRequest,
    parsed_url: &mut Option<url::Url>,
    target: &RuntimeCredentialTarget,
    value: &str,
) -> Result<Vec<String>, RuntimeHttpEgressError> {
    target
        .validate_declaration()
        .map_err(|_| RuntimeHttpEgressError::Credential {
            reason: "credential injection target is invalid".to_string(),
        })?;
    // Every injection kind attaches a secret to the outbound request, so every
    // one of them needs TLS — this used to be checked for `PathPlaceholder`
    // alone, leaving `Header`, `QueryParam` and `BodyJsonPointer` free to put a
    // bearer token on a plaintext `http://` URL (#7144). Transport
    // confidentiality rested entirely on upstream validators; the manifest
    // audience gate does reject non-https for WASM/MCP, but
    // `host_port::stage_credentials` performs no audience match at all, so
    // nothing guaranteed it here. This is the point that attaches the
    // credential, so this is where it fails closed.
    //
    // One exception, ruled 2026-08-05 (PROPOSAL §12.13 D-R): a **literal
    // loopback host**, decided by the same `is_loopback_host` predicate that
    // `validate_trace_commons_ingest_url` and the Trace Commons onboarding
    // invite already trust for exactly this class of call. Local-first
    // standalone deployments run credentialed services on `127.0.0.1` (the
    // Trace Commons agent path mints its login link through this chokepoint),
    // and traffic that never leaves the host has no interception surface for
    // TLS to defend against. The carve-out is literal loopback only — the
    // predicate does no DNS resolution, so a hostname that merely *resolves*
    // to loopback does not qualify — and the extension's declared egress
    // allowlist still bounds which hosts a credential can reach at all.
    {
        let url = parsed_request_url(&request.url, parsed_url)?;
        let literal_loopback = url
            .host_str()
            .is_some_and(ironclaw_trace_commons::onboarding::invite::is_loopback_host);
        if url.scheme() != "https" && !literal_loopback {
            return Err(RuntimeHttpEgressError::Credential {
                reason: "credential injection requires HTTPS (or a literal loopback host)"
                    .to_string(),
            });
        }
    }
    match target {
        RuntimeCredentialTarget::Header { name, prefix } => {
            let injected = match prefix {
                Some(prefix) => format!("{prefix}{value}"),
                None => value.to_string(),
            };
            if injected.chars().any(char::is_control) {
                return Err(RuntimeHttpEgressError::Credential {
                    reason: "credential injection header value is invalid".to_string(),
                });
            }
            push_injected_header(request, name, injected)?;
        }
        RuntimeCredentialTarget::Basic { username } => {
            if value.chars().any(char::is_control) {
                return Err(RuntimeHttpEgressError::Credential {
                    reason: "credential injection basic secret is invalid".to_string(),
                });
            }
            let joined = Zeroizing::new(format!("{username}:{value}"));
            let encoded = base64::engine::general_purpose::STANDARD.encode(joined.as_bytes());
            let authorization = format!("Basic {encoded}");
            push_injected_header(request, "Authorization", authorization.clone())?;
            let mut derived_redaction_values = redaction_values_for_secret(&encoded);
            derived_redaction_values.extend(redaction_values_for_secret(&authorization));
            return Ok(derived_redaction_values);
        }
        RuntimeCredentialTarget::QueryParam { name } => {
            let url = parsed_request_url(&request.url, parsed_url)?;
            url.query_pairs_mut().append_pair(name, value);
        }
        RuntimeCredentialTarget::PathPlaceholder { placeholder } => {
            if !is_rfc3986_unreserved_segment(placeholder) {
                return Err(RuntimeHttpEgressError::Credential {
                    reason: "credential injection path placeholder is invalid".to_string(),
                });
            }
            let url = parsed_request_url(&request.url, parsed_url)?;
            let Some(_) = url.path_segments() else {
                return Err(RuntimeHttpEgressError::Credential {
                    reason: "credential injection target URL has no path segments".to_string(),
                });
            };
            let path = url.path().to_string();
            let path = path.strip_prefix('/').unwrap_or(&path);
            // Two placeholder shapes, exactly one injection site total:
            //  - whole-segment: a path segment equal to the bare placeholder
            //    (historic shape; value stays RFC3986-unreserved), and
            //  - braced in-segment: `{placeholder}` embedded inside a segment
            //    (e.g. a Bot-API-style `/bot{bot_token}/sendMessage`),
            //    where the value additionally admits `:` — a legal pchar the
            //    Bot API token format requires. Neither shape ever admits
            //    `/`, `%`, braces, or control bytes, so a substituted value
            //    cannot add segments, escape sequences, or nested
            //    placeholders.
            // `url::Url::parse` percent-encodes braces, so the braced shape
            // appears in the parsed path as `%7B<placeholder>%7D`. Match both
            // spellings; substitution happens on the parsed path string.
            let braced_literal = format!("{{{placeholder}}}");
            let braced_encoded = format!("%7B{placeholder}%7D");
            let whole_segment_count = path
                .split('/')
                .filter(|segment| *segment == placeholder)
                .count();
            let braced_count = path.matches(braced_literal.as_str()).count()
                + path.matches(braced_encoded.as_str()).count();
            match (whole_segment_count, braced_count) {
                (1, 0) => {
                    if !is_rfc3986_unreserved_segment(value) {
                        return Err(RuntimeHttpEgressError::Credential {
                            reason: "credential injection path value is invalid".to_string(),
                        });
                    }
                    let mut rewritten_path = String::with_capacity(path.len() + value.len());
                    for (index, segment) in path.split('/').enumerate() {
                        if index > 0 {
                            rewritten_path.push('/');
                        }
                        if segment == placeholder {
                            rewritten_path.push_str(value);
                        } else {
                            rewritten_path.push_str(segment);
                        }
                    }
                    url.set_path(&rewritten_path);
                }
                (0, 1) => {
                    if !is_in_segment_path_credential_value(value) {
                        return Err(RuntimeHttpEgressError::Credential {
                            reason: "credential injection path value is invalid".to_string(),
                        });
                    }
                    let rewritten_path = if path.contains(braced_encoded.as_str()) {
                        path.replacen(braced_encoded.as_str(), value, 1)
                    } else {
                        path.replacen(braced_literal.as_str(), value, 1)
                    };
                    url.set_path(&rewritten_path);
                }
                (0, 0) => {
                    return Err(RuntimeHttpEgressError::Credential {
                        reason: "credential injection path placeholder was not found".to_string(),
                    });
                }
                _ => {
                    return Err(RuntimeHttpEgressError::Credential {
                        reason: "credential injection path placeholder must appear exactly once"
                            .to_string(),
                    });
                }
            }
        }
        RuntimeCredentialTarget::BodyJsonPointer { pointer, .. } => {
            let mut parsed: serde_json::Value =
                serde_json::from_slice(&request.body).map_err(|_| {
                    RuntimeHttpEgressError::Credential {
                        reason: "credential injection body is not valid JSON".to_string(),
                    }
                })?;
            insert_body_secret_at_pointer(&mut parsed, pointer, value)?;
            request.body =
                serde_json::to_vec(&parsed).map_err(|_| RuntimeHttpEgressError::Credential {
                    reason: "credential injection body did not re-serialize".to_string(),
                })?;
        }
        RuntimeCredentialTarget::VapidAuthorization => {
            let now_unix_seconds = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs())
                .map_err(|_| RuntimeHttpEgressError::Credential {
                    reason: "system clock is before the Unix epoch".to_string(),
                })?;
            let url = parsed_request_url(&request.url, parsed_url)?;
            let header_value =
                super::vapid::vapid_authorization_header(value, url, now_unix_seconds).map_err(
                    |error| RuntimeHttpEgressError::Credential {
                        reason: error.sanitized_reason().to_string(),
                    },
                )?;
            push_injected_header(request, "authorization", header_value.clone())?;
            return Ok(redaction_values_for_secret(&header_value));
        }
    }
    Ok(Vec::new())
}

/// Push an injected header, rejecting the request when a header with the same
/// name (case-insensitive) already exists — either supplied by the caller or
/// injected by an earlier credential. A proxy or origin may select either of
/// two colliding `Authorization` fields, so the request could execute under a
/// different identity than the credential the caller approved.
fn push_injected_header(
    request: &mut RuntimeHttpEgressRequest,
    name: &str,
    value: String,
) -> Result<(), RuntimeHttpEgressError> {
    if request
        .headers
        .iter()
        .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
    {
        return Err(RuntimeHttpEgressError::Credential {
            reason: format!("credential injection header '{name}' duplicates an existing header"),
        });
    }
    request.headers.push((name.to_string(), value));
    Ok(())
}

/// Insert `value` as a JSON string at the RFC 6901 `pointer`. The parent must
/// be an existing JSON object and the leaf key must be absent: an adapter
/// that pre-populates the field (or a pointer into a non-object) fails the
/// request closed rather than silently overwriting or fabricating structure.
fn insert_body_secret_at_pointer(
    body: &mut serde_json::Value,
    pointer: &str,
    value: &str,
) -> Result<(), RuntimeHttpEgressError> {
    fn credential_error(reason: &str) -> RuntimeHttpEgressError {
        RuntimeHttpEgressError::Credential {
            reason: reason.to_string(),
        }
    }
    let (parent_pointer, leaf) = pointer
        .rsplit_once('/')
        .ok_or_else(|| credential_error("credential injection body pointer is invalid"))?;
    let leaf = leaf.replace("~1", "/").replace("~0", "~");
    if leaf.is_empty() {
        return Err(credential_error(
            "credential injection body pointer is invalid",
        ));
    }
    let parent = if parent_pointer.is_empty() {
        &mut *body
    } else {
        body.pointer_mut(parent_pointer).ok_or_else(|| {
            credential_error("credential injection body pointer parent is missing")
        })?
    };
    let object = parent.as_object_mut().ok_or_else(|| {
        credential_error("credential injection body pointer parent is not an object")
    })?;
    if object.contains_key(&leaf) {
        return Err(credential_error(
            "credential injection body field is already present",
        ));
    }
    object.insert(leaf, serde_json::Value::String(value.to_string()));
    Ok(())
}

/// Charset for braced in-segment path credentials: RFC3986 unreserved plus
/// `:` (a legal `pchar`), which messenger bot-token formats require. Excludes every
/// delimiter that could alter URL structure (`/`, `%`, `?`, `#`, braces) and
/// all control bytes.
fn is_in_segment_path_credential_value(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b':')
        })
}

fn parsed_request_url<'a>(
    raw_url: &str,
    parsed_url: &'a mut Option<url::Url>,
) -> Result<&'a mut url::Url, RuntimeHttpEgressError> {
    if parsed_url.is_none() {
        *parsed_url =
            Some(
                url::Url::parse(raw_url).map_err(|_| RuntimeHttpEgressError::Credential {
                    reason: "credential injection target URL is invalid".to_string(),
                })?,
            );
    }
    parsed_url
        .as_mut()
        .ok_or_else(|| RuntimeHttpEgressError::Credential {
            reason: "credential injection target URL is invalid".to_string(),
        })
}

/// The credential material cache value field must hold a `ZeroizeOnDrop`
/// carrier. Holding the leased plaintext as `Option<String>` (the original
/// bug) leaves it on the heap until the cache `Vec` is dropped at end-of-call,
/// then frees the bytes without wiping. This `const _: fn(...) = ...`
/// references the field's inner type through a `ZeroizeOnDrop`-bounded helper,
/// so any refactor that downgrades the field to a non-zeroizing type (e.g.
/// plain `Option<String>`) stops the crate from compiling rather than waiting
/// for a test run. `String` implements `Zeroize` but not `ZeroizeOnDrop`, so
/// the constraint fires on exactly the bug shape this guard protects against.
/// The function is never called — only type-checked.
const _: fn(&CredentialCacheEntry) = |entry| {
    fn require_zeroize_on_drop<T: ?Sized + secrecy::zeroize::ZeroizeOnDrop>(_: &T) {}
    if let Some(value) = entry.value.as_ref() {
        require_zeroize_on_drop(value);
    }
};

#[cfg(test)]
mod tests {
    use super::*;

    /// `Mcp`/`Wasm`/`Sandbox` are multi-call runtimes: one invocation makes
    /// many outbound calls (a sandboxed shell running `npm install` hits the
    /// registry repeatedly), so the staged credential must survive repeated
    /// reads (`clone_material`) rather than being consumed after the first
    /// (`take`). `Script` is asserted `false` alongside so this test would
    /// fail if the predicate were made unconditionally `true`.
    #[test]
    fn runtime_reuses_staged_credentials_covers_multi_call_lanes_only() {
        assert!(runtime_reuses_staged_credentials(RuntimeKind::Mcp));
        assert!(runtime_reuses_staged_credentials(RuntimeKind::Wasm));
        assert!(runtime_reuses_staged_credentials(RuntimeKind::Sandbox));
        assert!(!runtime_reuses_staged_credentials(RuntimeKind::Script));
    }
}

#[cfg(test)]
mod path_placeholder_tests {
    use super::*;
    use ironclaw_host_api::{
        action::{NetworkMethod, NetworkPolicy},
        http::{RuntimeCredentialInjection, RuntimeCredentialSource, RuntimeHttpEgressRequest},
        ids::{CapabilityId, InvocationId, TenantId, UserId},
        resource::ResourceScope,
        runtime::RuntimeKind,
    };

    fn request_with_url(url: &str) -> RuntimeHttpEgressRequest {
        RuntimeHttpEgressRequest {
            runtime: RuntimeKind::Script,
            scope: ResourceScope {
                tenant_id: TenantId::new("tenant1").unwrap(),
                user_id: UserId::new("user1").unwrap(),
                agent_id: None,
                project_id: None,
                mission_id: None,
                thread_id: None,
                invocation_id: InvocationId::new(),
            },
            capability_id: CapabilityId::new("runtime.http").unwrap(),
            method: NetworkMethod::Post,
            url: url.to_string(),
            headers: vec![],
            body: Vec::new(),
            network_policy: NetworkPolicy {
                allowed_targets: vec![],
                deny_private_ip_ranges: true,
                max_egress_bytes: Some(4096),
            },
            credential_injections: vec![],
            response_body_limit: Some(4096),
            save_body_to: None,
            timeout_ms: None,
        }
    }

    fn apply_path_placeholder(
        url: &str,
        placeholder: &str,
        secret_value: &str,
    ) -> Result<String, RuntimeHttpEgressError> {
        let store = RuntimeSecretInjectionStore::default();
        let mut request = request_with_url(url);
        let handle = SecretHandle::new("path-credential").unwrap();
        store
            .insert(
                &request.scope,
                &request.capability_id,
                &handle,
                SecretMaterial::from(secret_value.to_string()),
            )
            .unwrap();
        request
            .credential_injections
            .push(RuntimeCredentialInjection {
                handle,
                source: RuntimeCredentialSource::StagedObligation {
                    capability_id: request.capability_id.clone(),
                },
                target: RuntimeCredentialTarget::PathPlaceholder {
                    placeholder: placeholder.to_string(),
                },
                required: true,
            });
        apply_credential_injections(Some(&store), &mut request)?;
        Ok(request.url.clone())
    }

    fn apply_body_pointer(
        body: &[u8],
        pointer: &str,
        secret_value: &str,
    ) -> Result<Vec<u8>, RuntimeHttpEgressError> {
        let store = RuntimeSecretInjectionStore::default();
        let mut request = request_with_url("https://vendor.example/api/setWebhook");
        request.body = body.to_vec();
        let handle = SecretHandle::new("body-credential").unwrap();
        store
            .insert(
                &request.scope,
                &request.capability_id,
                &handle,
                SecretMaterial::from(secret_value.to_string()),
            )
            .unwrap();
        request
            .credential_injections
            .push(RuntimeCredentialInjection {
                handle,
                source: RuntimeCredentialSource::StagedObligation {
                    capability_id: request.capability_id.clone(),
                },
                target: RuntimeCredentialTarget::BodyJsonPointer {
                    pointer: pointer.to_string(),
                    post_injection_body_limit_bytes: None,
                },
                required: true,
            });
        apply_credential_injections(Some(&store), &mut request)?;
        Ok(request.body.clone())
    }

    #[test]
    fn body_json_pointer_inserts_the_secret_value_into_the_json_body() {
        let body = apply_body_pointer(
            br#"{"url":"https://hooks.example/updates"}"#,
            "/secret_token",
            "wh-secret-1",
        )
        .expect("body injection succeeds");
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["secret_token"], "wh-secret-1");
        assert_eq!(parsed["url"], "https://hooks.example/updates");
    }

    #[test]
    fn body_json_pointer_supports_nested_parents_and_escaped_leaves() {
        let body = apply_body_pointer(br#"{"outer":{}}"#, "/outer/se~1cret~0", "v")
            .expect("nested injection succeeds");
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["outer"]["se/cret~"], "v");
    }

    #[test]
    fn body_json_pointer_fails_closed_on_bad_bodies_and_pointers() {
        for (body, pointer) in [
            // not JSON at all
            (&b"not json"[..], "/secret_token"),
            // the field is already present: never overwrite silently
            (&br#"{"secret_token":"pre"}"#[..], "/secret_token"),
            // parent object missing: never fabricate structure
            (&br#"{}"#[..], "/missing/secret_token"),
            // top-level is not an object
            (&br#"[]"#[..], "/secret_token"),
        ] {
            let error = apply_body_pointer(body, pointer, "v").expect_err("must fail closed");
            assert!(matches!(error, RuntimeHttpEgressError::Credential { .. }));
        }
    }

    #[test]
    fn braced_in_segment_placeholder_substitutes_bot_api_shaped_token() {
        let url = apply_path_placeholder(
            "https://bot-api.example.com/bot{vendor_bot_token}/sendMessage",
            "vendor_bot_token",
            "123456:AA-test_token.abc~",
        )
        .expect("in-segment substitution succeeds");
        assert_eq!(
            url,
            "https://bot-api.example.com/bot123456:AA-test_token.abc~/sendMessage"
        );
    }

    #[test]
    fn braced_in_segment_value_rejects_structural_bytes() {
        for value in ["a/b", "a%2Fb", "a{b}", "a?b", "a#b", "", "a b"] {
            let error = apply_path_placeholder(
                "https://bot-api.example.com/bot{vendor_bot_token}/sendMessage",
                "vendor_bot_token",
                value,
            )
            .expect_err("structural bytes must be rejected");
            assert!(matches!(error, RuntimeHttpEgressError::Credential { .. }));
        }
    }

    #[test]
    fn braced_placeholder_must_appear_exactly_once() {
        let error = apply_path_placeholder(
            "https://bot-api.example.com/bot{vendor_bot_token}/x/{vendor_bot_token}",
            "vendor_bot_token",
            "123456:AAtoken",
        )
        .expect_err("duplicate placeholders must be rejected");
        assert!(matches!(error, RuntimeHttpEgressError::Credential { .. }));
    }

    #[test]
    fn mixed_whole_segment_and_braced_placeholders_are_rejected() {
        let error = apply_path_placeholder(
            "https://api.example.test/vendor_bot_token/bot{vendor_bot_token}/send",
            "vendor_bot_token",
            "tokenvalue",
        )
        .expect_err("mixed placeholder shapes must be rejected");
        assert!(matches!(error, RuntimeHttpEgressError::Credential { .. }));
    }

    #[test]
    fn whole_segment_mode_still_rejects_colon_values() {
        let error = apply_path_placeholder(
            "https://api.example.test/credential_slot/run",
            "credential_slot",
            "123456:AAtoken",
        )
        .expect_err("whole-segment values stay RFC3986-unreserved");
        assert!(matches!(error, RuntimeHttpEgressError::Credential { .. }));
    }

    #[test]
    fn whole_segment_mode_still_substitutes_unreserved_values() {
        let url = apply_path_placeholder(
            "https://api.example.test/credential_slot/run",
            "credential_slot",
            "plain-token_1.2~",
        )
        .expect("whole-segment substitution unchanged");
        assert_eq!(url, "https://api.example.test/plain-token_1.2~/run");
    }
}
