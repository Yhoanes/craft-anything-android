//! Host bridge for Android NativeActivity: file, folder and installed-APK pickers, clipboard,
//! external URLs, soft-keyboard (IME) control, native APK OTA updates, and background WakeLock
//! survivability. Safe Rust only (`unsafe_code = "forbid"`).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Snapshot of Android's native `AppUpdateManager` OTA state (`Yhoanes/craft-anything-android`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidOtaState {
    #[serde(rename = "type", default)]
    pub state_type: String,
    #[serde(rename = "installedVersion", default)]
    pub installed_version: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub progress: Option<i32>,
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(rename = "htmlUrl", default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
}

impl AndroidOtaState {
    pub fn is_checking(&self) -> bool {
        self.state_type == "checking for updates"
    }

    pub fn is_downloading(&self) -> bool {
        self.state_type == "downloading" || self.state_type == "available for download"
    }

    pub fn is_ready(&self) -> bool {
        self.state_type == "ready" && self.version.as_deref().is_some_and(|v| !v.is_empty())
    }
}

/// Host services implemented by the Android runner crate via JNI.
pub trait AndroidHostBridge: Send + Sync + 'static {
    /// Pick a single file (`allow_installed_apk`: also offer installed apps on this device).
    fn pick_file(&self, title: &str, allow_installed_apk: bool) -> Option<PathBuf>;
    /// Pick multiple files (pictures or videos).
    fn pick_files(&self, title: &str, extensions: &[&str]) -> Vec<PathBuf>;
    /// Pick a directory.
    fn pick_folder(&self, title: &str) -> Option<PathBuf>;
    /// Choose a destination path for saving a file.
    fn save_file(&self, title: &str, suggested_name: &str, extensions: &[&str]) -> Option<PathBuf>;
    /// Read plain text from Android's ClipboardManager.
    fn get_clipboard_text(&self) -> Option<String>;
    /// Copy plain text to Android's ClipboardManager.
    fn set_clipboard_text(&self, text: &str);
    /// Open an http/https URL in Android's browser (or in-app Preview WebView for loopback URLs).
    fn open_url(&self, url: &str);
    /// Open or export a project folder on Android.
    fn open_folder(&self, _path: &Path) {}
    /// Show or hide Android's soft keyboard (IME).
    fn set_ime_visible(&self, visible: bool);
    /// Toggle Android's soft keyboard (IME).
    fn toggle_ime(&self);
    /// Current top (status bar / cutout) and bottom (gesture bar / IME keyboard) insets in physical pixels.
    fn safe_insets_px(&self) -> (f32, f32) {
        (0.0, 0.0)
    }
    /// Non-blocking snapshot of Android's native APK OTA updater state.
    fn ota_state(&self) -> Option<AndroidOtaState> {
        None
    }
    /// Trigger a manual check against `Yhoanes/craft-anything-android` GitHub Releases.
    fn ota_check(&self) {}
    /// Install a downloaded & signature-verified OTA APK via Shizuku `rish` or `PackageInstaller`.
    fn ota_install(&self) {}
    /// Acquire or release Android's ForegroundService + WakeLock while long downloads or AI builds run.
    fn set_background_active(&self, _active: bool, _label: &str) {}
    /// Check whether an Android package (e.g. `org.godotengine.editor.v4`) is installed on this tablet.
    fn is_package_installed(&self, _package_name: &str) -> bool {
        false
    }
    /// Launch an installed Android app (optionally passing a project directory) or install a verified `.apk`.
    fn install_or_open_apk(&self, _apk_path: Option<&Path>, _package_name: Option<&str>, _project_dir: Option<&Path>) {}
}

static BRIDGE: OnceLock<Arc<dyn AndroidHostBridge>> = OnceLock::new();

#[cfg(test)]
std::thread_local! {
    static TEST_BRIDGE: std::cell::RefCell<Option<Arc<dyn AndroidHostBridge>>> = const { std::cell::RefCell::new(None) };
}

pub fn set_bridge(bridge: Arc<dyn AndroidHostBridge>) {
    let _ = BRIDGE.set(bridge);
}

pub fn bridge() -> Option<Arc<dyn AndroidHostBridge>> {
    #[cfg(test)]
    if let Some(b) = TEST_BRIDGE.with(|slot| slot.borrow().clone()) {
        return Some(b);
    }
    BRIDGE.get().cloned()
}

pub fn is_android() -> bool {
    cfg!(target_os = "android") || bridge().is_some()
}

#[cfg(test)]
pub fn with_test_bridge<R>(mock: Arc<dyn AndroidHostBridge>, f: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_BRIDGE.with(|slot| *slot.borrow_mut() = None);
        }
    }
    TEST_BRIDGE.with(|slot| *slot.borrow_mut() = Some(mock));
    let _reset = Reset;
    f()
}
