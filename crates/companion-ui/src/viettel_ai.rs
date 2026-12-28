//! Sidecar UI operations for the Viettel AI Model Hub provider.
//!
//! Mirrors `opencode_go.rs` so the multi-provider `save_settings` pipeline stays untouched:
//! one write-only API key in `auth/viettel-ai.json`, editable `base_url`, `enabled_models`,
//! and live catalog discovery via `GET <base_url>/models`.

use std::sync::Arc;
use std::time::Duration;

use companion_core::{
    ApiKeyPatch, Config, ConfigPatch, ProvidersConfigPatch, ViettelAiConfigPatch,
    ViettelAiCredentials, ViettelAiModelInfo, WakeDetector, api_key_hint,
};
use companion_providers::ViettelAiProvider;
use serde::{Deserialize, Serialize};

use crate::server::CompanionUiServer;

const TEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViettelAiStatus {
    pub base_url: String,
    pub api_key_configured: bool,
    pub api_key_hint: Option<String>,
    pub enabled_models: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ls_catalog_refreshed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SaveViettelAiArgs {
    pub api_key: Option<ApiKeyPatch>,
    pub base_url: Option<String>,
    pub enabled_models: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GetViettelAiModelsArgs {
    pub query: Option<String>,
    pub refresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetViettelAiModelsResult {
    pub models: Vec<ViettelAiModelInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViettelAiTestPayload {
    pub ok: bool,
    pub message: String,
    #[serde(default)]
    pub model_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ViettelAiModelInfo>,
}

fn status_from(cfg: &Config, creds: Option<&ViettelAiCredentials>) -> ViettelAiStatus {
    let hint = creds.and_then(|c| api_key_hint(Some(c.api_key.expose())));
    ViettelAiStatus {
        base_url: cfg.providers.viettel_ai.base_url.clone(),
        api_key_configured: hint.is_some(),
        api_key_hint: hint,
        enabled_models: cfg.providers.viettel_ai.enabled_models.clone(),
        ls_catalog_refreshed: false,
    }
}

impl CompanionUiServer {
    pub async fn get_viettel_ai_status(&self) -> Result<ViettelAiStatus, String> {
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let (cfg, creds) = tokio::task::spawn_blocking(move || {
            let cfg = Config::load_or_default(&config_path).map_err(|e| e.to_string())?;
            let creds = auth_store
                .load_viettel_ai()
                .map_err(|err| err.to_string())?;
            Ok::<_, String>((cfg, creds))
        })
        .await
        .map_err(|err| format!("viettel ai status task failed: {err}"))??;
        Ok(status_from(&cfg, creds.as_ref()))
    }

    pub async fn save_viettel_ai(
        &self,
        args: SaveViettelAiArgs,
    ) -> Result<ViettelAiStatus, String> {
        let key_op = match args.api_key {
            Some(ApiKeyPatch::Set(raw)) => Some(Some(
                ViettelAiCredentials::parse(&raw).map_err(|err| err.to_string())?,
            )),
            Some(ApiKeyPatch::Clear) => Some(None),
            None => None,
        };
        let base_url_patch = args.base_url;
        let models_patch = args.enabled_models;

        let _write_guard = self.config_write_lock.lock().await;
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        tokio::task::spawn_blocking(move || {
            let mut cfg = Config::load_or_default(&config_path).map_err(|e| e.to_string())?;
            let cfg_changed = base_url_patch.is_some() || models_patch.is_some();
            if cfg_changed {
                cfg.apply_patch(ConfigPatch {
                    providers: Some(ProvidersConfigPatch {
                        viettel_ai: Some(ViettelAiConfigPatch {
                            base_url: base_url_patch,
                            enabled_models: models_patch,
                            ..ViettelAiConfigPatch::default()
                        }),
                        ..ProvidersConfigPatch::default()
                    }),
                    ..ConfigPatch::default()
                })
                .map_err(|e| e.to_string())?;
            }
            let previous_creds = if key_op.is_some() {
                auth_store.load_viettel_ai().ok().flatten()
            } else {
                auth_store
                    .load_viettel_ai()
                    .map_err(|err| err.to_string())?
            };
            match &key_op {
                Some(Some(creds)) => auth_store
                    .save_viettel_ai(creds)
                    .map_err(|err| err.to_string())?,
                Some(None) => auth_store.clear_viettel_ai().map_err(|e| e.to_string())?,
                None => {}
            }
            if cfg_changed && let Err(err) = cfg.save_secure(&config_path) {
                if key_op.is_some() {
                    let restored = match &previous_creds {
                        Some(prev) => auth_store.save_viettel_ai(prev),
                        None => auth_store.clear_viettel_ai(),
                    };
                    if let Err(rollback) = restored {
                        tracing::warn!(error = %rollback, "Viettel AI key rollback failed");
                    }
                }
                return Err(err.to_string());
            }
            let creds = auth_store
                .load_viettel_ai()
                .map_err(|err| err.to_string())?;
            Ok(status_from(&cfg, creds.as_ref()))
        })
        .await
        .map_err(|err| format!("save viettel ai task failed: {err}"))?
    }

    pub async fn get_viettel_ai_models(
        &self,
        args: GetViettelAiModelsArgs,
    ) -> Result<GetViettelAiModelsResult, String> {
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let (cfg, creds) = tokio::task::spawn_blocking(move || {
            let cfg = Config::load_or_default(&config_path).map_err(|e| e.to_string())?;
            let creds = auth_store
                .load_viettel_ai()
                .map_err(|err| err.to_string())?;
            Ok::<_, String>((cfg, creds))
        })
        .await
        .map_err(|err| format!("load viettel ai config task failed: {err}"))??;

        let Some(creds) = creds else {
            return Ok(GetViettelAiModelsResult {
                models: Vec::new(),
                error: Some("Add a Viettel AI API key first".to_string()),
            });
        };

        let mut provider_cfg = cfg.providers.viettel_ai;
        provider_cfg.timeout_secs = provider_cfg
            .timeout_secs
            .min(TEST_TIMEOUT.as_secs().max(1));
        let provider = ViettelAiProvider::from_config_with_wake_detector(
            &provider_cfg,
            Some(&creds),
            Arc::new(WakeDetector::new()),
        )
        .map_err(|e| e.to_string())?;

        match provider
            .list_catalog_models(args.query.as_deref(), args.refresh)
            .await
        {
            Ok(models) => Ok(GetViettelAiModelsResult {
                models,
                error: None,
            }),
            Err(err) => Ok(GetViettelAiModelsResult {
                models: Vec::new(),
                error: Some(err.to_string()),
            }),
        }
    }

    pub async fn test_viettel_ai(&self) -> Result<ViettelAiTestPayload, String> {
        let config_path = self.config_path.clone();
        let auth_store = Arc::clone(&self.auth_store);
        let (cfg, creds) = tokio::task::spawn_blocking(move || {
            let cfg = Config::load_or_default(&config_path).map_err(|e| e.to_string())?;
            let creds = auth_store
                .load_viettel_ai()
                .map_err(|err| err.to_string())?;
            Ok::<_, String>((cfg, creds))
        })
        .await
        .map_err(|err| format!("test viettel ai task failed: {err}"))??;

        let Some(creds) = creds else {
            return Ok(ViettelAiTestPayload {
                ok: false,
                message: "Add a Viettel AI API key first".to_string(),
                model_count: 0,
                models: Vec::new(),
            });
        };

        let mut provider_cfg = cfg.providers.viettel_ai;
        provider_cfg.timeout_secs = provider_cfg
            .timeout_secs
            .min(TEST_TIMEOUT.as_secs().max(1));
        let provider = ViettelAiProvider::from_config_with_wake_detector(
            &provider_cfg,
            Some(&creds),
            Arc::new(WakeDetector::new()),
        )
        .map_err(|e| e.to_string())?;

        match provider.fetch_models(true).await {
            Ok(models) => {
                let count = models.len();
                Ok(ViettelAiTestPayload {
                    ok: true,
                    message: format!("Connected \u{00b7} {count} models available"),
                    model_count: count,
                    models,
                })
            }
            Err(err) => Ok(ViettelAiTestPayload {
                ok: false,
                message: err.to_string(),
                model_count: 0,
                models: Vec::new(),
            }),
        }
    }
}
