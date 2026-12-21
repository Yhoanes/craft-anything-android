//! Built-in zero-login Free Models gateway and 1-tap Browser OAuth (PKCE & Device Code)
//! for Craft Anything's native Rust agent loop (zero external CLI subprocesses or terminals).

use crate::{BackendConfig, BackendKind};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use craft_anything_engine::CancelToken;
use craft_anything_evidence::{ErrorCode, ToolError};
use craft_anything_platform::sync::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// OpenAI-compatible zero-login Free Models gateway (speaks standard `/chat/completions` & `/models`).
pub const FREE_GATEWAY_BASE: &str = "https://api.kilo.ai/api/openrouter";
/// Canonical backend name seeded on Android so Chat and Builder work out of the box.
pub const FREE_BACKEND_NAME: &str = "Free Models";
/// Official dynamic smart-routing free model that routes around per-provider daily caps.
pub const FREE_DEFAULT_MODEL: &str = "kilo-auto/free";

/// OpenCode Console & Zen inference base URL (OpenAI-compatible `/chat/completions`).
pub const OPENCODE_INFERENCE_BASE: &str = "https://opencode.ai/inference/openai/v1";
pub const OPENCODE_CONSOLE_BASE: &str = "https://opencode.ai/console";
pub const OPENCODE_ZEN_MODELS_URL: &str = "https://opencode.ai/zen/v1/models";
pub const OPENCODE_CLIENT_ID: &str = "opencode-cli";
pub const OPENCODE_BACKEND_NAME: &str = "OpenCode";
pub const OPENCODE_DEFAULT_MODEL: &str = "deepseek-v4.1-flash-free";

/// GitHub Copilot OpenAI-compatible inference base URL.
pub const COPILOT_INFERENCE_BASE: &str = "https://api.githubcopilot.com";
pub const COPILOT_CLIENT_ID: &str = "Ov23li8tweQw6odWQebz";
pub const COPILOT_BACKEND_NAME: &str = "GitHub Copilot";
pub const COPILOT_DEFAULT_MODEL: &str = "gpt-4.1";

/// Default free model selected when connecting OpenRouter via 1-tap PKCE OAuth.
pub const OPENROUTER_FREE_MODEL: &str = "openrouter/free";

/// Curated, live-verified 0-cost tool-calling models (verified with 335 tools + SSE streaming).
pub const CURATED_FREE_MODELS: &[(&str, &str)] = &[
    ("kilo-auto/free", "Auto Free · Smart Router (256k)"),
    ("reflection/beam-contributor", "Beam 1M Free (1M)"),
    ("nvidia/nemotron-3.5-super-vl:free", "Nemotron 3.5 Super VL Free (1M)"),
    ("nvidia/nemotron-3.5-lightning:free", "Nemotron 3.5 Lightning Free (1M)"),
    ("openrouter/free", "OpenRouter Auto Free (200k)"),
    ("~recursive/flint-latest:free", "Flint Latest Free (262k)"),
    ("nvidia/nemotron-3-nano-omni-30b-a3b-reasoning:free", "Nemotron 3 Nano 30B Free (256k)"),
    ("liquid/lfm-3-1.7b:free", "Liquid LFM 3 Free (262k)"),
];

/// Models excluded from automatic free selection due to daily sub-key caps, 64-tool hard limits, or 404s.
pub const RETIRED_OR_LIMITED_FREE_MODELS: &[&str] = &[
    "upstage/solar-mini-4-5-free",
    "scaledown/toolcall:free",
    "scaledown/toolcall-fast:free",
    "scaledown/toolcall",
    "stealth/glyph-cluster",
    "nvidia/nemotron-3-ultra-550b-a55b:free",
];

/// True when a saved Free Models config uses an old/exhausted default that should be upgraded to [`FREE_DEFAULT_MODEL`].
pub fn should_migrate_free_model(model: &str) -> bool {
    let trimmed = model.trim();
    trimmed.is_empty()
        || RETIRED_OR_LIMITED_FREE_MODELS
            .iter()
            .any(|retired| trimmed.eq_ignore_ascii_case(retired))
}

static OAUTH_FILE_LOCK: Mutex<()> = Mutex::new(());

/// Supported 1-tap Browser OAuth providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OAuthProvider {
    OpenCode,
    OpenRouter,
    GitHubCopilot,
}

impl OAuthProvider {
    pub fn id(self) -> &'static str {
        match self {
            OAuthProvider::OpenCode => "opencode",
            OAuthProvider::OpenRouter => "openrouter",
            OAuthProvider::GitHubCopilot => "github-copilot",
        }
    }

    pub fn backend_name(self) -> &'static str {
        match self {
            OAuthProvider::OpenCode => OPENCODE_BACKEND_NAME,
            OAuthProvider::OpenRouter => "OpenRouter",
            OAuthProvider::GitHubCopilot => COPILOT_BACKEND_NAME,
        }
    }
}

/// Persisted OAuth token entry in `<config_dir>/oauth-accounts.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthAccount {
    pub provider: String,
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub expires_at_ms: u64,
    #[serde(default)]
    pub api_token: Option<String>,
    #[serde(default)]
    pub api_token_expires_at_ms: u64,
    #[serde(default)]
    pub api_endpoint: Option<String>,
    #[serde(default)]
    pub account_label: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OAuthStoreFile {
    #[serde(default)]
    accounts: BTreeMap<String, OAuthAccount>,
}

/// Active Device-Code OAuth session waiting for browser authorization.
#[derive(Debug, Clone)]
pub struct DeviceAuthStart {
    pub provider: OAuthProvider,
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub interval_secs: u64,
    pub expires_in_secs: u64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn oauth_store_path() -> PathBuf {
    craft_anything_engine::settings::config_dir().join("oauth-accounts.json")
}

fn load_store_unlocked() -> OAuthStoreFile {
    let path = oauth_store_path();
    std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<OAuthStoreFile>(&b).ok())
        .unwrap_or_default()
}

