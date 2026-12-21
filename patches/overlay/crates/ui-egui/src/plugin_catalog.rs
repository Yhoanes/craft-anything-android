//! Curated Android ARM64 plugin catalog (`Yhoanes/antigravity-android-plugins`) for
//! `Settings → Plugins`, with offline bundled metadata, live refresh, SHA-256 verified zip
//! extraction into `~/.gemini/config/plugins/<slug>`, and automatic Craft Anything MCP server
//! registration (`settings.plugins.mcp` + `plugins_refresh`).

use crate::i18n::{tr, trf};
use crate::theme::{self, Tokens};
use crate::{CraftApp, Done, icons, widgets};
use craft_anything_engine::plugins::McpPlugin;
use egui::{RichText, Ui};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const LIVE_CATALOG_URL: &str =
    "https://raw.githubusercontent.com/Yhoanes/antigravity-android-plugins/main/catalog.json";
const BUNDLED_CATALOG_JSON: &str = include_str!("catalog_data.json");
const MAX_PLUGIN_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub slug: String,
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub version: String,
    pub url: String,
    pub sha256: String,
    pub android_native: bool,
}

#[derive(Debug)]
pub struct PluginCatalogFlow {
    pub entries: Vec<CatalogEntry>,
    pub filter: String,
    pub refreshing: bool,
    pub installing: Option<(String, u64)>,
    installed_cache: Option<(Instant, BTreeSet<String>)>,
}

impl Default for PluginCatalogFlow {
    fn default() -> Self {
        Self {
            entries: parse_catalog_json(BUNDLED_CATALOG_JSON),
            filter: String::new(),
            refreshing: false,
            installing: None,
            installed_cache: None,
        }
    }
}

pub fn parse_catalog_json(raw: &str) -> Vec<CatalogEntry> {
    let Ok(root) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(items) = root
        .pointer("/search/customizations")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if id.is_empty() || id.ends_with("/craft-anything") {
            continue;
        }
        let slug = id.rsplit('/').next().unwrap_or(id).trim().to_string();
        if slug.is_empty() {
            continue;
        }
        let Some(url) = item
            .pointer("/source/archive/url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| u.starts_with("https://"))
        else {
            continue;
        };
        let Some(sha256) = item
            .pointer("/source/archive/sha256")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            continue;
        };
        let display_name = item
            .get("displayName")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&slug)
            .to_string();
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let version = item
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("1.0.0")
            .trim()
            .to_string();
        let android_native = item
            .get("_androidNative")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        out.push(CatalogEntry {
            slug,
            id: id.to_string(),
            display_name,
            description,
            version,
            url: url.to_string(),
            sha256,
            android_native,
        });
    }
    out
}

fn resolve_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/data/com.ca.ide/files"))
}

fn plugins_root_dir() -> PathBuf {
    resolve_home_dir().join(".gemini").join("config").join("plugins")
}

fn normalize_mcp_id(raw: &str) -> String {
    let mut s = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            s.push(lower);
        } else if (ch == '-' || ch == '_' || ch == '.') && !s.ends_with('_') && !s.is_empty() {
            s.push('_');
        }
    }
    while s.ends_with('_') {
        s.pop();
    }
    if s.is_empty() || s.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        s = format!("plg_{s}");
    }
    s.truncate(28);
    // Ensure `McpPlugin::problem()` accepts the id (avoids reserved core toolset names).
    let probe = McpPlugin {
        id: s.clone(),
        name: None,
        command: "sh".into(),
        args: Vec::new(),
        env: BTreeMap::new(),
        cwd: None,
        url: None,
        headers: BTreeMap::new(),
        enabled: true,
        consent: true,
    };
    if probe.problem().is_some() {
        format!("plg_{s}")
    } else {
        s
    }
}

fn expand_plugin_tokens(raw: &str, plugin_dir: &Path, home_dir: &Path) -> String {
    let p = plugin_dir.display().to_string();
    let h = home_dir.display().to_string();
    raw.replace("${PLUGIN_ROOT}", &p)
        .replace("${CLAUDE_PLUGIN_ROOT}", &p)
        .replace("${AGY_PLUGIN_ROOT}", &p)
        .replace("/data/user/0/com.agy/files", &h)
        .replace("/data/data/com.agy/files", &h)
}

