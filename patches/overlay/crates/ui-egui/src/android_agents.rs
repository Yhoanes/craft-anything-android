//! Built-in Free Models & 1-Tap Browser OAuth Sign-In hub for Android ARM64.
//!
//! Replaces external CLI agent subprocesses and terminal TUIs with:
//! - Instant zero-login `Free Models` (ready on first launch for both Chat and Builder).
//! - 1-Tap Browser OAuth (`OpenCode`, `OpenRouter` PKCE, `GitHub Copilot`).
//! - 1-Tap `Google AI Studio (Gemini)` free API key helper from clipboard.

use crate::i18n::{tr, trf};
use crate::theme::{self, Tokens};
use crate::{CraftApp, Done, icons, widgets};
use craft_anything_ai::cloud_oauth::{
    self, COPILOT_DEFAULT_MODEL, COPILOT_INFERENCE_BASE, CURATED_FREE_MODELS, FREE_BACKEND_NAME,
    OAuthProvider, OPENCODE_DEFAULT_MODEL, OPENCODE_INFERENCE_BASE, OPENROUTER_FREE_MODEL,
};
use craft_anything_ai::{BackendConfig, BackendKind};
use egui::{RichText, Ui};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct PendingBrowserAuth {
    pub provider: OAuthProvider,
    pub verification_url: String,
    pub user_code: Option<String>,
}

#[derive(Debug, Default)]
pub struct AndroidAgentFlow {
    pub active_oauth: Option<(OAuthProvider, u64)>,
    pub pending_info: Arc<Mutex<Option<PendingBrowserAuth>>>,
    oauth_cache: Option<(Instant, BTreeMap<OAuthProvider, Option<String>>)>,
}

impl AndroidAgentFlow {
    pub fn invalidate(&mut self) {
        self.oauth_cache = None;
    }

    pub fn cached_accounts(&mut self) -> &BTreeMap<OAuthProvider, Option<String>> {
        let stale = self
            .oauth_cache
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(5));
        if stale {
            let mut map = BTreeMap::new();
            for p in [OAuthProvider::OpenCode, OAuthProvider::GitHubCopilot] {
                if let Some(acc) = cloud_oauth::get_account(p)
                    && !acc.access_token.trim().is_empty()
                {
                    map.insert(p, acc.account_label);
                }
            }
            self.oauth_cache = Some((Instant::now(), map));
        }
        let (_, map) = self
            .oauth_cache
            .get_or_insert_with(|| (Instant::now(), BTreeMap::new()));
        map
    }
}

struct OAuthCardSpec {
    provider: OAuthProvider,
    title: &'static str,
    summary: &'static str,
    icon: &'static str,
}

const OAUTH_CARDS: &[OAuthCardSpec] = &[
    OAuthCardSpec {
        provider: OAuthProvider::OpenCode,
        title: "OpenCode",
        summary: "Sign in with your OpenCode account in the browser to unlock Zen Free and Go models.",
        icon: "globe",
    },
    OAuthCardSpec {
        provider: OAuthProvider::OpenRouter,
        title: "OpenRouter",
        summary: "1-tap browser sign-in (Google or GitHub) to connect OpenRouter free and pro models.",
        icon: "sparkles",
    },
    OAuthCardSpec {
        provider: OAuthProvider::GitHubCopilot,
        title: "GitHub Copilot",
        summary: "Sign in with GitHub in the browser to use GPT-4.1, Claude Sonnet 4 and Gemini 2.5 Pro with Copilot.",
        icon: "bot",
    },
];