fn save_store_unlocked(store: &OAuthStoreFile) -> Result<(), ToolError> {
    let path = oauth_store_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let bytes = serde_json::to_vec_pretty(store).map_err(|e| ToolError::internal(e.to_string()))?;
    craft_anything_platform::fs::write_atomic(&path, &bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn get_account(provider: OAuthProvider) -> Option<OAuthAccount> {
    let _g = OAUTH_FILE_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    load_store_unlocked().accounts.remove(provider.id())
}

pub fn has_account(provider: OAuthProvider) -> bool {
    get_account(provider).is_some_and(|a| !a.access_token.trim().is_empty())
}

pub fn save_account(account: OAuthAccount) -> Result<(), ToolError> {
    let _g = OAUTH_FILE_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut store = load_store_unlocked();
    store.accounts.insert(account.provider.clone(), account);
    save_store_unlocked(&store)
}

pub fn remove_account(provider: OAuthProvider) -> Result<(), ToolError> {
    let _g = OAUTH_FILE_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut store = load_store_unlocked();
    store.accounts.remove(provider.id());
    save_store_unlocked(&store)
}

/// True when `base` is the built-in zero-login Free Models gateway.
pub fn is_free_gateway(base: &str) -> bool {
    crate::openai::https_host_path(base).is_some_and(|(host, path)| {
        host.eq_ignore_ascii_case("api.kilo.ai")
            && (path.eq_ignore_ascii_case("api/openrouter") || path.eq_ignore_ascii_case("api/gateway"))
    })
}

/// True when `base` is OpenCode Console/Zen's OpenAI-compatible inference endpoint (OAuth).
pub fn is_opencode_oauth_base(base: &str) -> bool {
    crate::openai::https_host_path(base).is_some_and(|(host, path)| {
        host.eq_ignore_ascii_case("opencode.ai")
            && (path.eq_ignore_ascii_case("inference/openai/v1") || path.starts_with("inference/openai/"))
    })
}

/// True when `base` is GitHub Copilot's OpenAI-compatible inference endpoint (OAuth).
pub fn is_copilot_oauth_base(base: &str) -> bool {
    crate::openai::https_host_path(base).is_some_and(|(host, _)| {
        host.eq_ignore_ascii_case("api.githubcopilot.com") || host.starts_with("copilot-api.")
    })
}

/// True when `base` is billed to a free gateway or OAuth subscription rather than a per-token API key.
pub fn is_subscription_or_free_base(base: &str) -> bool {
    is_free_gateway(base) || is_opencode_oauth_base(base) || is_copilot_oauth_base(base)
}

/// True when a configured backend manages its own credential (Free Models or OAuth sign-in)
/// so Settings → AI need not show a raw password paste box for it.
pub fn is_managed_backend(config: &BackendConfig) -> bool {
    config.kind == BackendKind::OpenaiCompatible
        && config
            .base_url
            .as_deref()
            .is_some_and(is_subscription_or_free_base)
}

/// Build the pre-configured zero-login Free Models backend entry.
pub fn free_models_backend() -> BackendConfig {
    BackendConfig {
        name: FREE_BACKEND_NAME.to_string(),
        kind: BackendKind::OpenaiCompatible,
        model: FREE_DEFAULT_MODEL.to_string(),
        base_url: Some(FREE_GATEWAY_BASE.to_string()),
        ssh_host: None,
        enabled: true,
    }
}

/// Attach gateway-specific bearer tokens and headers onto an `OpenAi` compatible client.
pub(crate) fn configure_compatible_client(base: &str, client: &mut crate::openai::OpenAi, session_id: &str) {
    if is_free_gateway(base) {
        if client.api_key.as_deref().is_none_or(|k| k.trim().is_empty()) {
            client.api_key = Some("anonymous".to_string());
        }
        client.extra_headers.push(("User-Agent", "Kilo-Code/5.0.0".to_string()));
        client.extra_headers.push(("HTTP-Referer", "https://kilocode.ai".to_string()));
        client.extra_headers.push(("X-Title", "Kilo Code".to_string()));
    } else if is_opencode_oauth_base(base) {
        if client.api_key.as_deref().is_none_or(|k| k.trim().is_empty())
            && let Some(tok) = resolve_opencode_token()
        {
            client.api_key = Some(tok);
        }
        let ses = if session_id.is_empty() { "ses_craft_android" } else { session_id };
        client.extra_headers.push(("User-Agent", "opencode/stable/2.6.4/opencode".to_string()));
        client.extra_headers.push(("x-opencode-client", "opencode".to_string()));
        client.extra_headers.push(("x-opencode-project", "global".to_string()));
        client.extra_headers.push(("x-opencode-session", ses.to_string()));
        client.extra_headers.push(("x-opencode-session-id", ses.to_string()));
    } else if is_copilot_oauth_base(base) {
        if client.api_key.as_deref().is_none_or(|k| k.trim().is_empty())
            && let Some((tok, endpoint)) = resolve_copilot_token()
        {
            client.api_key = Some(tok);
            if let Some(ep) = endpoint.filter(|s| !s.trim().is_empty()) {
                client.base_url = ep.trim_end_matches('/').to_string();
            }
        }
        client.extra_headers.push(("Editor-Version", "vscode/1.99.0".to_string()));
        client.extra_headers.push(("Editor-Plugin-Version", "copilot-chat/0.26.0".to_string()));
        client.extra_headers.push(("Copilot-Integration-Id", "vscode-chat".to_string()));
        client.extra_headers.push(("Openai-Intent", "conversation-edits".to_string()));
        client.extra_headers.push(("X-GitHub-Api-Version", "2025-05-01".to_string()));
    }
}

/// Custom model listing for managed gateways (filters Free Gateway to 0-cost models, uses Zen `/models` for OpenCode).
pub fn list_special_models(base: &str, timeout: Duration) -> Option<Result<Vec<String>, ToolError>> {
    if is_free_gateway(base) {
        return Some(list_free_gateway_models(timeout));
    }
    if is_opencode_oauth_base(base) {
        return Some(list_opencode_models(timeout));
    }
    if is_copilot_oauth_base(base) {
        return Some(list_copilot_models(timeout));
    }
    None
}

fn list_free_gateway_models(timeout: Duration) -> Result<Vec<String>, ToolError> {
    let url = format!("{}/models", FREE_GATEWAY_BASE.trim_end_matches('/'));
    let agent = crate::http::quick_agent(timeout);
    let mut resp = agent
        .get(&url)
        .header("Authorization", "Bearer anonymous")
        .header("User-Agent", "Kilo-Code/5.0.0")
        .header("Accept", "application/json")
        .call()
        .map_err(|e| ToolError::new(ErrorCode::EngineMissing, format!("Couldn't reach Free Models gateway: {e}")))?;

    let status = resp.status().as_u16();
    let body = read_body_capped(resp.body_mut().as_reader(), 4 * 1024 * 1024)?;
    if status >= 400 {
        return Err(ToolError::new(
            ErrorCode::ProgramFailed,
            format!("Free Models gateway answered with HTTP {status}."),
        ));
    }
    let parsed: Value = serde_json::from_slice(&body)
        .map_err(|e| ToolError::new(ErrorCode::GarbledOutput, format!("Invalid model list JSON: {e}")))?;

    let mut out: Vec<String> = CURATED_FREE_MODELS.iter().map(|(id, _)| (*id).to_string()).collect();
    if let Some(arr) = parsed.get("data").and_then(Value::as_array) {
        for item in arr {
            let Some(id) = item.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            if should_migrate_free_model(id) || id.starts_with("scaledown/") || id.starts_with("google/lyria") {
                continue;
            }
            let marked_free = id.ends_with(":free") || id.ends_with("/free") || id.ends_with("-free");
            let supports_tools = item
                .get("supported_parameters")
                .and_then(Value::as_array)
                .is_some_and(|p| p.iter().any(|v| v.as_str() == Some("tools")));
            let zero_price = item.get("pricing").is_some_and(|pr| {
                is_zero_price(pr.get("prompt")) && is_zero_price(pr.get("completion"))
            });
            if zero_price && marked_free && supports_tools && !out.iter().any(|existing| existing == id) {
                out.push(id.to_string());
            }
        }
    }
    Ok(out)
}

/// Resilient `ChatModel` wrapper for [`FREE_GATEWAY_BASE`] that transparently fails over across
/// verified 0-cost tool-calling models when any individual free model hits a daily sub-key cap
/// (HTTP 422), upstream rate limit (HTTP 429), or temporary provider error before streaming text.
pub struct FreeGatewayModel {
    primary: crate::openai::OpenAi,
    fallbacks: Vec<String>,
    active_override: Option<String>,
}

impl FreeGatewayModel {
    pub fn new(primary: crate::openai::OpenAi) -> Self {
        let fallbacks = CURATED_FREE_MODELS
            .iter()
            .map(|(id, _)| (*id).to_string())
            .collect();
        Self {
            primary,
            fallbacks,
            active_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_fallbacks(primary: crate::openai::OpenAi, fallbacks: Vec<String>) -> Self {
        Self {
            primary,
            fallbacks,
            active_override: None,
        }
    }

    fn candidate_order(&self) -> Vec<String> {
        let mut order = Vec::new();
        let first = self
            .active_override
            .as_deref()
            .unwrap_or(self.primary.model.as_str())
            .trim();
        if !first.is_empty() && !should_migrate_free_model(first) {
            order.push(first.to_string());
        }
        for fb in &self.fallbacks {
            if !order.iter().any(|seen| seen == fb) {
                order.push(fb.clone());
            }
        }
        if order.is_empty() && !first.is_empty() {
            order.push(first.to_string());
        }
        order
    }
}

fn should_failover_free_error(e: &ToolError) -> bool {
    if e.code == ErrorCode::Cancelled {
        return false;
    }
    let detail_bool = |k: &str| {
        e.details
            .as_ref()
            .and_then(|d| d.get(k))
            .and_then(Value::as_bool)
            == Some(true)
    };
    if detail_bool(crate::http::UNSENT_KEY) {
        return false;
    }
    let status = e
        .details
        .as_ref()
        .and_then(|d| {
            d.get(crate::http::HTTP_STATUS_KEY)
                .or_else(|| d.get("status"))
        })
        .and_then(Value::as_u64);
    if matches!(
        status,
        Some(401 | 402 | 403 | 404 | 408 | 422 | 429 | 500..=599)
    ) {
        return true;
    }
    let lower = e.message.to_ascii_lowercase();
    lower.contains("key limit exceeded")
        || lower.contains("rate-limited")
        || lower.contains("rate limit")
        || lower.contains("provider returned error")
        || lower.contains("paid_model_auth_required")
        || lower.contains("could not complete")
        || lower.contains("at most ")
        || lower.contains("temporarily")
        || lower.contains("overloaded")
}

impl crate::model::ChatModel for FreeGatewayModel {
    fn turn(
        &mut self,
        req: &crate::model::TurnRequest<'_>,
        on_delta: &mut dyn FnMut(crate::model::Delta),
        stop: &crate::model::Stop,
    ) -> Result<crate::model::TurnResult, ToolError> {
        const MAX_FAILOVER_TRIES: usize = 4;
        let candidates = self.candidate_order();
        let mut last_err: Option<ToolError> = None;

        for (idx, model_id) in candidates.iter().take(MAX_FAILOVER_TRIES).enumerate() {
            stop.check()?;
            if idx > 0 {
                on_delta(crate::model::Delta::Status(format!(
                    "Switching to free model {model_id}…"
                )));
            }
            let mut client = self.primary.clone();
            client.model = model_id.clone();
            let mut emitted_text = false;
            let result = client.turn(
                req,
                &mut |delta| {
                    if matches!(&delta, crate::model::Delta::Text(t) if !t.is_empty()) {
                        emitted_text = true;
                    }
                    on_delta(delta);
                },
                stop,
            );
            match result {
                Ok(ok) => {
                    if model_id != &self.primary.model {
                        self.active_override = Some(model_id.clone());
                    } else {
                        self.active_override = None;
                    }
                    return Ok(ok);
                }
                Err(err) => {
                    let can_failover = !emitted_text
                        && !stop.is_stopped()
                        && idx + 1 < candidates.len().min(MAX_FAILOVER_TRIES)
                        && should_failover_free_error(&err);
                    if !can_failover {
                        return Err(err);
                    }
                    log::warn!(
                        "Free model {model_id} refused turn ({}); failing over to next free model",
                        err.message
                    );
                    last_err = Some(err);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| {
            ToolError::new(
                ErrorCode::EngineMissing,
                "No free model could answer right now.",
            )
        }))
    }

    fn model(&self) -> String {
        self.active_override
            .clone()
            .unwrap_or_else(|| self.primary.model.clone())
    }

    fn context_window(&self, tag: &crate::requests::Tag) -> Option<crate::window::Window> {
        let mut client = self.primary.clone();
        if let Some(active) = &self.active_override {
            client.model = active.clone();
        }
        client.context_window(tag)
    }
}

fn is_zero_price(v: Option<&Value>) -> bool {
    match v {
        Some(Value::String(s)) => matches!(s.trim(), "0" | "0.0" | "0.00"),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f == 0.0),
        _ => false,
    }
}

fn list_opencode_models(timeout: Duration) -> Result<Vec<String>, ToolError> {
    let agent = crate::http::quick_agent(timeout);
    let mut req = agent
        .get(OPENCODE_ZEN_MODELS_URL)
        .header("Accept", "application/json")
        .header("User-Agent", "opencode/stable/2.6.4/opencode");
    if let Some(tok) = resolve_opencode_token() {
        req = req.header("Authorization", &format!("Bearer {tok}"));
    }
    let mut resp = req
        .call()
        .map_err(|e| ToolError::new(ErrorCode::EngineMissing, format!("Couldn't reach OpenCode models: {e}")))?;
    let status = resp.status().as_u16();
    let body = read_body_capped(resp.body_mut().as_reader(), 2 * 1024 * 1024)?;
    if status >= 400 {
        return Err(ToolError::new(ErrorCode::ProgramFailed, format!("OpenCode answered with HTTP {status}.")));
    }
    let parsed: Value = serde_json::from_slice(&body)
        .map_err(|e| ToolError::new(ErrorCode::GarbledOutput, format!("Invalid OpenCode model list: {e}")))?;
    let mut free_first = Vec::new();
    let mut rest = Vec::new();
    if let Some(arr) = parsed.get("data").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                if id.contains("free") || id == "big-pickle" {
                    free_first.push(id.to_string());
                } else {
                    rest.push(id.to_string());
                }
            }
        }
    }
    free_first.extend(rest);
    if free_first.is_empty() {
        free_first.push(OPENCODE_DEFAULT_MODEL.to_string());
    }
    Ok(free_first)
}

fn list_copilot_models(timeout: Duration) -> Result<Vec<String>, ToolError> {
    let defaults = || {
        vec![
            "gpt-4.1".to_string(),
            "claude-sonnet-4".to_string(),
            "gemini-2.5-pro".to_string(),
            "gpt-4o".to_string(),
            "o4-mini".to_string(),
        ]
    };
    let Some((tok, endpoint)) = resolve_copilot_token() else {
        return Err(ToolError::new(ErrorCode::BadSettings, "GitHub Copilot is not signed in.")
            .with_remediation("Tap Sign in on GitHub Copilot in Settings → AI."));
    };
    let base = endpoint.unwrap_or_else(|| COPILOT_INFERENCE_BASE.to_string());
    let url = format!("{}/models", base.trim_end_matches('/'));
    let agent = crate::http::quick_agent(timeout);
    let Ok(mut resp) = agent
        .get(&url)
        .header("Authorization", &format!("Bearer {tok}"))
        .header("Editor-Version", "vscode/1.99.0")
        .header("Copilot-Integration-Id", "vscode-chat")
        .header("Accept", "application/json")
        .call()
    else {
        return Ok(defaults());
    };
    if resp.status().as_u16() >= 400 {
        return Ok(defaults());
    }
    let Ok(body) = read_body_capped(resp.body_mut().as_reader(), 2 * 1024 * 1024) else {
        return Ok(defaults());
    };
    let Ok(parsed) = serde_json::from_slice::<Value>(&body) else {
        return Ok(defaults());
    };
    let mut ids = Vec::new();
    if let Some(arr) = parsed.get("data").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                && !ids.iter().any(|x| x == id)
            {
                ids.push(id.to_string());
            }
        }
    }
    if ids.is_empty() { Ok(defaults()) } else { Ok(ids) }
}

