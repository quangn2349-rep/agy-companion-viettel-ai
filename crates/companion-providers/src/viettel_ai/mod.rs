use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use companion_core::{
    AuthStore, FALLBACK_VIETTEL_AI_CONTEXT_WINDOW, FALLBACK_VIETTEL_AI_MAX_OUTPUT_TOKENS,
    ProviderId, SecretString, ViettelAiConfig, ViettelAiCredentials, ViettelAiModelInfo,
    WakeDetector, is_placeholder_api_key, is_printable_ascii_with_space, parse_routing_slug,
    validate_viettel_ai_model_id, viettel_ai_display_name, viettel_ai_to_proxy_slug,
};
use http::header::{self, HeaderValue};
use serde_json::Value;
use url::Url;

use crate::chat_completions::{
    CHAT_THOUGHT_SIGNATURE_PREFIX, ChatCompletionAdapter, ChatCompletionDialect, MaxTokensField,
    ReasoningRequestFormat, ResolvedChatModel, read_bounded_body_strict,
    sanitize_chat_reqwest_error,
};
use crate::http_client::{PRECOMMIT_CONNECT_RETRY_DELAY, send_with_connect_retry};
use crate::{
    BoxFuture, ForwardRequest, ForwardResponse, GeminiModelInfo, GeminiModelList, ProviderAdapter,
    ProviderError,
};

pub const VIETTEL_AI_NOT_AUTHENTICATED_MSG: &str =
    "Viettel AI API key is not configured — add it in Antigravity Companion settings";
pub const DEFAULT_VIETTEL_AI_CATALOG_TTL: Duration = Duration::from_secs(10 * 60);
pub const MAX_VIETTEL_AI_MODELS_BODY_BYTES: usize = 8 * 1024 * 1024;
const DEFAULT_VIETTEL_AI_METADATA_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub(crate) enum ViettelAiAuthSource {
    Static(Option<ViettelAiCredentials>),
    Store(Arc<dyn AuthStore>),
}

impl ViettelAiAuthSource {
    fn from_static_creds(creds: Option<&ViettelAiCredentials>) -> Result<Self, ProviderError> {
        match creds {
            Some(c) => {
                if is_placeholder_api_key(c.api_key.expose()) {
                    Ok(Self::Static(None))
                } else {
                    c.validate()
                        .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
                    Ok(Self::Static(Some(c.clone())))
                }
            }
            None => Ok(Self::Static(None)),
        }
    }

    fn from_raw_api_key(api_key: Option<String>) -> Result<Self, ProviderError> {
        let Some(raw) = api_key else {
            return Ok(Self::Static(None));
        };
        if !is_printable_ascii_with_space(raw.as_bytes()) {
            return Err(ProviderError::InvalidConfig(
                "Viettel AI API key must contain only printable ASCII characters".to_string(),
            ));
        }
        let trimmed = raw.trim_matches(' ');
        if trimmed.is_empty() || is_placeholder_api_key(trimmed) {
            return Ok(Self::Static(None));
        }
        let creds = ViettelAiCredentials::parse(trimmed)
            .map_err(|err| ProviderError::InvalidConfig(err.to_string()))?;
        Ok(Self::Static(Some(creds)))
    }

    pub(crate) fn resolve_bearer_secret(&self) -> Result<SecretString, ProviderError> {
        let creds_opt = match self {
            Self::Static(c) => c.clone(),
            Self::Store(store) => store
                .load_viettel_ai()
                .map_err(|err| ProviderError::AuthStore(err.to_string()))?,
        };
        let Some(creds) = creds_opt else {
            return Err(ProviderError::NotAuthenticated(
                VIETTEL_AI_NOT_AUTHENTICATED_MSG.to_string(),
            ));
        };
        if creds.validate().is_err() {
            return Err(ProviderError::NotAuthenticated(
                VIETTEL_AI_NOT_AUTHENTICATED_MSG.to_string(),
            ));
        }
        Ok(creds.api_key)
    }

    pub(crate) fn stamp(&self) -> Option<companion_core::FileStamp> {
        match self {
            Self::Static(_) => None,
            Self::Store(store) => store.viettel_ai_stamp(),
        }
    }