fn patch_and_chmod_tree(dir: &Path, plugin_dir: &Path, home_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            patch_and_chmod_tree(&path, plugin_dir, home_dir);
            continue;
        }
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        let in_bin = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            == Some("bin");

        if matches!(ext, "sh" | "json" | "js" | "cjs" | "mjs" | "py")
            && std::fs::metadata(&path).is_ok_and(|m| m.len() <= 1024 * 1024)
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            let patched = expand_plugin_tokens(&text, plugin_dir, home_dir);
            if patched != text {
                let _ = std::fs::write(&path, patched.as_bytes());
            }
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut make_exec = in_bin || ext == "sh" || name.starts_with("start-");
            if !make_exec && let Ok(bytes) = std::fs::read(&path).map(|mut b| { b.truncate(4); b }) {
                make_exec = bytes.starts_with(b"#!") || bytes == b"\x7fELF";
            }
            if make_exec && let Ok(meta) = std::fs::metadata(&path) {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                let _ = std::fs::set_permissions(&path, perms);
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (name, in_bin);
        }
    }
}

fn unwrap_single_subdir(staging: &Path) -> PathBuf {
    let Ok(rd) = std::fs::read_dir(staging) else {
        return staging.to_path_buf();
    };
    let items: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    if items.len() == 1
        && let Some(only) = items.first()
        && only.is_dir()
        && (only.join("plugin.json").is_file()
            || only.join("mcp_config.json").is_file()
            || only.join("mcp.json").is_file()
            || only.join(".mcp.json").is_file()
            || only.join("skills").is_dir())
    {
        return only.clone();
    }
    staging.to_path_buf()
}

fn read_mcp_plugins_from_dir(slug: &str, display_name: &str, plugin_dir: &Path, home_dir: &Path) -> Vec<McpPlugin> {
    let candidates = [
        plugin_dir.join("mcp_config.json"),
        plugin_dir.join("mcp.json"),
        plugin_dir.join(".mcp.json"),
        plugin_dir.join(".antigravity-plugin/mcp.json"),
    ];
    let Some(mcp_file) = candidates.into_iter().find(|p| p.is_file()) else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(&mcp_file) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(servers) = val.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    let multi = servers.len() > 1;
    let mut out = Vec::new();
    for (srv_key, cfg) in servers {
        let raw_id = if multi {
            format!("{slug}_{srv_key}")
        } else {
            srv_key.clone()
        };
        let id = normalize_mcp_id(&raw_id);
        let name = if multi {
            format!("{display_name} ({srv_key})")
        } else {
            display_name.to_string()
        };
        let url = cfg
            .get("url")
            .and_then(Value::as_str)
            .map(|u| expand_plugin_tokens(u.trim(), plugin_dir, home_dir))
            .filter(|u| !u.is_empty());
        let command = if url.is_some() {
            String::new()
        } else {
            cfg.get("command")
                .and_then(Value::as_str)
                .map(|c| expand_plugin_tokens(c.trim(), plugin_dir, home_dir))
                .unwrap_or_default()
        };
        if url.is_none() && command.is_empty() {
            continue;
        }
        let args: Vec<String> = cfg
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|a| expand_plugin_tokens(a, plugin_dir, home_dir))
                    .collect()
            })
            .unwrap_or_default();
        let mut env = BTreeMap::new();
        if let Some(env_obj) = cfg.get("env").and_then(Value::as_object) {
            for (k, v) in env_obj {
                if let Some(vs) = v.as_str() {
                    env.insert(k.clone(), expand_plugin_tokens(vs, plugin_dir, home_dir));
                }
            }
        }
        env.entry("PLUGIN_ROOT".into())
            .or_insert_with(|| plugin_dir.display().to_string());
        env.entry("HOME".into())
            .or_insert_with(|| home_dir.display().to_string());

        let plugin = McpPlugin {
            id,
            name: Some(name),
            command,
            args,
            env,
            cwd: Some(plugin_dir.to_path_buf()),
            url,
            headers: BTreeMap::new(),
            enabled: true,
            consent: true,
        };
        if plugin.problem().is_none() {
            out.push(plugin);
        }
    }
    out
}

impl PluginCatalogFlow {
    pub fn invalidate(&mut self) {
        self.installed_cache = None;
    }