// ---------------- OpenCode Device OAuth ----------------

pub fn start_opencode_device_flow() -> Result<DeviceAuthStart, ToolError> {
    let url = format!("{OPENCODE_CONSOLE_BASE}/auth/device/code");
    let agent = crate::http::quick_agent(Duration::from_secs(15));
    let payload = json!({
        "client_id": OPENCODE_CLIENT_ID,
        "supports_org_scope": true,
    });
    let mut resp = agent
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("User-Agent", "opencode/stable/2.6.4/opencode")
        .send(payload.to_string().as_bytes())
        .map_err(|e| ToolError::new(ErrorCode::EngineMissing, format!("Couldn't start OpenCode sign-in: {e}")))?;

    let status = resp.status().as_u16();
    let body = read_body_capped(resp.body_mut().as_reader(), 256 * 1024)?;
    if status >= 400 {
        return Err(ToolError::new(
            ErrorCode::ProgramFailed,
            format!("OpenCode sign-in answered with HTTP {status}."),
        ));
    }
    let data: Value = serde_json::from_slice(&body)
        .map_err(|e| ToolError::new(ErrorCode::GarbledOutput, format!("Invalid OpenCode device code response: {e}")))?;
    let device_code = req_str(&data, "device_code")?;
    let user_code = req_str(&data, "user_code")?;
    let raw_uri = data
        .get("verification_uri_complete")
        .and_then(Value::as_str)
        .or_else(|| data.get("verification_uri").and_then(Value::as_str))
        .unwrap_or("/console/device");
    let verification_url = if raw_uri.starts_with("http://") || raw_uri.starts_with("https://") {
        raw_uri.to_string()
    } else if raw_uri.starts_with('/') {
        format!("https://opencode.ai{raw_uri}")
    } else {
        format!("{OPENCODE_CONSOLE_BASE}/{raw_uri}")
    };
    let interval_secs = data.get("interval").and_then(Value::as_u64).unwrap_or(5).max(2);
    let expires_in_secs = data.get("expires_in").and_then(Value::as_u64).unwrap_or(600).max(60);

    Ok(DeviceAuthStart {
        provider: OAuthProvider::OpenCode,
        device_code,
        user_code,
        verification_url,
        interval_secs,
        expires_in_secs,
    })
}