    pub(crate) fn is_authenticated(&self) -> bool {
        self.resolve_bearer_secret().is_ok()
    }

    fn api_key_hint(&self) -> Option<String> {
        match self {
            Self::Static(Some(creds)) => creds.api_key_hint(),
            Self::Static(None) => None,
            Self::Store(_) => Some("<AuthStore>".to_string()),
        }
    }
}

/// Viettel AI Model Hub dialect reusing [`ChatCompletionAdapter`] (`POST /chat/completions`).
#[derive(Clone)]
pub struct ViettelAiDialect {
    auth: ViettelAiAuthSource,
}

impl ChatCompletionDialect for ViettelAiDialect {
    fn provider_name(&self) -> &'static str {
        "viettel-ai"
    }

    fn provider_display_name(&self) -> &'static str {
        "Viettel AI"
    }

    fn completions_path(&self) -> &'static str {
        "/chat/completions"
    }

    fn synthetic_response_id_prefix(&self) -> &'static str {
        "agyc-vt-"
    }

    fn thought_signature_prefix(&self) -> &'static str {
        CHAT_THOUGHT_SIGNATURE_PREFIX
    }

    fn resolve_model(&self, url_model: &str) -> Result<ResolvedChatModel, ProviderError> {
        let routed = parse_routing_slug(url_model).map_err(|_| {
            ProviderError::InvalidPath("unsupported or invalid Viettel AI model slug".to_string())
        })?;
        if routed.target.provider != ProviderId::ViettelAi {
            return Err(ProviderError::InvalidPath(
                "unsupported or invalid Viettel AI model slug".to_string(),
            ));
        }
        let upstream = routed.target.upstream_model;
        Ok(ResolvedChatModel {
            upstream_model: upstream.clone(),
            canonical_model: upstream,
            effort_override: routed.effort,
        })
    }

    fn bearer_token(&self) -> Result<Option<SecretString>, ProviderError> {
        self.auth.resolve_bearer_secret().map(Some)
    }

    fn max_tokens_field(&self) -> MaxTokensField {
        MaxTokensField::MaxTokens
    }

    fn send_stream_options_include_usage(&self) -> bool {
        true
    }

    fn reasoning_request_format(&self, _upstream_model: &str) -> ReasoningRequestFormat {
        ReasoningRequestFormat::None
    }

    fn supports_reasoning_details_roundtrip(&self, _upstream_model: &str) -> bool {
        false
    }
}

#[derive(Debug, Clone)]
struct CachedCatalog {
    models: Vec<ViettelAiModelInfo>,
    fetched_at: Instant,
    key_stamp: Option<companion_core::FileStamp>,
}

/// Parses an OpenAI-compatible `GET /models` response into sanitized [`ViettelAiModelInfo`] rows.
pub fn parse_viettel_ai_models_response(bytes: &[u8]) -> Result<Vec<ViettelAiModelInfo>, ProviderError> {
    let val: Value = serde_json::from_slice(bytes)
        .map_err(|_| ProviderError::Upstream("invalid Viettel AI /models JSON response".to_string()))?;
    let Some(items) = val.get("data").and_then(Value::as_array) else {
        return Err(ProviderError::Upstream(
            "Viettel AI /models response missing 'data' array".to_string(),
        ));
    };

    let mut seen = std::collections::HashSet::with_capacity(items.len());
    let mut models = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item.get("id").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if validate_viettel_ai_model_id(id).is_err() || !seen.insert(id.to_string()) {
            continue;
        }
        let owned_by = item
            .get("owned_by")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 80)
            .map(ToOwned::to_owned);
        let context_length = item
            .get("context_length")
            .or_else(|| item.get("max_model_len"))
            .or_else(|| item.get("max_input_tokens"))
            .and_then(Value::as_u64)
            .filter(|&n| n > 0 && n <= 100_000_000);
        let max_output_tokens = item
            .get("max_output_tokens")
            .or_else(|| item.get("max_tokens"))
            .and_then(Value::as_u64)
            .filter(|&n| n > 0 && n <= 100_000_000);
        models.push(ViettelAiModelInfo {
            id: id.to_string(),
            owned_by,
            context_length,
            max_output_tokens,
        });
    }
    models.sort_by(|a, b| a.id.to_ascii_lowercase().cmp(&b.id.to_ascii_lowercase()));
    Ok(models)
}