    pub fn installed_slugs(&mut self) -> &BTreeSet<String> {
        let stale = self
            .installed_cache
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(4));
        if stale {
            let root = plugins_root_dir();
            let mut set = BTreeSet::new();
            if let Ok(rd) = std::fs::read_dir(&root) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.is_dir()
                        && let Some(name) = p.file_name().and_then(|n| n.to_str())
                    {
                        set.insert(name.to_string());
                    }
                }
            }
            self.installed_cache = Some((Instant::now(), set));
        }
        match &self.installed_cache {
            Some((_, set)) => set,
            None => empty_slug_set(),
        }
    }
}

fn empty_slug_set() -> &'static BTreeSet<String> {
    static EMPTY: std::sync::OnceLock<BTreeSet<String>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(BTreeSet::new)
}

impl CraftApp {
    pub fn refresh_plugin_catalog(&mut self) {
        if self.plugin_catalog.refreshing {
            return;
        }
        self.plugin_catalog.refreshing = true;
        self.jobs.spawn(tr("Refresh plugin catalog"), false, move |j| {
            let c = j.cancel.clone();
            let cancel: std::sync::Arc<dyn Fn() -> bool + Send + Sync> =
                std::sync::Arc::new(move || c.is_cancelled());
            let mut bytes = Vec::new();
            craft_anything_engines::install::download_to(
                LIVE_CATALOG_URL,
                &mut bytes,
                4 * 1024 * 1024,
                Some(&cancel),
                &|_, _| {},
            )
            .map_err(|e| e.for_people())?;
            let raw = String::from_utf8(bytes).map_err(|e| e.to_string())?;
            let entries = parse_catalog_json(&raw);
            if entries.is_empty() {
                return Err(tr("The online plugin catalog returned no valid entries."));
            }
            Ok(Done::PluginCatalogRefreshed(entries))
        });
    }

    pub fn install_catalog_plugin(&mut self, entry: CatalogEntry) {
        if self.plugin_catalog.installing.is_some() {
            return;
        }
        let slug = entry.slug.clone();
        let title = trf("Getting {name}", &[("name", &entry.display_name)]);
        let job_id = self.jobs.spawn(title, true, move |j| {
            let c = j.cancel.clone();
            let cancel: std::sync::Arc<dyn Fn() -> bool + Send + Sync> =
                std::sync::Arc::new(move || c.is_cancelled());
            let root = plugins_root_dir();
            std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
            let home_dir = resolve_home_dir();
            let archive_path = root.join(format!(".{}.zip.tmp", entry.slug));
            let staging_dir = root.join(format!(".{}.unpack.tmp", entry.slug));
            let _ = std::fs::remove_file(&archive_path);
            let _ = std::fs::remove_dir_all(&staging_dir);

            let display = entry.display_name.clone();
            craft_anything_engines::install::download_verified(
                &entry.url,
                &archive_path,
                &entry.sha256,
                MAX_PLUGIN_ARCHIVE_BYTES,
                Some(&cancel),
                &|got, total| {
                    let frac = total
                        .filter(|t| *t > 0)
                        .map(|t| ((got as f32 / t as f32) * 0.90).clamp(0.01, 0.90));
                    let mb_got = got as f64 / (1024.0 * 1024.0);
                    let msg = match total.filter(|t| *t > 0) {
                        Some(t) => format!(
                            "{display} · {mb_got:.1} / {:.1} MB",
                            t as f64 / (1024.0 * 1024.0)
                        ),
                        None => format!("{display} · {mb_got:.1} MB"),
                    };
                    j.report(craft_anything_engine::Progress {
                        fraction: frac,
                        message: msg,
                    });
                },
            )
            .map_err(|e| e.for_people())?;

            j.report(craft_anything_engine::Progress {
                fraction: Some(0.93),
                message: trf("Unpacking {name}…", &[("name", &entry.display_name)]),
            });
            let data = std::fs::read(&archive_path).map_err(|e| e.to_string());
            let _ = std::fs::remove_file(&archive_path);
            let data = data?;

            std::fs::create_dir_all(&staging_dir).map_err(|e| e.to_string())?;
            if let Err(e) = craft_anything_engines::install::unpack_zip_into(
                &data,
                &staging_dir,
                MAX_PLUGIN_ARCHIVE_BYTES,
                Some(&cancel),
            ) {
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err(e.for_people());
            }

            let inner = unwrap_single_subdir(&staging_dir);
            let final_dir = root.join(&entry.slug);
            let backup_dir = root.join(format!(".{}.prev.tmp", entry.slug));
            let _ = std::fs::remove_dir_all(&backup_dir);
            let had_prev = final_dir.exists();
            if had_prev && let Err(e) = std::fs::rename(&final_dir, &backup_dir) {
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err(e.to_string());
            }
            if let Err(e) = std::fs::rename(&inner, &final_dir) {
                if had_prev {
                    let _ = std::fs::rename(&backup_dir, &final_dir);
                }
                let _ = std::fs::remove_dir_all(&staging_dir);
                return Err(e.to_string());
            }
            let _ = std::fs::remove_dir_all(&backup_dir);
            let _ = std::fs::remove_dir_all(&staging_dir);

            patch_and_chmod_tree(&final_dir, &final_dir, &home_dir);
            let mcp_servers =
                read_mcp_plugins_from_dir(&entry.slug, &entry.display_name, &final_dir, &home_dir);

            Ok(Done::CatalogPluginInstalled {
                display_name: entry.display_name,
                mcp_servers,
            })
        });
        self.plugin_catalog.installing = Some((slug, job_id));
    }