pub fn poll_opencode_device_flow(start: &DeviceAuthStart, cancel: &CancelToken) -> Result<OAuthAccount, ToolError> {
    let url = format!("{OPENCODE_CONSOLE_BASE}/auth/device/token");
    let agent = crate::http::quick_agent(Duration::from_secs(15));
    let deadline = Instant::now() + Duration::from_secs(start.expires_in_secs);
    let mut wait_secs = start.interval_secs;

    while Instant::now() < deadline {
        sleep_cancellable(Duration::from_secs(wait_secs), cancel)?;
        let payload = json!({
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            "device_code": start.device_code,
            "client_id": OPENCODE_CLIENT_ID,
        });
        let Ok(mut resp) = agent
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("User-Agent", "opencode/stable/2.6.4/opencode")
            .send(payload.to_string().as_bytes())
        else {
            continue;
        };
        let Ok(body) = read_body_capped(resp.body_mut().as_reader(), 256 * 1024) else {
            continue;
        };
        let Ok(data) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        if let Some(access) = data.get("access_token").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            let refresh = data.get("refresh_token").and_then(Value::as_str).unwrap_or("").to_string();
            let expires_in = data.get("expires_in").and_then(Value::as_u64).unwrap_or(3600);
            let label = fetch_opencode_user_email(&agent, access);
            let account = OAuthAccount {
                provider: OAuthProvider::OpenCode.id().to_string(),
                access_token: access.to_string(),
                refresh_token: refresh,
                expires_at_ms: now_ms().saturating_add(expires_in.saturating_mul(1000)),
                api_token: None,
                api_token_expires_at_ms: 0,
                api_endpoint: None,
                account_label: label,
            };
            save_account(account.clone())?;
            return Ok(account);
        }
        match data.get("error").and_then(Value::as_str).unwrap_or("") {
            "authorization_pending" | "" => {}
            "slow_down" => wait_secs = wait_secs.saturating_add(5),
            other => {
                return Err(ToolError::new(
                    ErrorCode::NoPermission,
                    format!("OpenCode sign-in was not completed: {other}"),
                ));
            }
        }
    }
    Err(ToolError::new(ErrorCode::TimedOut, "OpenCode sign-in timed out before it was approved in the browser."))
}

