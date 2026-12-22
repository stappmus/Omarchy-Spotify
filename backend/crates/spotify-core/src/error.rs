use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    UnsupportedVersion,
    InvalidRequest,
    UnknownMethod,
    Cancelled,
    Timeout,
    Busy,
    Unauthenticated,
    StaleAccount,
    PremiumRequired,
    EntitlementUnknown,
    Offline,
    ProviderIncompatible,
    DeviceUnavailable,
    DeviceRestricted,
    AudioKeyUnavailable,
    ReceiverError,
    LanError,
    NotFound,
    Conflict,
    RateLimited,
    UnsupportedFeature,
    MutationUncertain,
    InternalError,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedVersion => "unsupported_version",
            Self::InvalidRequest => "invalid_request",
            Self::UnknownMethod => "unknown_method",
            Self::Cancelled => "cancelled",
            Self::Timeout => "timeout",
            Self::Busy => "busy",
            Self::Unauthenticated => "unauthenticated",
            Self::StaleAccount => "stale_account",
            Self::PremiumRequired => "premium_required",
            Self::EntitlementUnknown => "entitlement_unknown",
            Self::Offline => "offline",
            Self::ProviderIncompatible => "provider_incompatible",
            Self::DeviceUnavailable => "device_unavailable",
            Self::DeviceRestricted => "device_restricted",
            Self::AudioKeyUnavailable => "audio_key_unavailable",
            Self::ReceiverError => "receiver_error",
            Self::LanError => "lan_error",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::RateLimited => "rate_limited",
            Self::UnsupportedFeature => "unsupported_feature",
            Self::MutationUncertain => "mutation_uncertain",
            Self::InternalError => "internal_error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default)]
    pub uncertain: bool,
}

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: redact_secrets(&message.into()),
            retryable: matches!(
                code,
                ErrorCode::Timeout
                    | ErrorCode::Busy
                    | ErrorCode::Offline
                    | ErrorCode::RateLimited
                    | ErrorCode::EntitlementUnknown
            ),
            uncertain: matches!(code, ErrorCode::MutationUncertain),
        }
    }

    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn with_uncertain(mut self, uncertain: bool) -> Self {
        self.uncertain = uncertain;
        if uncertain {
            self.retryable = false;
        }
        self
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for ApiError {}

/// Scrubs bearer tokens, query secrets, header values, and JSON credential
/// fields before an error reaches the UI or logs. Safe on arbitrary UTF-8.
pub fn redact_secrets(input: &str) -> String {
    // Bound input safely on a char boundary before scanning.
    let bounded = truncate_utf8(input, 4096);
    let mut out = String::with_capacity(bounded.len().min(512));
    let mut rest = bounded;
    let mut iterations = 0usize;

    while !rest.is_empty() && iterations < 32 {
        iterations += 1;
        let lower = rest.to_ascii_lowercase();
        let Some((prefix_end, is_json_key)) = find_secret_marker(&lower) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..prefix_end]);
        let mut after = &rest[prefix_end..];
        // Skip optional whitespace and opening quote/colon after marker.
        let trimmed_ws = after.trim_start_matches([' ', '\t']);
        after = trimmed_ws;
        if is_json_key && after.starts_with(':') {
            out.push(':');
            after = after[1..].trim_start_matches([' ', '\t']);
        }
        let is_auth_header = lower[..prefix_end].ends_with("authorization:");
        let skip = if let Some(inner) = after.strip_prefix('"') {
            inner.find('"').map(|i| i + 2).unwrap_or(after.len())
        } else if let Some(inner) = after.strip_prefix('[') {
            inner.find(']').map(|i| i + 2).unwrap_or(after.len())
        } else if let Some(inner) = after.strip_prefix('\'') {
            inner.find('\'').map(|i| i + 2).unwrap_or(after.len())
        } else {
            let first_end = after
                .find(|c: char| c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | '}'))
                .unwrap_or(after.len());
            let first_word = &after[..first_end];
            if is_auth_header
                && (first_word.eq_ignore_ascii_case("bearer")
                    || first_word.eq_ignore_ascii_case("basic"))
            {
                let tail = &after[first_end..];
                let ws_len = tail.len() - tail.trim_start_matches([' ', '\t']).len();
                let after_ws = &tail[ws_len..];
                let token_end = after_ws
                    .find(|c: char| c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | '}'))
                    .unwrap_or(after_ws.len());
                first_end + ws_len + token_end
            } else {
                first_end
            }
        };
        out.push_str("[redacted]");
        rest = &after[skip..];
    }

    truncate_utf8(&out, 512).to_string()
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn find_secret_marker(lower: &str) -> Option<(usize, bool)> {
    const MARKERS: &[(&str, bool)] = &[
        ("bearer ", false),
        ("access_token=", false),
        ("refresh_token=", false),
        ("client_secret=", false),
        ("client-token:", false),
        ("authorization:", false),
        ("\"access_token\"", true),
        ("\"refresh_token\"", true),
        ("\"auth_data\"", true),
        ("\"device_code\"", true),
        ("\"token\"", true),
    ];
    let mut best: Option<(usize, bool)> = None;
    for &(marker, is_json) in MARKERS {
        if let Some(idx) = lower.find(marker) {
            let end = idx + marker.len();
            if best.is_none_or(|(b, _)| end < b) {
                best = Some((end, is_json));
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_tokens_headers_and_json_fields() {
        let msg = r#"HTTP 401 Authorization: Bearer TOPSECRET_TOKEN_99 Bearer eyJhbGciOi.secret.token {"access_token": "abc123", "auth_data": [1, 2, 3]} while calling /v1"#;
        let redacted = redact_secrets(msg);
        assert!(!redacted.contains("TOPSECRET_TOKEN_99"));
        assert!(!redacted.contains("eyJhbGciOi"));
        assert!(!redacted.contains("abc123"));
        assert!(!redacted.contains("[1, 2, 3]"));
        assert!(redacted.contains("Bearer [redacted]"));
        assert!(redacted.contains("\"access_token\":[redacted]"));
        assert!(redacted.contains("\"auth_data\":[redacted]"));
        assert!(redacted.contains("while calling /v1"));
    }

    #[test]
    fn redaction_truncates_multibyte_utf8_without_panicking() {
        // Construct string where byte 512 falls inside a 4-byte emoji.
        let mut s = "a".repeat(510);
        s.push_str("🎵🎵🎵");
        let redacted = redact_secrets(&s);
        assert!(redacted.len() <= 512);
        assert!(std::str::from_utf8(redacted.as_bytes()).is_ok());
    }

    #[test]
    fn uncertain_mutations_are_not_retryable() {
        let err = ApiError::new(ErrorCode::Timeout, "timed out").with_uncertain(true);
        assert!(err.uncertain);
        assert!(!err.retryable);
    }
}