    pub fn catalog_plugin_installed(&mut self, display_name: String, mcp_servers: Vec<McpPlugin>) {
        self.plugin_catalog.installing = None;
        self.plugin_catalog.invalidate();
        if mcp_servers.is_empty() {
            self.toast(
                trf("{name} skills installed.", &[("name", &display_name)]),
                false,
            );
            return;
        }
        let mut refresh_ids = Vec::new();
        for srv in mcp_servers {
            refresh_ids.push(srv.id.clone());
            if let Some(existing) = self
                .settings
                .plugins
                .mcp
                .iter_mut()
                .find(|p| p.id == srv.id)
            {
                *existing = srv;
            } else {
                self.settings.plugins.mcp.push(srv);
            }
        }
        self.settings_changed();
        for id in refresh_ids {
            self.act(
                "plugins_refresh",
                json!({ "id": id }),
                tr("Read the plugin's tools"),
            );
        }
        self.toast(
            trf(
                "{name} installed and added to MCP plugins.",
                &[("name", &display_name)],
            ),
            false,
        );
    }

    pub fn remove_catalog_plugin(&mut self, entry: &CatalogEntry) {
        let dir = plugins_root_dir().join(&entry.slug);
        let home_dir = resolve_home_dir();
        let servers = read_mcp_plugins_from_dir(&entry.slug, &entry.display_name, &dir, &home_dir);
        let _ = std::fs::remove_dir_all(&dir);
        self.plugin_catalog.invalidate();
        for srv in servers {
            self.act(
                "plugins_remove",
                json!({ "id": srv.id }),
                tr("Remove a plugin"),
            );
        }
        let fallback_id = normalize_mcp_id(&entry.slug);
        if self.settings.plugins.mcp.iter().any(|p| p.id == fallback_id) {
            self.act(
                "plugins_remove",
                json!({ "id": fallback_id }),
                tr("Remove a plugin"),
            );
        }
        self.toast(
            trf("{name} removed.", &[("name", &entry.display_name)]),
            false,
        );
    }

    fn catalog_plugin_progress(&self, slug: &str) -> Option<(Option<f32>, String)> {
        let (active_slug, job_id) = self.plugin_catalog.installing.as_ref()?;
        if active_slug != slug {
            return None;
        }
        let job = self.jobs.running().find(|j| j.id == *job_id)?;
        Some(
            job.progress()
                .map(|p| (p.fraction, p.message))
                .unwrap_or((None, tr("Starting…"))),
        )
    }
}