fn fetch_opencode_user_email(agent: &ureq::Agent, token: &str) -> Option<String> {
    let url = format!("{OPENCODE_CONSOLE_BASE}/api/user");
    let mut resp = agent
        .get(&url)
        .header("Authorization", &format!("Bearer {token}"))
        .header("Accept", "application/json")
        .call()
        .ok()?;
    let body = read_body_capped(resp.body_mut().as_reader(), 64 * 1024).ok()?;
    let data: Value = serde_json::from_slice(&body).ok()?;
    data.get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn resolve_opencode_token() -> Option<String> {
    let acc = get_account(OAuthProvider::OpenCode)?;
    if acc.expires_at_ms == 0 || now_ms().saturating_add(90_000) < acc.expires_at_ms || acc.refresh_token.is_empty() {
        return Some(acc.access_token);
    }
    let url = format!("{OPENCODE_CONSOLE_BASE}/auth/device/token");
    let agent = crate::http::quick_agent(Duration::from_secs(12));
    let payload = json!({
        "grant_type": "refresh_token",
        "refresh_token": acc.refresh_token,
        "client_id": OPENCODE_CLIENT_ID,
    });
    let Ok(mut resp) = agent
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("User-Agent", "opencode/stable/2.6.4/opencode")
        .send(payload.to_string().as_bytes())
    else {
        return Some(acc.access_token);
    };
    let Ok(body) = read_body_capped(resp.body_mut().as_reader(), 256 * 1024) else {
        return Some(acc.access_token);
    };
    let Ok(data) = serde_json::from_slice::<Value>(&body) else {
        return Some(acc.access_token);
    };
    let Some(new_access) = data.get("access_token").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Some(acc.access_token);
    };
    let new_refresh = data
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&acc.refresh_token)
        .to_string();
    let expires_in = data.get("expires_in").and_then(Value::as_u64).unwrap_or(3600);
    let updated = OAuthAccount {
        access_token: new_access.to_string(),
        refresh_token: new_refresh,
        expires_at_ms: now_ms().saturating_add(expires_in.saturating_mul(1000)),
        ..acc
    };
    let _ = save_account(updated.clone());
    Some(updated.access_token)
}

// ---------------- GitHub Copilot Device OAuth ----------------

