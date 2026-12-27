//! Broad detection of manually-provided credentials in HTTP request parameters.
//!
//! Used by the built-in HTTP tool to decide whether approval is needed when
//! the LLM provides auth data directly in headers or URL query parameters.

/// Invisible / zero-width / bidi-spoofing Unicode characters that can be used
/// to obfuscate credential pattern matching. These are stripped before detection.
#[rustfmt::skip]
const INVISIBLE_CHARS: &[char] = &[
    '\u{200B}', // Zero Width Space
    '\u{200C}', // Zero Width Non-Joiner
    '\u{200D}', // Zero Width Joiner
    '\u{2060}', // Word Joiner
    '\u{FEFF}', // Byte Order Mark / Zero Width No-Break Space
    '\u{00AD}', // Soft Hyphen
    '\u{200E}', // Left-to-Right Mark
    '\u{200F}', // Right-to-Left Mark
    '\u{202A}', // Left-to-Right Embedding
    '\u{202B}', // Right-to-Left Embedding
    '\u{202C}', // Pop Directional Formatting
    '\u{202D}', // Left-to-Right Override
    '\u{202E}', // Right-to-Left Override
    '\u{2066}', // Left-to-Right Isolate
    '\u{2067}', // Right-to-Left Isolate
    '\u{2068}', // First Strong Isolate
    '\u{2069}', // Pop Directional Isolate
];

/// Strip invisible/zero-width characters from `s`, returning a normalized
/// string suitable for pattern matching.
fn strip_invisible_chars(s: &str) -> String {
    if s.chars().all(|c| !INVISIBLE_CHARS.contains(&c)) {
        return s.to_string();
    }
    s.chars().filter(|c| !INVISIBLE_CHARS.contains(c)).collect()
}

/// Check whether HTTP request parameters contain manually-provided credentials.
///
/// Inspects headers (name/value), URL query parameters, and URL userinfo
/// for patterns that indicate authentication data.
pub fn params_contain_manual_credentials(params: &serde_json::Value) -> bool {
    let headers = match params.get("headers") {
        Some(serde_json::Value::Object(map)) => Some(
            map.iter()
                .map(|(name, value)| (name.as_str(), value.as_str().unwrap_or("")))
                .collect::<Vec<_>>(),
        ),
        Some(serde_json::Value::Array(items)) => Some(
            items
                .iter()
                .map(|item| {
                    (
                        item.get("name").and_then(|n| n.as_str()).unwrap_or(""),
                        item.get("value").and_then(|v| v.as_str()).unwrap_or(""),
                    )
                })
                .collect::<Vec<_>>(),
        ),
        _ => None,
    };
    let empty_headers: &[(&str, &str)] = &[];
    let headers = headers.as_deref().unwrap_or(empty_headers);

    headers_contain_credentials(headers)
        || params
            .get("url")
            .and_then(|url| url.as_str())
            .is_some_and(|url| url_contains_credential_params(url) || url_contains_userinfo(url))
}

/// Check whether an HTTP URL and header list contain manually-provided
/// credentials.
pub fn http_parts_contain_manual_credentials<N, V>(url: &str, headers: &[(N, V)]) -> bool
where
    N: AsRef<str>,
    V: AsRef<str>,
{
    headers_contain_credentials(headers)
        || url_contains_credential_params(url)
        || url_contains_userinfo(url)
}

/// Header names that are exact matches for credential-carrying headers (case-insensitive).
const AUTH_HEADER_EXACT: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "x-api-key",
    "api-key",
    "x-auth-token",
    "x-token",
    "x-access-token",
    "x-session-token",
    "x-csrf-token",
    "x-secret",
    "x-api-secret",
];

/// Substrings in header names that suggest credentials (case-insensitive).
/// Note: "key" is excluded to avoid false positives like "X-Idempotency-Key".
const AUTH_HEADER_SUBSTRINGS: &[&str] = &["auth", "token", "secret", "credential", "password"];

/// Value prefixes that indicate auth schemes (case-insensitive).
const AUTH_VALUE_PREFIXES: &[&str] = &[
    "bearer ",
    "basic ",
    "token ",
    "digest ",
    "hoba ",
    "mutual ",
    "aws4-hmac-sha256 ",
];

/// URL query parameter names that are exact matches for credentials (case-insensitive).
const AUTH_QUERY_EXACT: &[&str] = &[
    "api_key",
    "apikey",
    "api-key",
    "access_token",
    "token",
    "key",
    "secret",
    "password",
    "auth",
    "auth_token",
    "session_token",
    "client_secret",
    "client_id",
    "app_key",
    "app_secret",
    "sig",
    "signature",
];

