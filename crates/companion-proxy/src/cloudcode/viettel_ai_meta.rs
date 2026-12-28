use std::collections::{HashMap, HashSet};

use companion_core::{
    FALLBACK_VIETTEL_AI_CONTEXT_WINDOW, FALLBACK_VIETTEL_AI_MAX_OUTPUT_TOKENS, ViettelAiModelInfo,
    compute_compaction_window, validate_viettel_ai_model_id, viettel_ai_display_name,
    viettel_ai_family_hint, viettel_ai_to_proxy_slug,
};
use serde_json::{Map, Value, json};

use super::catalog::apply_compaction_window_override;
use super::icons::{ModelIconFamily, model_icon_details_json};
use super::slots::collect_used_model_enums;

/// Disjoint Viettel AI placeholder enum band (`MODEL_PLACEHOLDER_M1200..=M1299`, 100 slots).
/// Keeps every existing Gemini, Codex, Ollama, OpenRouter, OpenCode Go, and Helium band untouched.
const VIETTEL_AI_ENUM_START: u32 = 1200;
const VIETTEL_AI_ENUM_END: u32 = 1299;
const VIETTEL_AI_ENUM_SPAN: u32 = VIETTEL_AI_ENUM_END - VIETTEL_AI_ENUM_START + 1;

fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn claim_viettel_ai_slot(preferred_offset: u32, used: &mut HashSet<String>) -> Option<String> {
    for step in 0..VIETTEL_AI_ENUM_SPAN {
        let num = VIETTEL_AI_ENUM_START + ((preferred_offset + step) % VIETTEL_AI_ENUM_SPAN);
        let candidate = format!("MODEL_PLACEHOLDER_M{num}");
        if used.insert(candidate.clone()) {
            return Some(candidate);
        }
    }
    None
}

fn viettel_ai_icon_family(model_id: &str) -> ModelIconFamily {
    match viettel_ai_family_hint(model_id) {
        "claude" => ModelIconFamily::Claude,
        "openai" => ModelIconFamily::OpenAi,
        "gemini" => ModelIconFamily::Gemini,
        "gemma" => ModelIconFamily::Gemma,
        "deepseek" => ModelIconFamily::DeepSeek,
        "qwen" => ModelIconFamily::Qwen,
        "meta" => ModelIconFamily::Meta,
        "mistral" => ModelIconFamily::Mistral,
        "nvidia" => ModelIconFamily::Nvidia,
        "zai" => ModelIconFamily::Zai,
        "minimax" => ModelIconFamily::MiniMax,
        "kimi" => ModelIconFamily::Kimi,
        _ => ModelIconFamily::OpenRouter,
    }
}

fn build_viettel_ai_model_details(
    model_id: &str,
    enum_name: &str,
    meta: Option<&ViettelAiModelInfo>,
) -> Value {
    let max_tokens = meta
        .and_then(|m| m.context_length)
        .filter(|&v| v > 0)
        .unwrap_or(FALLBACK_VIETTEL_AI_CONTEXT_WINDOW);
    let raw_max_out = meta
        .and_then(|m| m.max_output_tokens)
        .filter(|&v| v > 0)
        .unwrap_or(FALLBACK_VIETTEL_AI_MAX_OUTPUT_TOKENS);
    let max_output_tokens = raw_max_out.min((max_tokens / 2).max(1));
    let compaction_window = compute_compaction_window(max_tokens, max_output_tokens);
    let slug = viettel_ai_to_proxy_slug(model_id);

    let mut details_map = Map::new();
    details_map.insert("model".to_string(), json!(enum_name));
    details_map.insert("displayName".to_string(), json!(viettel_ai_display_name(model_id)));
    details_map.insert(
        "modelUrl".to_string(),
        json!(format!("gemini-api://{slug}")),
    );
    details_map.insert("maxTokens".to_string(), json!(max_tokens));
    details_map.insert("maxOutputTokens".to_string(), json!(max_output_tokens));
    details_map.insert("supportsThinking".to_string(), json!(false));
    details_map.insert("supportsImages".to_string(), json!(false));
    details_map.insert("supportsVideo".to_string(), json!(false));
    details_map.insert("supportsPdf".to_string(), json!(false));
    details_map.insert(
        "supportedMimeTypes".to_string(),
        json!({ "text/plain": true }),
    );
    details_map.insert(
        "apiProvider".to_string(),
        json!("API_PROVIDER_GOOGLE_GEMINI"),
    );
    details_map.insert("modelProvider".to_string(), json!("MODEL_PROVIDER_GOOGLE"));
    details_map.insert(
        "toolFormatterType".to_string(),
        json!("TOOL_FORMATTER_TYPE_NONE"),
    );
    details_map.insert(
        "iconDetails".to_string(),
        model_icon_details_json(viettel_ai_icon_family(model_id)),
    );
    details_map.insert("quotaInfo".to_string(), json!({ "remainingFraction": 1.0 }));
    apply_compaction_window_override(&mut details_map, None, compaction_window);
    Value::Object(details_map)
}