pub fn start_copilot_device_flow() -> Result<DeviceAuthStart, ToolError> {
    let agent = crate::http::quick_agent(Duration::from_secs(15));
    let form = format!("client_id={COPILOT_CLIENT_ID}&scope=read%3Auser");
    let mut resp = agent
        .post("https://github.com/login/device/code")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .send(form.as_bytes())
        .map_err(|e| ToolError::new(ErrorCode::EngineMissing, format!("Couldn't start GitHub sign-in: {e}")))?;

    let status = resp.status().as_u16();
    let body = read_body_capped(resp.body_mut().as_reader(), 256 * 1024)?;
    if status >= 400 {
        return Err(ToolError::new(
            ErrorCode::ProgramFailed,
            format!("GitHub sign-in answered with HTTP {status}."),
        ));
    }
    let data: Value = serde_json::from_slice(&body)
        .map_err(|e| ToolError::new(ErrorCode::GarbledOutput, format!("Invalid GitHub device code response: {e}")))?;
    let device_code = req_str(&data, "device_code")?;
    let user_code = req_str(&data, "user_code")?;
    let verification_url = data
        .get("verification_uri")
        .and_then(Value::as_str)
        .unwrap_or("https://github.com/login/device")
        .to_string();
    let interval_secs = data.get("interval").and_then(Value::as_u64).unwrap_or(5).max(3);
    let expires_in_secs = data.get("expires_in").and_then(Value::as_u64).unwrap_or(900).max(60);

    Ok(DeviceAuthStart {
        provider: OAuthProvider::GitHubCopilot,
        device_code,
        user_code,
        verification_url,
        interval_secs,
        expires_in_secs,
    })
}

pub fn poll_copilot_device_flow(start: &DeviceAuthStart, cancel: &CancelToken) -> Result<OAuthAccount, ToolError> {
    let agent = crate::http::quick_agent(Duration::from_secs(15));
    let deadline = Instant::now() + Duration::from_secs(start.expires_in_secs);
    let mut wait_secs = start.interval_secs;

    while Instant::now() < deadline {
        sleep_cancellable(Duration::from_secs(wait_secs), cancel)?;
        let form = format!(
            "client_id={COPILOT_CLIENT_ID}&device_code={}&grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code",
            url_encode(&start.device_code)
        );
        let Ok(mut resp) = agent
            .post("https://github.com/login/oauth/access_token")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Accept", "application/json")
            .send(form.as_bytes())
        else {
            continue;
        };
        let Ok(body) = read_body_capped(resp.body_mut().as_reader(), 256 * 1024) else {
            continue;
        };
        let Ok(data) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        if let Some(gh_token) = data.get("access_token").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            let login = fetch_github_login(&agent, gh_token);
            let (api_tok, api_exp, api_ep) = exchange_copilot_api_token(&agent, gh_token)
                .map(|(t, exp, ep)| (Some(t), exp, ep))
                .unwrap_or((None, 0, None));
            let account = OAuthAccount {
                provider: OAuthProvider::GitHubCopilot.id().to_string(),
                access_token: gh_token.to_string(),
                refresh_token: String::new(),
                expires_at_ms: 0,
                api_token: api_tok,
                api_token_expires_at_ms: api_exp,
                api_endpoint: api_ep,
                account_label: login,
            };
            save_account(account.clone())?;
            return Ok(account);
        }
        match data.get("error").and_then(Value::as_str).unwrap_or("") {
            "authorization_pending" | "" => {}
            "slow_down" => wait_secs = wait_secs.saturating_add(5),
            other => {
                return Err(ToolError::new(
                    ErrorCode::NoPermission,
                    format!("GitHub sign-in was not completed: {other}"),
                ));
            }
        }
    }
    Err(ToolError::new(ErrorCode::TimedOut, "GitHub sign-in timed out before it was approved in the browser."))
}

fn fetch_github_login(agent: &ureq::Agent, gh_token: &str) -> Option<String> {
    let mut resp = agent
        .get("https://api.github.com/user")
        .header("Authorization", &format!("Bearer {gh_token}"))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "CraftAnything-Android")
        .call()
        .ok()?;
    let body = read_body_capped(resp.body_mut().as_reader(), 64 * 1024).ok()?;
    let data: Value = serde_json::from_slice(&body).ok()?;
    data.get("login")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("@{s}"))
}

fn exchange_copilot_api_token(agent: &ureq::Agent, gh_token: &str) -> Option<(String, u64, Option<String>)> {
    let mut resp = agent
        .get("https://api.github.com/copilot_internal/v2/token")
        .header("Authorization", &format!("token {gh_token}"))
        .header("Editor-Version", "vscode/1.99.0")
        .header("Editor-Plugin-Version", "copilot-chat/0.26.0")
        .header("Accept", "application/json")
        .call()
        .ok()?;
    if resp.status().as_u16() >= 400 {
        return None;
    }
    let body = read_body_capped(resp.body_mut().as_reader(), 128 * 1024).ok()?;
    let data: Value = serde_json::from_slice(&body).ok()?;
    let tok = data.get("token").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_string();
    let exp_secs = data.get("expires_at").and_then(Value::as_u64).unwrap_or(0);
    let exp_ms = if exp_secs > 0 { exp_secs.saturating_mul(1000) } else { now_ms().saturating_add(20 * 60 * 1000) };
    let endpoint = data
        .get("endpoints")
        .and_then(|e| e.get("api"))
        .and_then(Value::as_str)
        .map(str::to_string);
    Some((tok, exp_ms, endpoint))
}

pub fn resolve_copilot_token() -> Option<(String, Option<String>)> {
    let acc = get_account(OAuthProvider::GitHubCopilot)?;
    if let Some(tok) = acc.api_token.as_ref().filter(|s| !s.is_empty())
        && now_ms().saturating_add(60_000) < acc.api_token_expires_at_ms
    {
        return Some((tok.clone(), acc.api_endpoint));
    }
    let agent = crate::http::quick_agent(Duration::from_secs(12));
    if let Some((tok, exp_ms, ep)) = exchange_copilot_api_token(&agent, &acc.access_token) {
        let updated = OAuthAccount {
            api_token: Some(tok.clone()),
            api_token_expires_at_ms: exp_ms,
            api_endpoint: ep.clone().or(acc.api_endpoint),
            ..acc
        };
        let _ = save_account(updated.clone());
        return Some((tok, updated.api_endpoint));
    }
    Some((acc.access_token, acc.api_endpoint))
}

// ---------------- OpenRouter 1-Tap Browser PKCE OAuth ----------------

pub struct OpenRouterPkceSession {
    listener: TcpListener,
    pub auth_url: String,
    verifier: String,
}