/// Substrings in query parameter names that suggest credentials (case-insensitive).
const AUTH_QUERY_SUBSTRINGS: &[&str] = &["token", "secret", "auth", "password", "credential"];

fn header_name_is_credential(name: &str) -> bool {
    let normalized = strip_invisible_chars(name);
    let lower = normalized.to_lowercase();

    if AUTH_HEADER_EXACT.contains(&lower.as_str()) {
        return true;
    }

    AUTH_HEADER_SUBSTRINGS.iter().any(|sub| lower.contains(sub))
}

fn header_value_is_credential(value: &str) -> bool {
    let normalized = strip_invisible_chars(value);
    let lower = normalized.to_lowercase();
    AUTH_VALUE_PREFIXES.iter().any(|pfx| lower.starts_with(pfx))
}

fn headers_contain_credentials<N, V>(headers: &[(N, V)]) -> bool
where
    N: AsRef<str>,
    V: AsRef<str>,
{
    headers.iter().any(|(name, value)| {
        header_name_is_credential(name.as_ref()) || header_value_is_credential(value.as_ref())
    })
}

pub(crate) fn query_param_is_credential(name: &str) -> bool {
    let normalized = strip_invisible_chars(name);
    let lower = normalized.to_lowercase();

    if AUTH_QUERY_EXACT.contains(&lower.as_str()) {
        return true;
    }

    AUTH_QUERY_SUBSTRINGS.iter().any(|sub| lower.contains(sub))
}

fn url_contains_credential_params(url: &str) -> bool {
    let normalized = strip_invisible_chars(url);
    let parsed = match url::Url::parse(&normalized) {
        Ok(u) => u,
        Err(_) => return false,
    };

    parsed
        .query_pairs()
        .any(|(name, _)| query_param_is_credential(&name))
}