impl CraftApp {
    pub fn start_android_oauth(&mut self, provider: OAuthProvider) {
        if self.android_agents.active_oauth.is_some() {
            return;
        }
        if let Ok(mut slot) = self.android_agents.pending_info.lock() {
            *slot = None;
        }
        let pending_slot = Arc::clone(&self.android_agents.pending_info);
        let title = provider.backend_name().to_string();

        let job_id = self.jobs.spawn(title, true, move |j| {
            j.report(craft_anything_engine::Progress {
                fraction: None,
                message: tr("Waiting for browser sign-in…"),
            });
            match provider {
                OAuthProvider::OpenCode => {
                    let start = cloud_oauth::start_opencode_device_flow().map_err(|e| e.message)?;
                    if let Some(bridge) = crate::android_bridge::bridge() {
                        bridge.set_clipboard_text(&start.user_code);
                        bridge.open_url(&start.verification_url);
                    }
                    if let Ok(mut slot) = pending_slot.lock() {
                        *slot = Some(PendingBrowserAuth {
                            provider,
                            verification_url: start.verification_url.clone(),
                            user_code: Some(start.user_code.clone()),
                        });
                    }
                    let acc = cloud_oauth::poll_opencode_device_flow(&start, &j.cancel)
                        .map_err(|e| e.message)?;
                    Ok(Done::AndroidOAuthSignedIn {
                        provider,
                        api_key: None,
                        account_label: acc.account_label,
                    })
                }
                OAuthProvider::GitHubCopilot => {
                    let start = cloud_oauth::start_copilot_device_flow().map_err(|e| e.message)?;
                    if let Some(bridge) = crate::android_bridge::bridge() {
                        bridge.set_clipboard_text(&start.user_code);
                        bridge.open_url(&start.verification_url);
                    }
                    if let Ok(mut slot) = pending_slot.lock() {
                        *slot = Some(PendingBrowserAuth {
                            provider,
                            verification_url: start.verification_url.clone(),
                            user_code: Some(start.user_code.clone()),
                        });
                    }
                    let acc = cloud_oauth::poll_copilot_device_flow(&start, &j.cancel)
                        .map_err(|e| e.message)?;
                    Ok(Done::AndroidOAuthSignedIn {
                        provider,
                        api_key: None,
                        account_label: acc.account_label,
                    })
                }
                OAuthProvider::OpenRouter => {
                    let session = cloud_oauth::start_openrouter_pkce_flow().map_err(|e| e.message)?;
                    if let Some(bridge) = crate::android_bridge::bridge() {
                        bridge.open_url(&session.auth_url);
                    }
                    if let Ok(mut slot) = pending_slot.lock() {
                        *slot = Some(PendingBrowserAuth {
                            provider,
                            verification_url: session.auth_url.clone(),
                            user_code: None,
                        });
                    }
                    let key = cloud_oauth::wait_openrouter_pkce_flow(session, &j.cancel)
                        .map_err(|e| e.message)?;
                    Ok(Done::AndroidOAuthSignedIn {
                        provider,
                        api_key: Some(key),
                        account_label: None,
                    })
                }
            }
        });

        self.android_agents.active_oauth = Some((provider, job_id));
    }

    pub fn cancel_android_oauth(&mut self) {
        if let Some((_, job_id)) = self.android_agents.active_oauth.take() {
            self.jobs.cancel(job_id);
        }
        if let Ok(mut slot) = self.android_agents.pending_info.lock() {
            *slot = None;
        }
    }

    pub fn android_oauth_signed_in(
        &mut self,
        provider: OAuthProvider,
        api_key: Option<String>,
        account_label: Option<String>,
    ) {
        self.android_agents.active_oauth = None;
        if let Ok(mut slot) = self.android_agents.pending_info.lock() {
            *slot = None;
        }
        self.android_agents.invalidate();

        let (cfg, key) = match provider {
            OAuthProvider::OpenCode => (
                BackendConfig {
                    name: provider.backend_name().to_string(),
                    kind: BackendKind::OpenaiCompatible,
                    model: OPENCODE_DEFAULT_MODEL.to_string(),
                    base_url: Some(OPENCODE_INFERENCE_BASE.to_string()),
                    ssh_host: None,
                    enabled: true,
                },
                None,
            ),
            OAuthProvider::GitHubCopilot => (
                BackendConfig {
                    name: provider.backend_name().to_string(),
                    kind: BackendKind::OpenaiCompatible,
                    model: COPILOT_DEFAULT_MODEL.to_string(),
                    base_url: Some(COPILOT_INFERENCE_BASE.to_string()),
                    ssh_host: None,
                    enabled: true,
                },
                None,
            ),
            OAuthProvider::OpenRouter => (
                BackendConfig {
                    name: provider.backend_name().to_string(),
                    kind: BackendKind::Openrouter,
                    model: OPENROUTER_FREE_MODEL.to_string(),
                    base_url: None,
                    ssh_host: None,
                    enabled: true,
                },
                api_key,
            ),
        };

        let backend_name = cfg.name.clone();
        self.add_backend(cfg, key);
        self.choose_backend(Some(backend_name.clone()));

        let display = match account_label.filter(|s| !s.is_empty()) {
            Some(acc) => format!("{backend_name} ({acc})"),
            None => backend_name,
        };
        self.toast(trf("Connected to {name}.", &[("name", &display)]), false);
    }