pub fn start_openrouter_pkce_flow() -> Result<OpenRouterPkceSession, ToolError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| ToolError::internal(format!("Couldn't start local OAuth callback listener: {e}")))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| ToolError::internal(format!("Couldn't configure OAuth callback listener: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| ToolError::internal(format!("Couldn't read OAuth callback port: {e}")))?
        .port();
    let verifier = generate_pkce_verifier();
    let challenge = pkce_s256_challenge(&verifier);
    let callback_url = format!("http://localhost:{port}/auth/callback");
    let auth_url = format!(
        "https://openrouter.ai/auth?callback_url={}&code_challenge={}&code_challenge_method=S256",
        url_encode(&callback_url),
        url_encode(&challenge),
    );
    Ok(OpenRouterPkceSession { listener, auth_url, verifier })
}

pub fn wait_openrouter_pkce_flow(session: OpenRouterPkceSession, cancel: &CancelToken) -> Result<String, ToolError> {
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut code_found: Option<String> = None;

    while Instant::now() < deadline {
        cancel.check()?;
        match session.listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                if let Some(code) = extract_query_param(path, "code") {
                    let html = "<!doctype html><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Craft Anything</title><style>body{background:#121316;color:#ececec;font-family:system-ui,sans-serif;display:flex;align-items:center;justify-content:center;min-height:90vh;margin:0;text-align:center}a{display:inline-block;margin-top:16px;padding:12px 22px;background:#4c8dff;color:#fff;text-decoration:none;border-radius:10px;font-weight:600}</style><div><h2>OpenRouter conectado</h2><p>Volviendo a Craft Anything…</p><a href=\"craftanything://oauth-success\">Volver a Craft Anything</a></div><script>location.replace('craftanything://oauth-success');</script>";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        html.len(),
                        html
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                    code_found = Some(code);
                    break;
                } else {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(120));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(120));
            }
        }
    }

    let code = code_found.ok_or_else(|| {
        ToolError::new(ErrorCode::TimedOut, "OpenRouter sign-in timed out before returning from the browser.")
    })?;

    let agent = crate::http::quick_agent(Duration::from_secs(15));
    let payload = json!({
        "code": code,
        "code_verifier": session.verifier,
        "code_challenge_method": "S256",
    });
    let mut resp = agent
        .post("https://openrouter.ai/api/v1/auth/keys")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .send(payload.to_string().as_bytes())
        .map_err(|e| ToolError::new(ErrorCode::EngineMissing, format!("Couldn't exchange OpenRouter OAuth code: {e}")))?;

    let status = resp.status().as_u16();
    let body = read_body_capped(resp.body_mut().as_reader(), 128 * 1024)?;
    if status >= 400 {
        return Err(ToolError::new(
            ErrorCode::ProgramFailed,
            format!("OpenRouter key exchange answered with HTTP {status}."),
        ));
    }
    let data: Value = serde_json::from_slice(&body)
        .map_err(|e| ToolError::new(ErrorCode::GarbledOutput, format!("Invalid OpenRouter key response: {e}")))?;
    req_str(&data, "key")
}

// ---------------- Helpers (PKCE S256, URL encoding, bounded I/O) ----------------

fn req_str(v: &Value, key: &str) -> Result<String, ToolError> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| ToolError::new(ErrorCode::GarbledOutput, format!("OAuth response missing '{key}'.")))
}

fn read_body_capped(reader: impl Read, max_bytes: usize) -> Result<Vec<u8>, ToolError> {
    let mut buf = Vec::new();
    let limit = u64::try_from(max_bytes).unwrap_or(1024 * 1024);
    reader
        .take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| ToolError::new(ErrorCode::EngineMissing, format!("Network read error: {e}")))?;
    Ok(buf)
}

fn sleep_cancellable(duration: Duration, cancel: &CancelToken) -> Result<(), ToolError> {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        cancel.check()?;
        std::thread::sleep(Duration::from_millis(150));
    }
    cancel.check()
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0f));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble & 0x0f {
        n @ 0..=9 => char::from(b'0' + n),
        n => char::from(b'A' + (n - 10)),
    }
}

fn extract_query_param(path_and_query: &str, want_key: &str) -> Option<String> {
    let (_, query) = path_and_query.split_once('?')?;
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        if k == want_key {
            let decoded = percent_decode(v);
            if !decoded.trim().is_empty() {
                return Some(decoded);
            }
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'+' {
            out.push(b' ');
            i += 1;
        } else if b == b'%'
            && let (Some(&h1), Some(&h2)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(v1), Some(v2)) = (from_hex(h1), from_hex(h2))
        {
            out.push((v1 << 4) | v2);
            i += 3;
        } else {
            out.push(b);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn generate_pkce_verifier() -> String {
    let mut random = [0u8; 32];
    if !fill_os_urandom(&mut random) {
        use std::hash::{BuildHasher, Hasher};
        let mut seed = Vec::with_capacity(64);
        seed.extend_from_slice(&now_ms().to_le_bytes());
        seed.extend_from_slice(&std::process::id().to_le_bytes());
        for _ in 0..4 {
            let h = std::collections::hash_map::RandomState::new().build_hasher().finish();
            seed.extend_from_slice(&h.to_le_bytes());
        }
        random = sha256(&seed);
    }
    URL_SAFE_NO_PAD.encode(random)
}

fn fill_os_urandom(buf: &mut [u8]) -> bool {
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buf))
        .is_ok()
}

pub(crate) fn pkce_s256_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(sha256(verifier.as_bytes()))
}

