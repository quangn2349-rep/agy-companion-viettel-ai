use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::config::CoreError;

pub const DEFAULT_VIETTEL_AI_BASE_URL: &str = "https://viettelai.vn/model-as-a-service/v1";
pub const VIETTEL_AI_BACKEND_LABEL: &str = "Viettel AI";
pub const VIETTEL_AI_PROXY_SLUG_PREFIX: &str = "vt--";
pub const MAX_VIETTEL_AI_MODEL_LEN: usize = 160;
pub const MAX_VIETTEL_AI_ENABLED_MODELS: usize = 64;
pub const FALLBACK_VIETTEL_AI_CONTEXT_WINDOW: u64 = 128_000;
pub const FALLBACK_VIETTEL_AI_MAX_OUTPUT_TOKENS: u64 = 16_384;

/// Sanitized model metadata discovered live from `GET <base_url>/models` on Viettel AI Model Hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViettelAiModelInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
}

/// Validates a Viettel AI model ID (accepting both bare IDs like `VAI-1.3` and namespaced IDs
/// like `google/gemma-4-31b` or `org/model:tag`):
/// - Length `1..=MAX_VIETTEL_AI_MODEL_LEN` (`160`).
/// - Printable `[a-zA-Z0-9._:/-]`, free of `..`, `//`, `::`, and whitespace.
/// - Starts with `[a-zA-Z0-9]`, does not end with `/` or `:`.
pub fn validate_viettel_ai_model_id(id: &str) -> Result<(), CoreError> {
    if id.is_empty() || id.len() > MAX_VIETTEL_AI_MODEL_LEN {
        return Err(CoreError::InvalidModel {
            reason: format!(
                "viettel_ai model ID must be between 1 and {MAX_VIETTEL_AI_MODEL_LEN} characters"
            ),
        });
    }
    if id.contains("..")
        || id.contains("//")
        || id.contains("::")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-'))
    {
        return Err(CoreError::InvalidModel {
            reason: "viettel_ai model ID must match [a-zA-Z0-9._:/-] without whitespace, '..', '//', or '::'"
                .to_string(),
        });
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() || id.ends_with('/') || id.ends_with(':') {
        return Err(CoreError::InvalidModel {
            reason: "viettel_ai model ID must start with an ASCII alphanumeric character and must not end with '/' or ':'"
                .to_string(),
        });
    }
    Ok(())
}

/// Validates, trims, deduplicates (preserving first-seen order), and caps `enabled_models`
/// at [`MAX_VIETTEL_AI_ENABLED_MODELS`]. An empty list is valid (paused / unconfigured).
pub fn normalize_enabled_viettel_ai_models(models: Vec<String>) -> Result<Vec<String>, CoreError> {
    let mut seen = HashSet::with_capacity(models.len().min(MAX_VIETTEL_AI_ENABLED_MODELS));
    let mut normalized = Vec::with_capacity(models.len().min(MAX_VIETTEL_AI_ENABLED_MODELS));
    for model in models {
        let trimmed = model.trim();
        validate_viettel_ai_model_id(trimmed)?;
        if seen.insert(trimmed.to_string()) {
            if normalized.len() >= MAX_VIETTEL_AI_ENABLED_MODELS {
                return Err(CoreError::InvalidModel {
                    reason: format!(
                        "viettel_ai enabled_models exceeds maximum of {MAX_VIETTEL_AI_ENABLED_MODELS} models"
                    ),
                });
            }
            normalized.push(trimmed.to_string());
        }
    }
    Ok(normalized)
}

/// Human-readable picker display name for a Viettel AI model ID.
pub fn viettel_ai_display_name(model_id: &str) -> String {
    format!("{model_id} ({VIETTEL_AI_BACKEND_LABEL})")
}

/// Maps a Viettel AI model ID to a UI icon family hint.
pub fn viettel_ai_family_hint(model_id: &str) -> &'static str {
    let lower = model_id.to_ascii_lowercase();
    if lower.contains("deepseek") {
        "deepseek"
    } else if lower.contains("gemma") {
        "gemma"
    } else if lower.contains("gemini") {
        "gemini"
    } else if lower.contains("claude") {
        "claude"
    } else if lower.contains("gpt") || lower.contains("openai") {
        "openai"
    } else if lower.contains("qwen") {
        "qwen"
    } else if lower.contains("llama") || lower.contains("meta") {
        "meta"
    } else if lower.contains("mistral") {
        "mistral"
    } else if lower.contains("glm") || lower.contains("z-ai") {
        "zai"
    } else if lower.contains("kimi") || lower.contains("moonshot") {
        "kimi"
    } else if lower.contains("minimax") {
        "minimax"
    } else if lower.contains("nvidia") || lower.contains("nemotron") {
        "nvidia"
    } else {
        "openrouter"
    }
}

/// Encodes a Viettel AI model ID into a bijective routing slug prefixed with `"vt--"`.
pub fn viettel_ai_to_proxy_slug(model_id: &str) -> String {
    let target = super::routing::CanonicalModelRef {
        provider: super::routing::ProviderId::ViettelAi,
        upstream_model: model_id.to_string(),
    };
    super::routing::encode_routing_slug(&target, None)
}

/// Decodes a `"vt--..."` proxy slug back into its upstream Viettel AI model ID.
pub fn parse_viettel_ai_proxy_slug(slug: &str) -> Option<String> {
    if !slug.starts_with(VIETTEL_AI_PROXY_SLUG_PREFIX) {
        return None;
    }
    let routed = super::routing::parse_routing_slug(slug).ok()?;
    if routed.target.provider != super::routing::ProviderId::ViettelAi {
        return None;
    }
    Some(routed.target.upstream_model)
}

pub fn is_viettel_ai_proxy_slug(slug: &str) -> bool {
    parse_viettel_ai_proxy_slug(slug).is_some()
}