/// Detect credentials embedded in URL userinfo (e.g., `https://user:pass@host/`).
fn url_contains_userinfo(url: &str) -> bool {
    let normalized = strip_invisible_chars(url);
    let parsed = match url::Url::parse(&normalized) {
        Ok(u) => u,
        Err(_) => return false,
    };

    // Non-empty username or password in the URL indicates embedded credentials
    !parsed.username().is_empty() || parsed.password().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Header name exact match ────────────────────────────────────────

    #[test]
    fn test_authorization_header_detected_cases() {
        for (case, params_2) in [
            (
                "authorization header detected",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://api.example.com",
                    "headers": {"Authorization": "Bearer token123"}
                }),
            ),
            (
                "header name case insensitive",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com",
                    "headers": {"AUTHORIZATION": "value"}
                }),
            ),
            (
                "header substring auth",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com",
                    "headers": {"X-Custom-Auth-Header": "value"}
                }),
            ),
            (
                "header substring token",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com",
                    "headers": {"X-My-Token": "value"}
                }),
            ),
            (
                "bearer value detected",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com",
                    "headers": {"X-Custom": "Bearer sk-abc123"}
                }),
            ),
            (
                "basic value detected",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com",
                    "headers": {"X-Custom": "Basic dXNlcjpwYXNz"}
                }),
            ),
            (
                "array format header name",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com",
                    "headers": [{"name": "Authorization", "value": "Bearer token"}]
                }),
            ),
            (
                "array format header value prefix",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com",
                    "headers": [{"name": "X-Custom", "value": "Token abc123"}]
                }),
            ),
            (
                "url api key param",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://api.example.com/data?api_key=abc123"
                }),
            ),
            (
                "url access token param",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://api.example.com/data?access_token=xyz"
                }),
            ),
            (
                "url query substring match",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://api.example.com/data?my_auth_code=xyz"
                }),
            ),
            (
                "url query case insensitive",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://api.example.com/data?API_KEY=abc"
                }),
            ),
            (
                "url userinfo with password detected",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://user:pass@api.example.com/data"
                }),
            ),
            (
                "url userinfo username only detected",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://apikey@api.example.com/data"
                }),
            ),
        ] {
            let params = params_2;
            assert!(params_contain_manual_credentials(&params), "{case}");
        }
    }

    #[test]
    fn test_all_exact_header_names() {
        for name in AUTH_HEADER_EXACT {
            let params = serde_json::json!({
                "method": "GET",
                "url": "https://example.com",
                "headers": {name.to_string(): "some_value"}
            });
            assert!(
                params_contain_manual_credentials(&params),
                "Header '{}' should be detected",
                name
            );
        }
    }

    // ── Header name substring match ────────────────────────────────────

    // ── Header value prefix match ──────────────────────────────────────

    // ── Array-format headers ───────────────────────────────────────────

    // ── URL query parameter detection ──────────────────────────────────

    // ── False positive checks ──────────────────────────────────────────

    #[test]
    fn test_idempotency_key_not_detected_cases() {
        for (case, params_2) in [
            (
                "idempotency key not detected",
                serde_json::json!({
                    "method": "POST",
                    "url": "https://api.example.com",
                    "headers": {"X-Idempotency-Key": "uuid-1234"}
                }),
            ),
            (
                "content type not detected",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com",
                    "headers": {"Content-Type": "application/json", "Accept": "text/html"}
                }),
            ),
            (
                "no headers no query",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com/path"
                }),
            ),
            (
                "safe query params",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://api.example.com/search?q=hello&page=1&limit=10"
                }),
            ),
            (
                "empty headers",
                serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com",
                    "headers": {}
                }),
            ),
            (
                "invalid url returns false",
                serde_json::json!({
                    "method": "GET",
                    "url": "not a url"
                }),
            ),
        ] {
            let params = params_2;
            assert!(!params_contain_manual_credentials(&params), "{case}");
        }
    }

    // ── URL userinfo detection ─────────────────────────────────────────

    #[test]
    fn test_url_without_userinfo_not_detected_by_userinfo_check() {
        // This specifically tests that url_contains_userinfo returns false
        // for a normal URL (the broader function may still detect query params).
        assert!(!url_contains_userinfo("https://api.example.com/data"));
    }

    /// Adversarial tests for credential detection with Unicode, control chars,
    /// and case folding edge cases.
    /// See <https://github.com/nearai/ironclaw/issues/1025>.
    mod adversarial {
        use super::*;

        // ── B. Unicode edge cases ────────────────────────────────────

        #[test]
        fn header_name_with_zwsp_not_detected_cases() {
            for (case, params_2) in [
                (
                    "header name with zwsp not detected",
                    serde_json::json!({
                        "method": "GET",
                        "url": "https://example.com",
                        "headers": {"Author\u{200B}ization": "Bearer token123"}
                    }),
                ),
                // ZWNJ (\u{200C}) inserted into "Authorization"
                // ZWNJ breaks the exact match for "authorization".
                // Substring check for "auth" still matches "author\u{200C}ization"
                // because to_lowercase preserves ZWNJ and "auth" appears before it.
                (
                    "zwnj in header name",
                    serde_json::json!({
                        "method": "GET",
                        "url": "https://example.com",
                        "headers": {"Author\u{200C}ization": "some_value"}
                    }),
                ),
                // Turkish İ (U+0130) lowercases to "i̇" (i + combining dot above)
                // in Unicode, but to_lowercase() in Rust follows Unicode rules.
                // "Authorization" with Turkish İ: "Authorİzation"
                // to_lowercase() of İ is "i̇" (2 chars), so "authorİzation" becomes
                // "authori̇zation" — does NOT match "authorization".
                // The substring check for "auth" WILL match though.
                (
                    "unicode case folding turkish i",
                    serde_json::json!({
                        "method": "GET",
                        "url": "https://example.com",
                        "headers": {"Author\u{0130}zation": "value"}
                    }),
                ),
                // Non-ASCII username/password in URL userinfo
                (
                    "multibyte userinfo in url",
                    serde_json::json!({
                        "method": "GET",
                        "url": "https://用户:密码@api.example.com/data"
                    }),
                ),
                // The param NAME "api_key" still matches regardless of value content.
                (
                    "null byte in query value",
                    serde_json::json!({
                        "method": "GET",
                        "url": "https://api.example.com/data?api_key=sec\x00ret"
                    }),
                ),
                // Internationalized domain name (IDN) with credential query param
                // url::Url::parse handles IDN. Credential param should still detect.
                (
                    "idn unicode hostname with credential params",
                    serde_json::json!({
                        "method": "GET",
                        "url": "https://例え.jp/api?api_key=secret123"
                    }),
                ),
            ] {
                // ZWSP in header name: "Author\u{200B}ization" is NOT "Authorization"
                let params = params_2;
                // The header NAME won't match exact "authorization" due to ZWSP.
                // But the VALUE still starts with "Bearer " — so value check catches it.
                assert!(params_contain_manual_credentials(&params), "{case}");
            }
        }

        #[test]
        fn bearer_prefix_with_zwsp_bypass() {
            // ZWSP inside "Bearer": "Bear\u{200B}er token123"
            let params = serde_json::json!({
                "method": "GET",
                "url": "https://example.com",
                "headers": {"X-Custom": "Bear\u{200B}er token123"}
            });
            // ZWSP is stripped before matching, so "Bearer " prefix IS detected.
            assert!(
                params_contain_manual_credentials(&params),
                "ZWSP-obfuscated 'Bearer' prefix must be detected after normalization"
            );
        }

        #[test]
        fn rtl_override_in_url_query_param() {
            let params = serde_json::json!({
                "method": "GET",
                "url": "https://api.example.com/data?\u{202E}api_key=secret"
            });
            // RTL override is stripped before URL parsing and query param matching,
            // so "api_key" IS detected.
            assert!(
                params_contain_manual_credentials(&params),
                "RTL-override-obfuscated 'api_key' query param must be detected after normalization"
            );
        }

        #[test]
        fn emoji_in_url_path_does_not_panic() {
            let params = serde_json::json!({
                "method": "GET",
                "url": "https://api.example.com/🔑?api_key=secret"
            });
            // url::Url::parse handles emoji in paths. Credential param should still detect.
            assert!(params_contain_manual_credentials(&params));
        }

        // ── C. Control character variants ────────────────────────────

        #[test]
        fn control_chars_in_header_name_still_detects() {
            for byte in [0x01u8, 0x02, 0x0B, 0x1F] {
                let name = format!("Authorization{}", char::from(byte));
                let params = serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com",
                    "headers": {name: "Bearer token"}
                });
                // Header name contains "auth" substring, and value starts with
                // "Bearer " — both checks should still work with trailing control char.
                assert!(
                    params_contain_manual_credentials(&params),
                    "control char 0x{:02X} appended to header name should not prevent detection",
                    byte
                );
            }
        }

        #[test]
        fn control_chars_in_header_value_breaks_prefix() {
            for byte in [0x01u8, 0x02, 0x0B, 0x1F] {
                let value = format!("Bearer{}token123456789012345", char::from(byte));
                let params = serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com",
                    "headers": {"Authorization": value}
                });
                // Header name "Authorization" is an exact match — always detected
                // regardless of value content. No panic is secondary assertion.
                assert!(
                    params_contain_manual_credentials(&params),
                    "Authorization header name should be detected regardless of value content"
                );
            }
        }

        #[test]
        fn bom_prefix_in_url() {
            let params = serde_json::json!({
                "method": "GET",
                "url": "\u{FEFF}https://api.example.com/data?api_key=secret"
            });
            // BOM is stripped before URL parsing, so the URL parses successfully
            // and the "api_key" query param IS detected.
            assert!(
                params_contain_manual_credentials(&params),
                "BOM-prefixed URL must still be parsed and 'api_key' detected after normalization"
            );
        }

        #[test]
        fn non_ascii_header_names_substring_detection() {
            // Header names with various non-ASCII characters — test both
            // detection behavior AND no-panic guarantee.
            let detected_cases = [
                ("🔑Auth", true),       // contains "auth" substring
                ("Autorización", true), // contains "auth" via to_lowercase
                ("Héader-Tökën", true), // contains "token" via "tökën"? No — "ö" ≠ "o"
            ];

            // These should NOT be detected — no auth substring
            let not_detected_cases = [
                "认证",        // Chinese — no ASCII substring match
                "Авторизация", // Russian — no ASCII substring match
            ];

            for name in not_detected_cases {
                let params = serde_json::json!({
                    "method": "GET",
                    "url": "https://example.com",
                    "headers": {name: "some_value"}
                });
                assert!(
                    !params_contain_manual_credentials(&params),
                    "non-ASCII header '{}' should not be detected (no ASCII auth substring)",
                    name
                );
            }

            // "🔑Auth" contains "auth" substring
            let params = serde_json::json!({
                "method": "GET",
                "url": "https://example.com",
                "headers": {"🔑Auth": "some_value"}
            });
            assert!(
                params_contain_manual_credentials(&params),
                "emoji+Auth header should be detected via 'auth' substring"
            );

            // "Autorización" lowercases to "autorización" — does NOT contain
            // "auth" (it has "aut" + "o", not "auth"). Document this.
            let params = serde_json::json!({
                "method": "GET",
                "url": "https://example.com",
                "headers": {"Autorización": "some_value"}
            });
            assert!(
                !params_contain_manual_credentials(&params),
                "Spanish 'Autorización' does not contain 'auth' substring — not detected"
            );

            let _ = detected_cases; // suppress unused warning
        }
    }
}