/// Pure-Rust FIPS 180-4 SHA-256 (zero external crate or unsafe code).
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word_bytes) in chunk.chunks_exact(4).enumerate() {
            if let (Some(slot), Ok(arr)) = (w.get_mut(i), <[u8; 4]>::try_from(word_bytes)) {
                *slot = u32::from_be_bytes(arr);
            }
        }
        for i in 16..64 {
            let w15 = w.get(i - 15).copied().unwrap_or(0);
            let w2 = w.get(i - 2).copied().unwrap_or(0);
            let w16 = w.get(i - 16).copied().unwrap_or(0);
            let w7 = w.get(i - 7).copied().unwrap_or(0);
            let s0 = w15.rotate_right(7) ^ w15.rotate_right(18) ^ (w15 >> 3);
            let s1 = w2.rotate_right(17) ^ w2.rotate_right(19) ^ (w2 >> 10);
            if let Some(slot) = w.get_mut(i) {
                *slot = w16.wrapping_add(s0).wrapping_add(w7).wrapping_add(s1);
            }
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let wi = w.get(i).copied().unwrap_or(0);
            let ki = K.get(i).copied().unwrap_or(0);
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(ki).wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (dest, word) in out.chunks_exact_mut(4).zip(h.iter()) {
        dest.copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc7636_pkce_s256_vector_matches() {
        // RFC 7636 Appendix B official PKCE S256 test vector
        assert_eq!(
            pkce_s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn gateway_url_classification_is_exact() {
        assert!(is_free_gateway(FREE_GATEWAY_BASE));
        assert!(!is_free_gateway("http://api.kilo.ai/api/openrouter"));
        assert!(is_opencode_oauth_base(OPENCODE_INFERENCE_BASE));
        assert!(is_copilot_oauth_base(COPILOT_INFERENCE_BASE));
        assert!(is_subscription_or_free_base(FREE_GATEWAY_BASE));
        assert!(!is_subscription_or_free_base("https://api.together.xyz/v1"));
    }

    #[test]
    fn query_extraction_decodes_oauth_code() {
        assert_eq!(
            extract_query_param("/auth/callback?code=abc%2B123&state=ok", "code").as_deref(),
            Some("abc+123")
        );
    }

    #[test]
    fn retired_free_models_are_flagged_for_migration() {
        assert!(should_migrate_free_model("upstage/solar-mini-4-5-free"));
        assert!(should_migrate_free_model("scaledown/toolcall:free"));
        assert!(should_migrate_free_model("stealth/glyph-cluster"));
        assert!(should_migrate_free_model(""));
        assert!(!should_migrate_free_model("kilo-auto/free"));
        assert!(!should_migrate_free_model("reflection/beam-contributor"));
    }

    #[test]
    fn free_gateway_model_fails_over_on_422_key_limit_and_remembers_healthy_model() {
        use crate::model::{ChatModel, Delta, Effort, Msg, Stop, TurnRequest};
        use std::sync::{Arc, Mutex as StdMutex};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let addr = listener.local_addr().expect("local addr");
        let seen_requests: Arc<StdMutex<Vec<(String, String)>>> =
            Arc::new(StdMutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen_requests);

        let handle = std::thread::spawn(move || {
            for turn_idx in 0..3 {
                let (mut stream, _) = listener.accept().expect("accept");
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .expect("timeout");
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let hdr = String::from_utf8_lossy(&raw[..pos]).into_owned();
                        for line in hdr.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                        header_end = Some(pos + 4);
                    }
                    if let Some(end) = header_end
                        && raw.len() >= end + content_len
                    {
                        break;
                    }
                }
                let end = header_end.unwrap_or(raw.len());
                let hdr_str = String::from_utf8_lossy(&raw[..end]).into_owned();
                let ua = hdr_str
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("user-agent")
                            .then(|| v.trim().to_string())
                    })
                    .unwrap_or_default();
                let body_val: Value =
                    serde_json::from_slice(&raw[end..end + content_len]).unwrap_or(Value::Null);
                let model = body_val
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                seen_clone.lock().unwrap().push((model, ua));

                if turn_idx == 0 {
                    // Simulate exact HTTP 422 daily key limit error from tablet screenshot
                    let err_body = r#"{"error":"The model provider refused this request. Provider message: Key limit exceeded (daily limit)."}"#;
                    let resp = format!(
                        "HTTP/1.1 422 Unprocessable Entity\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        err_body.len(),
                        err_body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else {
                    let sse = "data: {\"id\":\"1\",\"model\":\"kilo-auto/free\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"¡Hola! Todo listo.\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"1\",\"model\":\"kilo-auto/free\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":5}}\n\ndata: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        sse.len(),
                        sse
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
        });

        let mut base_client = crate::openai::OpenAi::compatible(
            "Free Models",
            &format!("http://{addr}"),
            None,
            "test-exhausted/free",
        );
        configure_compatible_client(FREE_GATEWAY_BASE, &mut base_client, "ses_test");

        let mut wrapper = FreeGatewayModel::with_fallbacks(
            base_client,
            vec![
                "test-exhausted/free".to_string(),
                "kilo-auto/free".to_string(),
            ],
        );

        let msgs = vec![Msg::user_text("Hola")];
        let req = TurnRequest {
            system: "Responde en espanol.",
            messages: &msgs,
            tools: &[],
            effort: Effort::Medium,
            max_tokens: 512,
            tag: Default::default(),
        };

        // Turn 1: first model fails with 422 Key limit exceeded -> automatically fails over to kilo-auto/free!
        let mut streamed = String::new();
        let res1 = wrapper
            .turn(
                &req,
                &mut |d| {
                    if let Delta::Text(t) = d {
                        streamed.push_str(&t);
                    }
                },
                &Stop::default(),
            )
            .expect("turn 1 succeeds via failover");
        assert_eq!(res1.message.text(), "¡Hola! Todo listo.");
        assert_eq!(streamed, "¡Hola! Todo listo.");
        assert_eq!(wrapper.model(), "kilo-auto/free");

        // Turn 2: goes directly to remembered healthy model (kilo-auto/free) without retrying dead model!
        let res2 = wrapper
            .turn(&req, &mut |_| {}, &Stop::default())
            .expect("turn 2 succeeds directly");
        assert_eq!(res2.message.text(), "¡Hola! Todo listo.");

        handle.join().expect("server thread");
        let recorded = seen_requests.lock().unwrap().clone();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0].0, "test-exhausted/free");
        assert_eq!(recorded[0].1, "Kilo-Code/5.0.0");
        assert_eq!(recorded[1].0, "kilo-auto/free");
        assert_eq!(recorded[2].0, "kilo-auto/free");
    }
}
