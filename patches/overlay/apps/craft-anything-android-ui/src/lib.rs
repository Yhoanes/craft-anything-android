//! Official Craft Anything native Android GPU application (`crates/ui-egui` + `eframe` + `wgpu`).
//!
//! Runs the exact upstream `CraftApp` in-process on Android ARM64 via `NativeActivity`, bridging
//! file/folder/installed-APK dialogs, soft keyboard (IME), clipboard and browser intents through a
//! lock-free/condvar JSON command channel to `CraftNativeActivity`.

use jni_sys::{JNIEnv, jbyte, jbyteArray, jclass, jint, jlong, jsize};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::time::Duration;

static INSET_TOP_PX: AtomicU32 = AtomicU32::new(0);
static INSET_BOTTOM_PX: AtomicU32 = AtomicU32::new(0);
static OTA_STATE: OnceLock<Mutex<Option<craft_anything_ui_egui::android_bridge::AndroidOtaState>>> =
    OnceLock::new();
static PKG_CACHE: OnceLock<Mutex<HashMap<String, (std::time::Instant, bool)>>> = OnceLock::new();

fn ota_state_slot() -> &'static Mutex<Option<craft_anything_ui_egui::android_bridge::AndroidOtaState>> {
    OTA_STATE.get_or_init(|| Mutex::new(None))
}

fn pkg_cache_slot() -> &'static Mutex<HashMap<String, (std::time::Instant, bool)>> {
    PKG_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

struct BridgeState {
    queue: VecDeque<String>,
    pending: HashMap<u64, mpsc::Sender<Value>>,
    ime_visible: bool,
}

static STATE: OnceLock<(Mutex<BridgeState>, Condvar)> = OnceLock::new();
static NEXT_REQ_ID: AtomicU64 = AtomicU64::new(1);
static INPUT_QUEUE: OnceLock<Mutex<Vec<egui::Event>>> = OnceLock::new();
static EGUI_CTX: OnceLock<Mutex<Option<egui::Context>>> = OnceLock::new();

fn bridge_state() -> &'static (Mutex<BridgeState>, Condvar) {
    STATE.get_or_init(|| {
        (
            Mutex::new(BridgeState {
                queue: VecDeque::new(),
                pending: HashMap::new(),
                ime_visible: false,
            }),
            Condvar::new(),
        )
    })
}

fn input_queue() -> &'static Mutex<Vec<egui::Event>> {
    INPUT_QUEUE.get_or_init(|| Mutex::new(Vec::new()))
}

fn egui_ctx_slot() -> &'static Mutex<Option<egui::Context>> {
    EGUI_CTX.get_or_init(|| Mutex::new(None))
}

fn request_repaint() {
    if let Ok(guard) = egui_ctx_slot().lock()
        && let Some(ctx) = guard.as_ref()
    {
        ctx.request_repaint();
    }
}

fn enqueue_fire_and_forget(mut payload: Value) {
    payload["id"] = json!(0);
    let (lock, cvar) = bridge_state();
    if let Ok(mut st) = lock.lock() {
        st.queue.push_back(payload.to_string());
        cvar.notify_one();
    }
}

#[allow(dead_code)]
fn call_host_sync(mut payload: Value, timeout: Duration) -> Option<Value> {
    let id = NEXT_REQ_ID.fetch_add(1, Ordering::SeqCst);
    payload["id"] = json!(id);
    let (tx, rx) = mpsc::channel();
    {
        let (lock, cvar) = bridge_state();
        let mut st = lock.lock().ok()?;
        st.pending.insert(id, tx);
        st.queue.push_back(payload.to_string());
        cvar.notify_one();
    }
    match rx.recv_timeout(timeout) {
        Ok(v) => Some(v),
        Err(_) => {
            if let Ok(mut st) = bridge_state().0.lock() {
                st.pending.remove(&id);
            }
            None
        }
    }
}

fn wait_next_command_bytes() -> Vec<u8> {
    let (lock, cvar) = bridge_state();
    let Ok(mut st) = lock.lock() else {
        return Vec::new();
    };
    loop {
        if let Some(cmd) = st.queue.pop_front() {
            return cmd.into_bytes();
        }
        match cvar.wait(st) {
            Ok(guard) => st = guard,
            Err(poisoned) => st = poisoned.into_inner(),
        }
    }
}

fn deliver_result_bytes(req_id: u64, bytes: &[u8]) {
    let val: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
    if req_id != 0
        && let Ok(mut st) = bridge_state().0.lock()
        && let Some(tx) = st.pending.remove(&req_id)
    {
        let _ = tx.send(val);
    }
    request_repaint();
}