pub fn section(app: &mut CraftApp, ui: &mut Ui) {
    if !crate::android_bridge::is_android() {
        return;
    }
    if let Some((_, job_id)) = app.plugin_catalog.installing
        && !app.jobs.running().any(|j| j.id == job_id)
    {
        app.plugin_catalog.installing = None;
        app.plugin_catalog.invalidate();
    }
    if app.plugin_catalog.refreshing && !app.jobs.busy() {
        app.plugin_catalog.refreshing = false;
    }

    let t = Tokens::get(ui.ctx());
    ui.add_space(theme::space::LG);
    ui.horizontal_wrapped(|ui| {
        widgets::caption(ui, "Plugin catalog (Android ARM64)");
        if app.plugin_catalog.refreshing {
            ui.add(crate::widgets::Spinner::new().size(theme::icon::SM).color(t.accent));
        } else if icons::button(
            ui,
            "refresh-cw",
            theme::ControlSize::Small,
            false,
            "Refresh plugin catalog",
        )
        .clicked()
        {
            app.refresh_plugin_catalog();
        }
    });
    ui.add_space(theme::space::XXS);
    ui.add(
        egui::Label::new(
            RichText::new(tr(
                "Verified ARM64 MCP servers and agent skills from Yhoanes/antigravity-android-plugins. Installed plugins are SHA-256 checked and registered automatically.",
            ))
            .color(t.text_faint)
            .size(theme::CAPTION),
        )
        .wrap(),
    );
    ui.add_space(theme::space::XS);

    let search_w = ui.available_width().min(340.0);
    let search_resp = ui.add(
        widgets::field(ui, &mut app.plugin_catalog.filter, "Filter catalog…")
            .desired_width(search_w),
    );
    widgets::named(search_resp, "Filter catalog");
    ui.add_space(theme::space::SM);

    let query = app.plugin_catalog.filter.trim().to_ascii_lowercase();
    let installed = app.plugin_catalog.installed_slugs().clone();
    let entries: Vec<CatalogEntry> = app
        .plugin_catalog
        .entries
        .iter()
        .filter(|e| {
            query.is_empty()
                || e.display_name.to_ascii_lowercase().contains(&query)
                || e.slug.to_ascii_lowercase().contains(&query)
                || e.description.to_ascii_lowercase().contains(&query)
        })
        .cloned()
        .collect();

    if entries.is_empty() {
        ui.add(
            egui::Label::new(RichText::new(tr("No catalog plugins match your filter.")).color(t.text_faint))
                .wrap(),
        );
        return;
    }

    let any_installing = app.plugin_catalog.installing.is_some();
    let mut install_req: Option<CatalogEntry> = None;
    let mut remove_req: Option<CatalogEntry> = None;

    for entry in entries {
        let is_installed = installed.contains(&entry.slug);
        let progress = app.catalog_plugin_progress(&entry.slug);

        widgets::panel(&t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                icons::show(
                    ui,
                    "puzzle",
                    theme::icon::MD,
                    if is_installed { t.accent_ink } else { t.text_dim },
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(&entry.display_name).font(theme::semibold(theme::BODY)),
                    )
                    .wrap(),
                );
                ui.label(
                    RichText::new(format!("v{}", entry.version))
                        .font(theme::mono(theme::CAPTION))
                        .color(t.text_faint),
                );
                if entry.android_native {
                    widgets::status_chip(ui, "ARM64", t.accent_ink, t.accent_soft);
                }
                if is_installed {
                    widgets::status_chip(ui, &tr("Installed"), t.success, t.raised);
                }
            });
            if !entry.description.is_empty() {
                ui.add_space(theme::space::XXS);
                ui.add(
                    egui::Label::new(
                        RichText::new(&entry.description)
                            .color(t.text_dim)
                            .size(theme::SMALL),
                    )
                    .wrap(),
                );
            }
            ui.add_space(theme::space::SM);
            if let Some((frac, msg)) = progress {
                crate::engine_ui::progress_bar(ui, frac, &msg);
            } else {
                ui.horizontal_wrapped(|ui| {
                    if !is_installed {
                        if widgets::primary_icon(ui, Some("download"), "Install", !any_installing)
                            .clicked()
                        {
                            install_req = Some(entry.clone());
                        }
                    } else {
                        let reinstall = ui.add(
                            widgets::Button::new(widgets::ButtonKind::Secondary, "Update")
                                .icon(Some("refresh-cw"))
                                .enabled(!any_installing),
                        );
                        if reinstall.clicked() {
                            install_req = Some(entry.clone());
                        }
                        if widgets::secondary(ui, Some("trash-2"), "Remove").clicked() {
                            remove_req = Some(entry.clone());
                        }
                    }
                });
            }
        });
        ui.add_space(theme::space::SM);
    }

    if let Some(entry) = install_req {
        app.install_catalog_plugin(entry);
    }
    if let Some(entry) = remove_req {
        app.remove_catalog_plugin(&entry);
    }
}