/// Injects enabled Viettel AI models into an already-merged `FetchAvailableModelsResponse`
/// JSON body using the disjoint `MODEL_PLACEHOLDER_M1200..=M1299` band.
pub fn inject_viettel_ai_models(
    body_bytes: &[u8],
    viettel_ai_models: &[String],
    viettel_ai_metadata: &HashMap<String, ViettelAiModelInfo>,
) -> Result<Vec<u8>, serde_json::Error> {
    if viettel_ai_models.is_empty() {
        return Ok(body_bytes.to_vec());
    }
    let mut root: Value = serde_json::from_slice(body_bytes)?;
    let Some(root_obj) = root.as_object_mut() else {
        return Ok(body_bytes.to_vec());
    };
    if !root_obj.get("models").is_some_and(Value::is_object) {
        root_obj.insert("models".to_string(), Value::Object(Map::new()));
    }

    let mut used = root_obj
        .get("models")
        .and_then(Value::as_object)
        .map(collect_used_model_enums)
        .unwrap_or_default();

    let mut injected_ids: Vec<String> = Vec::new();
    let mut injected_details: Vec<(String, Value)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for raw_id in viettel_ai_models {
        let model_id = raw_id.trim();
        if validate_viettel_ai_model_id(model_id).is_err() || !seen.insert(model_id.to_string()) {
            continue;
        }
        let preferred = (fnv1a_64(model_id.as_bytes()) % u64::from(VIETTEL_AI_ENUM_SPAN)) as u32;
        let Some(enum_name) = claim_viettel_ai_slot(preferred, &mut used) else {
            break;
        };
        let slug = viettel_ai_to_proxy_slug(model_id);
        let details = build_viettel_ai_model_details(
            model_id,
            &enum_name,
            viettel_ai_metadata.get(model_id),
        );
        injected_ids.push(slug.clone());
        injected_details.push((slug, details));
    }

    if injected_ids.is_empty() {
        return Ok(body_bytes.to_vec());
    }

    if let Some(models_obj) = root_obj.get_mut("models").and_then(Value::as_object_mut) {
        for (slug, details) in injected_details {
            models_obj.insert(slug, details);
        }
    }

    if let Some(sorts) = root_obj
        .get_mut("agentModelSorts")
        .and_then(Value::as_array_mut)
    {
        for sort in sorts {
            if let Some(groups) = sort.get_mut("groups").and_then(Value::as_array_mut)
                && let Some(first_group) = groups.first_mut()
                && let Some(model_ids) = first_group
                    .get_mut("modelIds")
                    .and_then(Value::as_array_mut)
            {
                for slug in &injected_ids {
                    if !model_ids.iter().any(|v| v.as_str() == Some(slug.as_str())) {
                        model_ids.push(json!(slug));
                    }
                }
            }
        }
    }

    serde_json::to_vec(&root)
}