    pub fn sign_out_android_oauth(&mut self, provider: OAuthProvider) {
        let _ = cloud_oauth::remove_account(provider);
        self.android_agents.invalidate();
        let name = provider.backend_name().to_string();
        if self.backends.iter().any(|b| b.name == name) {
            self.remove_backend(&name);
        }
        if self.state.backend.as_deref() == Some(name.as_str()) {
            let fallback = self
                .backends
                .iter()
                .find(|b| b.enabled && b.name != name)
                .map(|b| b.name.clone());
            self.choose_backend(fallback);
        }
        self.toast(trf("Signed out of {name}.", &[("name", &name)]), false);
    }
}

/// Render the Free Models + 1-Tap Browser Sign-In hub on Android (`FirstRun → AI` and `Settings → AI`).
pub fn section(app: &mut CraftApp, ui: &mut Ui) {
    if !crate::android_bridge::is_android() {
        return;
    }

    if let Some((_, job_id)) = app.android_agents.active_oauth
        && !app.jobs.running().any(|j| j.id == job_id)
    {
        app.android_agents.active_oauth = None;
        if let Ok(mut slot) = app.android_agents.pending_info.lock() {
            *slot = None;
        }
        app.android_agents.invalidate();
    }

    let t = Tokens::get(ui.ctx());
    let cached_oauth = app.android_agents.cached_accounts().clone();
    let active_oauth = app.android_agents.active_oauth.map(|(p, _)| p);
    let pending_snapshot = app
        .android_agents
        .pending_info
        .lock()
        .ok()
        .and_then(|g| g.clone());

    ui.add_space(theme::space::SM);
    widgets::caption(ui, "Free models & browser sign-in");
    ui.add_space(theme::space::XS);
    ui.add(
        egui::Label::new(
            RichText::new(tr(
                "Start right away with built-in free models, or sign in with your account in the browser in one tap.",
            ))
            .color(t.text_faint)
            .size(theme::CAPTION),
        )
        .wrap(),
    );
    ui.add_space(theme::space::SM);

    // 1. Built-in Zero-Login Free Models Card
    let mut enable_free = false;
    let mut select_backend: Option<String> = None;
    let mut switch_free_model: Option<&'static str> = None;

    let free_entry = app
        .backends
        .iter()
        .find(|b| b.name == FREE_BACKEND_NAME || b.base_url.as_deref().is_some_and(cloud_oauth::is_free_gateway))
        .cloned();
    let free_selected = free_entry
        .as_ref()
        .is_some_and(|b| b.enabled && app.state.backend.as_deref() == Some(b.name.as_str()));

    widgets::panel(&t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            icons::show(ui, "sparkles", theme::icon::MD, t.accent_ink);
            ui.add(egui::Label::new(RichText::new(FREE_BACKEND_NAME).font(theme::semibold(theme::BODY))).wrap());
            if free_selected {
                widgets::status_chip(ui, &tr("Selected"), t.on_accent, t.accent);
            } else if free_entry.as_ref().is_some_and(|b| b.enabled) {
                widgets::status_chip(ui, &tr("Added"), t.success, t.raised);
            }
        });
        ui.add_space(theme::space::XXS);
        ui.add(
            egui::Label::new(
                RichText::new(tr("Zero sign-in and zero API key. Ready immediately for chat and project builds."))
                    .color(t.text_dim)
                    .size(theme::SMALL),
            )
            .wrap(),
        );
        ui.add_space(theme::space::SM);

        let cur_model = free_entry
            .as_ref()
            .map(|b| b.model.as_str())
            .unwrap_or(cloud_oauth::FREE_DEFAULT_MODEL);
        let cur_label = CURATED_FREE_MODELS
            .iter()
            .find(|(id, _)| *id == cur_model)
            .map(|(_, label)| *label)
            .unwrap_or(cur_model);

        ui.horizontal_wrapped(|ui| {
            widgets::dropdown("android-free-model-quick")
                .selected_text(cur_label)
                .show_ui(ui, |ui| {
                    for &(id, label) in CURATED_FREE_MODELS {
                        if widgets::menu_item(ui, id == cur_model, label).clicked() {
                            switch_free_model = Some(id);
                        }
                    }
                });

            match &free_entry {
                Some(b) if b.enabled => {
                    if !free_selected && widgets::primary_icon(ui, Some("check"), "Use this", true).clicked() {
                        select_backend = Some(b.name.clone());
                    }
                }
                _ => {
                    if widgets::primary_icon(ui, Some("sparkles"), "Use Free Models", true).clicked() {
                        enable_free = true;
                    }
                }
            }
        });
    });
    ui.add_space(theme::space::SM);

    // 2. 1-Tap Browser OAuth Cards (OpenCode, OpenRouter, GitHub Copilot)
    let mut start_oauth: Option<OAuthProvider> = None;
    let mut cancel_oauth = false;
    let mut sign_out: Option<OAuthProvider> = None;
    let mut open_external: Option<String> = None;

    for card in OAUTH_CARDS {
        let backend_name = card.provider.backend_name();
        let configured = app.backends.iter().find(|b| b.name == backend_name).cloned();
        let has_saved_key = app
            .backend_keys
            .as_ref()
            .and_then(|m| m.get(backend_name).copied())
            == Some(true);
        let connected_label = cached_oauth.get(&card.provider).cloned().flatten();
        let is_connected = match card.provider {
            OAuthProvider::OpenRouter => configured.is_some() && has_saved_key,
            _ => cached_oauth.contains_key(&card.provider) || (configured.is_some() && has_saved_key),
        };
        let is_selected = configured
            .as_ref()
            .is_some_and(|b| b.enabled && app.state.backend.as_deref() == Some(b.name.as_str()));
        let is_signing_in = active_oauth == Some(card.provider);

        widgets::panel(&t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                icons::show(
                    ui,
                    card.icon,
                    theme::icon::MD,
                    if is_connected { t.accent_ink } else { t.text_dim },
                );
                ui.add(egui::Label::new(RichText::new(card.title).font(theme::semibold(theme::BODY))).wrap());
                if is_selected {
                    widgets::status_chip(ui, &tr("Selected"), t.on_accent, t.accent);
                } else if is_connected {
                    widgets::status_chip(ui, &tr("Connected"), t.success, t.raised);
                }
                if let Some(acc) = &connected_label {
                    ui.label(RichText::new(acc).color(t.text_faint).size(theme::CAPTION));
                }
            });
            ui.add_space(theme::space::XXS);
            ui.add(
                egui::Label::new(RichText::new(tr(card.summary)).color(t.text_dim).size(theme::SMALL)).wrap(),
            );
            ui.add_space(theme::space::SM);

            if is_signing_in {
                ui.horizontal_wrapped(|ui| {
                    ui.add(widgets::Spinner::new().size(theme::SMALL).color(t.accent));
                    ui.label(RichText::new(tr("Waiting for browser sign-in…")).color(t.text_dim).size(theme::SMALL));
                });
                if let Some(info) = pending_snapshot.as_ref().filter(|p| p.provider == card.provider) {
                    ui.add_space(theme::space::XS);
                    ui.horizontal_wrapped(|ui| {
                        if let Some(code) = &info.user_code {
                            widgets::status_chip(
                                ui,
                                &trf("Code copied: {code}", &[("code", code)]),
                                t.accent_ink,
                                t.accent_soft,
                            );
                        }
                        if widgets::secondary(ui, Some("external-link"), "Open browser").clicked() {
                            open_external = Some(info.verification_url.clone());
                        }
                        if widgets::ghost(ui, None, "Cancel").clicked() {
                            cancel_oauth = true;
                        }
                    });
                } else if widgets::ghost(ui, None, "Cancel").clicked() {
                    cancel_oauth = true;
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    if !is_connected {
                        if widgets::primary_icon(
                            ui,
                            Some("key-round"),
                            "Sign in in browser",
                            active_oauth.is_none(),
                        )
                        .clicked()
                        {
                            start_oauth = Some(card.provider);
                        }
                    } else {
                        if let Some(b) = &configured
                            && !is_selected
                            && widgets::primary_icon(ui, Some("check"), "Use this", true).clicked()
                        {
                            select_backend = Some(b.name.clone());
                        }
                        if widgets::secondary(ui, Some("refresh-cw"), "Sign in in browser").clicked() {
                            start_oauth = Some(card.provider);
                        }
                        if widgets::ghost(ui, None, "Sign out").clicked() {
                            sign_out = Some(card.provider);
                        }
                    }
                });
            }
        });
        ui.add_space(theme::space::SM);
    }

    // 3. 1-Tap Google AI Studio (Gemini Free Tier) Clipboard Helper Card
    let gemini_name = craft_anything_ai::detect::GEMINI_NAME;
    let gemini_configured = app.backends.iter().find(|b| b.kind == BackendKind::Gemini).cloned();
    let gemini_selected = gemini_configured
        .as_ref()
        .is_some_and(|b| b.enabled && app.state.backend.as_deref() == Some(b.name.as_str()));
    let mut paste_gemini_clipboard = false;

    widgets::panel(&t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            icons::show(
                ui,
                "key-round",
                theme::icon::MD,
                if gemini_configured.is_some() { t.accent_ink } else { t.text_dim },
            );
            ui.add(egui::Label::new(RichText::new(gemini_name).font(theme::semibold(theme::BODY))).wrap());
            if gemini_selected {
                widgets::status_chip(ui, &tr("Selected"), t.on_accent, t.accent);
            } else if gemini_configured.is_some() {
                widgets::status_chip(ui, &tr("Connected"), t.success, t.raised);
            }
        });
        ui.add_space(theme::space::XXS);
        ui.add(
            egui::Label::new(
                RichText::new(tr(
                    "Get a free Gemini API key from Google AI Studio in your browser, then connect from clipboard in 1 tap.",
                ))
                .color(t.text_dim)
                .size(theme::SMALL),
            )
            .wrap(),
        );
        ui.add_space(theme::space::SM);
        ui.horizontal_wrapped(|ui| {
            if let Some(b) = &gemini_configured
                && !gemini_selected
                && widgets::primary_icon(ui, Some("check"), "Use this", true).clicked()
            {
                select_backend = Some(b.name.clone());
            }
            if widgets::secondary(ui, Some("external-link"), "Get free key").clicked() {
                open_external = Some("https://aistudio.google.com/apikey".to_string());
            }
            if widgets::primary_icon(ui, Some("clipboard-paste"), "Paste key & connect", true).clicked() {
                paste_gemini_clipboard = true;
            }
        });
    });
    ui.add_space(theme::space::SM);

    // Apply deferred actions
    if enable_free {
        let cfg = cloud_oauth::free_models_backend();
        let name = cfg.name.clone();
        app.add_backend(cfg, None);
        app.choose_backend(Some(name));
    }
    if let Some(new_model) = switch_free_model {
        match free_entry {
            Some(mut b) => {
                b.enabled = true;
                b.model = new_model.to_string();
                let name = b.name.clone();
                app.add_backend(b, None);
                app.choose_backend(Some(name));
            }
            None => {
                let mut cfg = cloud_oauth::free_models_backend();
                cfg.model = new_model.to_string();
                let name = cfg.name.clone();
                app.add_backend(cfg, None);
                app.choose_backend(Some(name));
            }
        }
    }
    if let Some(name) = select_backend {
        app.choose_backend(Some(name));
    }
    if let Some(p) = start_oauth {
        app.start_android_oauth(p);
    }
    if cancel_oauth {
        app.cancel_android_oauth();
    }
    if let Some(p) = sign_out {
        app.sign_out_android_oauth(p);
    }
    if let Some(url) = open_external {
        if let Some(bridge) = crate::android_bridge::bridge() {
            bridge.open_url(&url);
        } else {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
    }
    if paste_gemini_clipboard {
        let clip = crate::android_bridge::bridge()
            .and_then(|b| b.get_clipboard_text())
            .unwrap_or_default();
        let trimmed = clip.trim().to_string();
        if trimmed.starts_with("AIza") && trimmed.len() >= 30 {
            let cfg = BackendConfig {
                name: gemini_name.to_string(),
                kind: BackendKind::Gemini,
                model: craft_anything_ai::openai::GEMINI_DEFAULT_MODEL.to_string(),
                base_url: None,
                ssh_host: None,
                enabled: true,
            };
            app.add_backend(cfg, Some(trimmed));
            app.choose_backend(Some(gemini_name.to_string()));
            app.toast(trf("Connected to {name}.", &[("name", gemini_name)]), false);
        } else {
            app.toast(
                tr("Copy your Gemini API key (starts with AIza) in Google AI Studio first."),
                true,
            );
        }
    }
}