fn push_key_tap(out: &mut Vec<egui::Event>, key: egui::Key) {
    out.push(egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    out.push(egui::Event::Key {
        key,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
}

fn push_input_event_bytes(kind: i32, bytes: &[u8]) {
    let text = String::from_utf8_lossy(bytes).into_owned();
    if let Ok(mut q) = input_queue().lock() {
        match kind {
            // 1: Soft keyboard commitText (supports Unicode, accents, swipe words, newlines)
            1 => {
                let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                let mut first = true;
                for part in normalized.split('\n') {
                    if !first {
                        push_key_tap(&mut q, egui::Key::Enter);
                    }
                    first = false;
                    let clean: String = part.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        q.push(egui::Event::Text(clean));
                    }
                }
            }
            // 2: Backspace
            2 => push_key_tap(&mut q, egui::Key::Backspace),
            // 3: Enter / Action Done / Go
            3 => push_key_tap(&mut q, egui::Key::Enter),
            // 4: Explicit Paste string
            4 => {
                if !text.is_empty() {
                    q.push(egui::Event::Paste(text));
                }
            }
            // 5: Escape / Android Back
            5 => push_key_tap(&mut q, egui::Key::Escape),
            // 6: Tab
            6 => push_key_tap(&mut q, egui::Key::Tab),
            // 7: Forward Delete
            7 => push_key_tap(&mut q, egui::Key::Delete),
            // 8: WindowInsets update ("topPx,bottomPx")
            8 => {
                if let Some((t_str, b_str)) = text.trim().split_once(',') {
                    if let Ok(tp) = t_str.trim().parse::<u32>() {
                        INSET_TOP_PX.store(tp, Ordering::Relaxed);
                    }
                    if let Ok(bp) = b_str.trim().parse::<u32>() {
                        INSET_BOTTOM_PX.store(bp, Ordering::Relaxed);
                    }
                }
            }
            // 9: Native Android OTA updater state JSON snapshot
            9 => {
                if let Ok(parsed) = serde_json::from_slice::<
                    craft_anything_ui_egui::android_bridge::AndroidOtaState,
                >(bytes)
                    && let Ok(mut slot) = ota_state_slot().lock()
                {
                    *slot = Some(parsed);
                }
            }
            _ => {}
        }
    }
    request_repaint();
}

#[cfg(target_os = "android")]
struct JniHostBridge;

#[cfg(target_os = "android")]
impl craft_anything_ui_egui::android_bridge::AndroidHostBridge for JniHostBridge {
    fn pick_file(&self, title: &str, allow_installed_apk: bool) -> Option<PathBuf> {
        let res = call_host_sync(
            json!({
                "op": "pick_file",
                "title": title,
                "allow_installed_apk": allow_installed_apk,
            }),
            Duration::from_secs(600),
        )?;
        res.get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    }

    fn pick_files(&self, title: &str, extensions: &[&str]) -> Vec<PathBuf> {
        let Some(res) = call_host_sync(
            json!({
                "op": "pick_files",
                "title": title,
                "extensions": extensions,
            }),
            Duration::from_secs(600),
        ) else {
            return Vec::new();
        };
        res.get("paths")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn pick_folder(&self, title: &str) -> Option<PathBuf> {
        let res = call_host_sync(
            json!({
                "op": "pick_folder",
                "title": title,
            }),
            Duration::from_secs(600),
        )?;
        res.get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    }

    fn save_file(&self, title: &str, suggested_name: &str, extensions: &[&str]) -> Option<PathBuf> {
        let res = call_host_sync(
            json!({
                "op": "save_file",
                "title": title,
                "suggested_name": suggested_name,
                "extensions": extensions,
            }),
            Duration::from_secs(600),
        )?;
        res.get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    }

    fn get_clipboard_text(&self) -> Option<String> {
        let res = call_host_sync(json!({ "op": "get_clipboard" }), Duration::from_secs(5))?;
        res.get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    fn set_clipboard_text(&self, text: &str) {
        enqueue_fire_and_forget(json!({
            "op": "set_clipboard",
            "text": text,
        }));
    }

    fn open_url(&self, url: &str) {
        enqueue_fire_and_forget(json!({
            "op": "open_url",
            "url": url,
        }));
    }

    fn open_folder(&self, path: &std::path::Path) {
        enqueue_fire_and_forget(json!({
            "op": "open_folder",
            "path": path.display().to_string(),
        }));
    }

    fn set_ime_visible(&self, visible: bool) {
        if let Ok(mut st) = bridge_state().0.lock() {
            st.ime_visible = visible;
        }
        enqueue_fire_and_forget(json!({
            "op": "set_ime",
            "visible": visible,
        }));
    }

    fn toggle_ime(&self) {
        let next = if let Ok(mut st) = bridge_state().0.lock() {
            st.ime_visible = !st.ime_visible;
            st.ime_visible
        } else {
            true
        };
        enqueue_fire_and_forget(json!({
            "op": "set_ime",
            "visible": next,
        }));
    }

    fn safe_insets_px(&self) -> (f32, f32) {
        (
            INSET_TOP_PX.load(Ordering::Relaxed) as f32,
            INSET_BOTTOM_PX.load(Ordering::Relaxed) as f32,
        )
    }

    fn ota_state(&self) -> Option<craft_anything_ui_egui::android_bridge::AndroidOtaState> {
        ota_state_slot().lock().ok().and_then(|g| g.clone())
    }

    fn ota_check(&self) {
        enqueue_fire_and_forget(json!({ "op": "ota_check" }));
    }

    fn ota_install(&self) {
        enqueue_fire_and_forget(json!({ "op": "ota_install" }));
    }

    fn set_background_active(&self, active: bool, label: &str) {
        enqueue_fire_and_forget(json!({
            "op": "set_bg_work",
            "active": active,
            "label": label,
        }));
    }

    fn is_package_installed(&self, package_name: &str) -> bool {
        let now = std::time::Instant::now();
        if let Ok(cache) = pkg_cache_slot().lock()
            && let Some((checked_at, installed)) = cache.get(package_name)
            && now.duration_since(*checked_at) < Duration::from_secs(4)
        {
            return *installed;
        }
        let installed = call_host_sync(
            json!({
                "op": "is_pkg_installed",
                "package": package_name,
            }),
            Duration::from_millis(800),
        )
        .and_then(|v| v.get("installed").and_then(Value::as_bool))
        .unwrap_or(false);
        if let Ok(mut cache) = pkg_cache_slot().lock() {
            cache.insert(package_name.to_string(), (now, installed));
        }
        installed
    }

    fn install_or_open_apk(
        &self,
        apk_path: Option<&std::path::Path>,
        package_name: Option<&str>,
        project_dir: Option<&std::path::Path>,
    ) {
        if let Ok(mut cache) = pkg_cache_slot().lock() {
            cache.clear();
        }
        enqueue_fire_and_forget(json!({
            "op": "install_or_open_apk",
            "apk_path": apk_path.map(|p| p.display().to_string()),
            "package": package_name,
            "project_dir": project_dir.map(|p| p.display().to_string()),
        }));
    }
}

#[cfg(target_os = "android")]
struct AndroidCraftWrapper {
    inner: craft_anything_ui_egui::CraftApp,
    last_wants_kb: bool,
    last_bg_work: Option<String>,
}

#[cfg(target_os = "android")]
impl eframe::App for AndroidCraftWrapper {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.inner.logic(ctx, frame);
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if let Ok(mut q) = input_queue().lock()
            && !q.is_empty()
        {
            raw_input.events.append(&mut *q);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.inner.ui(ui, frame);

        let wants_kb = ui.ctx().text_edit_focused();
        let tapped_focused_editor = wants_kb && ui.ctx().input(|i| i.pointer.any_released());
        if wants_kb != self.last_wants_kb || tapped_focused_editor {
            self.last_wants_kb = wants_kb;
            if let Ok(mut st) = bridge_state().0.lock() {
                st.ime_visible = wants_kb;
            }
            enqueue_fire_and_forget(json!({
                "op": "set_ime",
                "visible": wants_kb,
            }));
        }

        let mut copied = Vec::new();
        let mut urls = Vec::new();
        ui.ctx().output_mut(|o| {
            for cmd in &o.commands {
                match cmd {
                    egui::OutputCommand::CopyText(t) => copied.push(t.clone()),
                    egui::OutputCommand::OpenUrl(u) => urls.push(u.url.clone()),
                    _ => {}
                }
            }
        });
        for t in copied {
            enqueue_fire_and_forget(json!({ "op": "set_clipboard", "text": t }));
        }
        for u in urls {
            enqueue_fire_and_forget(json!({ "op": "open_url", "url": u }));
        }

        let bg_work = self.inner.active_background_work_label();
        if bg_work != self.last_bg_work {
            let active = bg_work.is_some();
            let label = bg_work.clone().unwrap_or_default();
            self.last_bg_work = bg_work;
            enqueue_fire_and_forget(json!({
                "op": "set_bg_work",
                "active": active,
                "label": label,
            }));
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.inner.save(storage);
    }

    fn on_exit(&mut self) {
        self.inner.on_exit();
    }

    fn auto_save_interval(&self) -> Duration {
        self.inner.auto_save_interval()
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        self.inner.clear_color(visuals)
    }

    fn persist_egui_memory(&self) -> bool {
        self.inner.persist_egui_memory()
    }
}

#[cfg(target_os = "android")]
fn seed_android_ai_defaults(hub: &craft_anything_ai::AiHub) {
    use craft_anything_ai::BackendKind;
    use craft_anything_ai::cloud_oauth::{
        FREE_DEFAULT_MODEL, free_models_backend, is_free_gateway, should_migrate_free_model,
    };

    // Purge legacy local CLI coding agent entries (`AgentCli` without ssh_host) so stale broken
    // CLI configs from earlier Android builds never reappear.
    let stale_clis: Vec<String> = hub
        .backends()
        .into_iter()
        .filter(|b| {
            b.kind == BackendKind::AgentCli
                && b.ssh_host.as_deref().is_none_or(|h| h.trim().is_empty())
        })
        .map(|b| b.name)
        .collect();
    for name in stale_clis {
        let _ = hub.remove_backend(&name);
    }

    // Automatically migrate any saved Free Models backend off retired/key-capped default models
    // (such as `upstage/solar-mini-4-5-free`) onto `FREE_DEFAULT_MODEL` (`kilo-auto/free`).
    for b in hub.backends() {
        if b.base_url.as_deref().is_some_and(is_free_gateway)
            && should_migrate_free_model(&b.model)
        {
            let _ = hub.set_model(&b.name, FREE_DEFAULT_MODEL);
        }
    }

    // Ensure built-in zero-login Free Models is configured out of the box whenever no enabled
    // backend exists yet.
    let current = hub.backends();
    let has_enabled = current.iter().any(|b| b.enabled);
    let has_free = current
        .iter()
        .any(|b| b.base_url.as_deref().is_some_and(is_free_gateway));
    if !has_enabled && !has_free {
        let _ = hub.add_backend(free_models_backend(), None);
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: winit::platform::android::activity::AndroidApp) {
    use craft_anything_ai::AiHub;
    use craft_anything_engine::{Engine, Session, Settings};
    use craft_anything_ui_egui::CraftApp;

    craft_anything_ui_egui::android_bridge::set_bridge(Arc::new(JniHostBridge));

    // NativeActivity starts with current_dir() == "/" (read-only root). Move into a clean,
    // writable workspace directory so CLI coding agents and model discovery never probe "/".
    let initial_cwd = std::env::var_os("CRAFT_WORKSPACE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join("projects"))
        });
    if let Some(dir) = initial_cwd {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::env::set_current_dir(&dir);
    }

    let config = craft_anything_engine::settings::config_dir();
    let settings = Settings::load();
    let mut session = Session::new(settings);
    let plugins = craft_anything_engine::plugins::install(&mut session);
    let mut layer_tools = craft_anything_ai::tools();
    layer_tools.extend(craft_anything_setup::tools::specs());
    let engine = Engine::shared_with(session, layer_tools, plugins);
    let hub = Arc::new(AiHub::new(engine.clone()));
    let _ = hub.ensure_session_id();
    seed_android_ai_defaults(&hub);

    let startup_config = config.clone();
    let _ = std::thread::Builder::new()
        .name("unfinished-sessions".into())
        .spawn(move || {
            let _ = craft_anything_ai::cli_agents::unfinished::sweep_at_startup(
                &startup_config,
                &craft_anything_ai::cli_agents::adapters::AgentAdapters::built_in(),
            );
        });

    let open_initial = std::env::var("CRAFT_INITIAL_OPEN_PATH")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);

    let viewport = eframe::egui::ViewportBuilder::default()
        .with_title("Craft Anything")
        .with_app_id("ai.storyteller.craft-anything")
        .with_decorations(false);

    let persistence_path = Some(config.join("app.ron"));
    let mut options = eframe::NativeOptions {
        viewport,
        persistence_path,
        android_app: Some(app),
        ..Default::default()
    };

    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.flags = eframe::wgpu::InstanceFlags::from_build_config()
            .difference(eframe::wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL)
            .with_env();
        let base = Arc::clone(&setup.device_descriptor);
        setup.device_descriptor = Arc::new(move |adapter| {
            let mut descriptor = base(adapter);
            let limits = &mut descriptor.required_limits;
            limits.max_texture_dimension_2d = limits
                .max_texture_dimension_2d
                .max(adapter.limits().max_texture_dimension_2d);
            descriptor
        });
    }

    let result = eframe::run_native(
        "Craft Anything",
        options,
        Box::new(move |cc| {
            if let Ok(mut slot) = egui_ctx_slot().lock() {
                *slot = Some(cc.egui_ctx.clone());
            }
            let mut craft_app = CraftApp::new(engine, hub.clone());
            CraftApp::setup_context(&cc.egui_ctx);
            craft_app.load_prefs(cc.storage);
            // If no active chat backend is selected (or prefs pointed to a removed CLI agent),
            // default immediately to the first enabled backend (e.g. "Free Models").
            let configured = hub.backends();
            let valid_current = craft_app
                .state
                .backend
                .as_deref()
                .is_some_and(|cur| configured.iter().any(|b| b.enabled && b.name == cur));
            if !valid_current
                && let Some(first_on) = configured.iter().find(|b| b.enabled)
            {
                craft_app.choose_backend(Some(first_on.name.clone()));
            }
            if let Some(path) = open_initial
                && path.exists()
            {
                craft_app.open_path(path);
            }
            Ok(Box::new(AndroidCraftWrapper {
                inner: craft_app,
                last_wants_kb: false,
                last_bg_work: None,
            }))
        }),
    );

    if let Err(err) = result {
        eprintln!("Craft Anything eframe::run_native exited with error: {err}");
    }
    if let Ok(mut slot) = egui_ctx_slot().lock() {
        *slot = None;
    }
}

// ---------------- JNI C-ABI Helpers (com.ca.ide & com.ca.dev) ----------------

unsafe fn read_jbyte_array(env: *mut JNIEnv, arr: jbyteArray) -> Vec<u8> {
    if env.is_null() || arr.is_null() {
        return Vec::new();
    }
    let fns = unsafe { *env };
    if fns.is_null() {
        return Vec::new();
    }
    let len = unsafe { ((*fns).v1_1.GetArrayLength)(env, arr) };
    if len <= 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; len as usize];
    unsafe {
        ((*fns).v1_1.GetByteArrayRegion)(env, arr, 0, len, buf.as_mut_ptr() as *mut jbyte);
    }
    buf
}

unsafe fn make_jbyte_array(env: *mut JNIEnv, data: &[u8]) -> jbyteArray {
    if env.is_null() {
        return std::ptr::null_mut();
    }
    let fns = unsafe { *env };
    if fns.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(len) = jsize::try_from(data.len()) else {
        return std::ptr::null_mut();
    };
    let arr = unsafe { ((*fns).v1_1.NewByteArray)(env, len) };
    if !arr.is_null() && len > 0 {
        unsafe {
            ((*fns).v1_1.SetByteArrayRegion)(env, arr, 0, len, data.as_ptr() as *const jbyte);
        }
    }
    arr
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_ca_ide_ui_CraftNativeActivity_nativeWaitNextCommand(
    env: *mut JNIEnv,
    _cls: jclass,
) -> jbyteArray {
    let bytes = wait_next_command_bytes();
    unsafe { make_jbyte_array(env, &bytes) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_ca_dev_ui_CraftNativeActivity_nativeWaitNextCommand(
    env: *mut JNIEnv,
    cls: jclass,
) -> jbyteArray {
    unsafe { Java_com_ca_ide_ui_CraftNativeActivity_nativeWaitNextCommand(env, cls) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_ca_ide_ui_CraftNativeActivity_nativeDeliverResult(
    env: *mut JNIEnv,
    _cls: jclass,
    req_id: jlong,
    payload: jbyteArray,
) {
    let bytes = unsafe { read_jbyte_array(env, payload) };
    deliver_result_bytes(req_id as u64, &bytes);
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_ca_dev_ui_CraftNativeActivity_nativeDeliverResult(
    env: *mut JNIEnv,
    cls: jclass,
    req_id: jlong,
    payload: jbyteArray,
) {
    unsafe { Java_com_ca_ide_ui_CraftNativeActivity_nativeDeliverResult(env, cls, req_id, payload) }
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_ca_ide_ui_CraftNativeActivity_nativePushInputEvent(
    env: *mut JNIEnv,
    _cls: jclass,
    kind: jint,
    utf8: jbyteArray,
) {
    let bytes = unsafe { read_jbyte_array(env, utf8) };
    push_input_event_bytes(kind, &bytes);
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_com_ca_dev_ui_CraftNativeActivity_nativePushInputEvent(
    env: *mut JNIEnv,
    cls: jclass,
    kind: jint,
    utf8: jbyteArray,
) {
    unsafe { Java_com_ca_ide_ui_CraftNativeActivity_nativePushInputEvent(env, cls, kind, utf8) }
}