pub fn filter_viettel_ai_models(
    models: &[ViettelAiModelInfo],
    filter: Option<&str>,
) -> Vec<ViettelAiModelInfo> {
    let query = filter.map(str::trim).filter(|q| !q.is_empty());
    let Some(q) = query else {
        return models.to_vec();
    };
    let needle = q.to_ascii_lowercase();
    models
        .iter()
        .filter(|m| {
            m.id.to_ascii_lowercase().contains(&needle)
                || m.owned_by
                    .as_deref()
                    .is_some_and(|o| o.to_ascii_lowercase().contains(&needle))
        })
        .cloned()
        .collect()
}

/// Viettel AI Model Hub backend provider composing [`ChatCompletionAdapter<ViettelAiDialect>`]
/// and a live TTL-cached `GET <base_url>/models` catalog.
pub struct ViettelAiProvider {
    adapter: ChatCompletionAdapter<ViettelAiDialect>,
    models_url: Url,
    cache: RwLock<Option<CachedCatalog>>,
    ttl: Duration,
}

impl fmt::Debug for ViettelAiProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ViettelAiProvider")
            .field("base_url", &self.adapter.normalized_base_url())
            .field("timeout_secs", &self.adapter.timeout().as_secs())
            .field("api_key", &self.adapter.dialect().auth.api_key_hint())
            .finish_non_exhaustive()
    }
}

impl ViettelAiProvider {
    pub fn from_config(
        config: &ViettelAiConfig,
        creds: Option<&ViettelAiCredentials>,
    ) -> Result<Self, ProviderError> {
        Self::from_config_with_wake_detector(config, creds, Arc::new(WakeDetector::new()))
    }

    pub fn from_config_with_wake_detector(
        config: &ViettelAiConfig,
        creds: Option<&ViettelAiCredentials>,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        let auth = ViettelAiAuthSource::from_static_creds(creds)?;
        Self::build(
            &config.base_url,
            auth,
            Duration::from_secs(config.timeout_secs),
            wake_detector,
        )
    }

    pub fn from_config_and_auth_store(
        config: &ViettelAiConfig,
        auth_store: Arc<dyn AuthStore>,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        Self::build(
            &config.base_url,
            ViettelAiAuthSource::Store(auth_store),
            Duration::from_secs(config.timeout_secs),
            wake_detector,
        )
    }

    pub fn is_authenticated(&self) -> bool {
        self.adapter.dialect().auth.is_authenticated()
    }

    pub fn new(
        base_url: impl Into<String>,
        api_key: Option<String>,
        timeout_secs: u64,
    ) -> Result<Self, ProviderError> {
        let auth = ViettelAiAuthSource::from_raw_api_key(api_key)?;
        Self::build(
            &base_url.into(),
            auth,
            Duration::from_secs(timeout_secs),
            Arc::new(WakeDetector::new()),
        )
    }

    fn build(
        raw_base_url: &str,
        auth: ViettelAiAuthSource,
        timeout: Duration,
        wake_detector: Arc<WakeDetector>,
    ) -> Result<Self, ProviderError> {
        let adapter = ChatCompletionAdapter::new(
            raw_base_url,
            ViettelAiDialect { auth },
            timeout,
            wake_detector,
        )?;
        let models_url = adapter.endpoint_url("/models")?;
        Ok(Self {
            adapter,
            models_url,
            cache: RwLock::new(None),
            ttl: DEFAULT_VIETTEL_AI_CATALOG_TTL,
        })
    }

    pub fn normalized_base_url(&self) -> &str {
        self.adapter.normalized_base_url()
    }

    pub fn timeout(&self) -> Duration {
        self.adapter.timeout()
    }

    pub fn invalidate_catalog(&self) {
        if let Ok(mut guard) = self.cache.write() {
            *guard = None;
        }
    }

    pub async fn fetch_models(&self, force_refresh: bool) -> Result<Vec<ViettelAiModelInfo>, ProviderError> {
        let current_stamp = self.adapter.dialect().auth.stamp();
        if !force_refresh
            && let Ok(guard) = self.cache.read()
            && let Some(ref cached) = *guard
            && cached.fetched_at.elapsed() < self.ttl
            && cached.key_stamp == current_stamp
        {
            return Ok(cached.models.clone());
        }

        let api_key = self.adapter.dialect().auth.resolve_bearer_secret()?;
        let mut auth_header =
            HeaderValue::from_str(&format!("Bearer {}", api_key.expose())).map_err(|_| {
                ProviderError::InvalidConfig("Viettel AI API key contains invalid header chars".into())
            })?;
        auth_header.set_sensitive(true);

        let timeout = self.adapter.timeout().min(DEFAULT_VIETTEL_AI_METADATA_TIMEOUT);
        let url = self.models_url.clone();
        let http_client = self.adapter.client().client();
        let wake_epoch = self.adapter.client().wake_epoch();
        let resp = send_with_connect_retry(
            || {
                http_client
                    .get(url.clone())
                    .timeout(timeout)
                    .header(header::AUTHORIZATION, auth_header.clone())
                    .header(header::ACCEPT, HeaderValue::from_static("application/json"))
            },
            "viettel-ai",
            "models",
            wake_epoch,
            PRECOMMIT_CONNECT_RETRY_DELAY,
            timeout,
        )
        .await
        .map_err(|err| sanitize_chat_reqwest_error(err.error, "Viettel AI"))?;

        let status = resp.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(ProviderError::Upstream(format!(
                "Viettel AI rejected the API key (HTTP {})",
                status.as_u16()
            )));
        }
        if !status.is_success() {
            return Err(ProviderError::Upstream(format!(
                "Viettel AI /models returned HTTP {}",
                status.as_u16()
            )));
        }

        let bytes = read_bounded_body_strict(
            resp,
            MAX_VIETTEL_AI_MODELS_BODY_BYTES,
            "Viettel AI",
            "/models response",
        )
        .await?;
        let models = parse_viettel_ai_models_response(&bytes)?;
        if let Ok(mut guard) = self.cache.write() {
            *guard = Some(CachedCatalog {
                models: models.clone(),
                fetched_at: Instant::now(),
                key_stamp: current_stamp,
            });
        }
        Ok(models)
    }

    pub async fn list_catalog_models(
        &self,
        filter: Option<&str>,
        force_refresh: bool,
    ) -> Result<Vec<ViettelAiModelInfo>, ProviderError> {
        let models = self.fetch_models(force_refresh).await?;
        Ok(filter_viettel_ai_models(&models, filter))
    }
}

impl ProviderAdapter for ViettelAiProvider {
    fn name(&self) -> &'static str {
        "viettel-ai"
    }

    fn forward_gemini(
        &self,
        req: ForwardRequest,
    ) -> BoxFuture<'_, Result<ForwardResponse, ProviderError>> {
        self.adapter.forward_gemini(req)
    }

    fn health_check(&self) -> BoxFuture<'_, Result<(), ProviderError>> {
        Box::pin(async move {
            let _ = self.fetch_models(true).await?;
            Ok(())
        })
    }

    fn list_models(
        &self,
        _api_key_override: Option<String>,
    ) -> BoxFuture<'_, Result<GeminiModelList, ProviderError>> {
        Box::pin(async move {
            let catalog = self.fetch_models(false).await?;
            let models = catalog
                .into_iter()
                .map(|m| GeminiModelInfo {
                    name: format!("models/{}", viettel_ai_to_proxy_slug(&m.id)),
                    display_name: Some(viettel_ai_display_name(&m.id)),
                    description: m.owned_by,
                    input_token_limit: Some(
                        m.context_length
                            .unwrap_or(FALLBACK_VIETTEL_AI_CONTEXT_WINDOW),
                    ),
                    output_token_limit: Some(
                        m.max_output_tokens
                            .unwrap_or(FALLBACK_VIETTEL_AI_MAX_OUTPUT_TOKENS),
                    ),
                    supported_generation_methods: vec!["generateContent".to_string()],
                    thinking: Some(false),
                })
                .collect();
            Ok(GeminiModelList { models })
        })
    }
}
