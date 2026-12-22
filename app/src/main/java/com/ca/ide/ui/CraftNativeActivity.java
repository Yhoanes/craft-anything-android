package com.ca.ide.ui;

import android.app.AlertDialog;
import android.app.Dialog;
import android.app.NativeActivity;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.Color;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.Looper;
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import android.text.Editable;
import android.text.InputType;
import android.text.TextWatcher;
import android.util.Log;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;
import android.webkit.WebChromeClient;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.ArrayAdapter;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ListView;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

import com.ca.ide.core.CoreEnvironment;
import com.ca.ide.core.CoreServerService;
import com.ca.ide.core.OpenUrlWatcher;
import com.ca.ide.core.WakeLockHolder;
import com.ca.ide.runtime.RuntimeManager;
import com.ca.ide.update.AppUpdateManager;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.zip.ZipEntry;
import java.util.zip.ZipOutputStream;

/**
 * Hosts the official upstream Craft Anything Rust/egui/wgpu desktop UI ({@code libcraft_anything_app.so})
 * directly via GPU ({@link NativeActivity}), bridging Android file/folder/installed-APK pickers,
 * Gboard/Unicode soft keyboard (IME), clipboard, and browser URLs.
 */
public class CraftNativeActivity extends NativeActivity {

    public static final String EXTRA_APPLY_OTA_UPDATE = "apply_ota_update";
    private static final String TAG = "CraftNativeActivity";
    private static final int REQ_PICK_FILE = 4101;
    private static final int REQ_PICK_FILES = 4102;
    private static final int REQ_PICK_FOLDER = 4103;
    private static final int REQ_SAVE_FILE = 4104;

    private static final AtomicBoolean BRIDGE_STARTED = new AtomicBoolean(false);
    private static volatile CraftNativeActivity currentActivity;

    static {
        System.loadLibrary("craft_anything_app");
    }

    public static native byte[] nativeWaitNextCommand();
    public static native void nativeDeliverResult(long reqId, byte[] payload);
    public static native void nativePushInputEvent(int kind, byte[] utf8);

    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private RuntimeManager runtimeManager;
    private OpenUrlWatcher openUrlWatcher;
    private ImeCaptureView imeView;
    private volatile long activeDialogReqId = 0;
    private volatile String pendingSaveSuggestedName = "output.dat";
    private volatile boolean bgWorkActive = false;
    private volatile String bgWorkLabel = "";
    private final WakeLockHolder inProcessWakeLock = new WakeLockHolder();
    private final Runnable startBgServiceDebounced = new Runnable() {
        @Override
        public void run() {
            if (!bgWorkActive) {
                return;
            }
            try {
                CoreServerService.markActive();
                Intent svc = new Intent(CraftNativeActivity.this, CoreServerService.class);
                svc.putExtra(CoreServerService.EXTRA_KEEP_ALIVE_ONLY, true);
                svc.putExtra(CoreServerService.EXTRA_WORK_LABEL, bgWorkLabel);
                // Use ordinary startService() while the app process is alive instead of
                // startForegroundService(): CoreServerService still promotes itself via
                // Service.startForeground() in onCreate(), while completely eliminating
                // ActivityThread's 5s ForegroundServiceDidNotStartInTimeException kill timer.
                startService(svc);
            } catch (Throwable t) {
                Log.w(TAG, "Debounced CoreServerService start skipped safely: " + t.getMessage());
            }
        }
    };

    public static CraftNativeActivity getActiveActivity() {
        return currentActivity;
    }

    public static void pushOtaStateJson(String json) {
        if (json == null || json.isEmpty()) {
            return;
        }
        try {
            nativePushInputEvent(9, json.getBytes(StandardCharsets.UTF_8));
        } catch (Throwable ignored) {
        }
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        runtimeManager = new RuntimeManager(this);
        try {
            runtimeManager.writeNetworkConfig();
            runtimeManager.startNetworkMonitor();
        } catch (Throwable ignored) {
        }
        AndroidCdpBridge cdpBridge = AndroidCdpBridge.ensureStarted(this);
        try {
            android.system.Os.setenv("CRAFT_ANDROID_WEBVIEW_CTL_PORT",
                    String.valueOf(cdpBridge.getControlPort()), true);
        } catch (Throwable ignored) {
        }
        CoreEnvironment.exportToCurrentProcess(runtimeManager);
        currentActivity = this;
        openUrlWatcher = new OpenUrlWatcher(this);
        openUrlWatcher.start();
        ensureBridgeLoopStarted();
        AppUpdateManager.getInstance(this).onNativeActivityAttached(this);
        if (getIntent() != null && getIntent().getBooleanExtra(EXTRA_APPLY_OTA_UPDATE, false)) {
            AppUpdateManager.getInstance(this).applyUpdate();
        }

        Window window = getWindow();
        if (window != null) {
            window.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS);
            window.setStatusBarColor(0xFF101014);
            window.setNavigationBarColor(0xFF121316);
            if (Build.VERSION.SDK_INT >= 26) {
                View decor = window.getDecorView();
                int vis = decor.getSystemUiVisibility();
                vis &= ~View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR;
                vis &= ~View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
                decor.setSystemUiVisibility(vis);
            }
        }

        super.onCreate(savedInstanceState);

        imeView = new ImeCaptureView(this);
        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(1, 1, Gravity.TOP | Gravity.LEFT);
        addContentView(imeView, lp);
        installWindowInsetsBridge();
    }

    private volatile int lastPushedTopPx = -1;
    private volatile int lastPushedBotPx = -1;
    private volatile int fallbackStatusTopPx = 0;
    private volatile int fallbackNavBotPx = 0;
    private volatile int lastSysTopPx = 0;
    private volatile int lastSysBotPx = 0;
    private volatile int lastCutoutTopPx = 0;

    private int computeNavigationBarBottomOcclusionPx() {
        try {
            WindowManager wm = (WindowManager) getSystemService(Context.WINDOW_SERVICE);
            if (wm != null && wm.getDefaultDisplay() != null) {
                android.util.DisplayMetrics real = new android.util.DisplayMetrics();
                android.util.DisplayMetrics usable = new android.util.DisplayMetrics();
                wm.getDefaultDisplay().getRealMetrics(real);
                wm.getDefaultDisplay().getMetrics(usable);
                int diffH = real.heightPixels - usable.heightPixels;
                // Subtract status bar when usable.heightPixels excludes both status & bottom nav bar,
                // or clamp to fallbackNavBotPx so 3-button nav (48dp) and gesture pill (15-24dp) stay exact.
                if (diffH > 0) {
                    if (fallbackNavBotPx > 0 && diffH >= fallbackNavBotPx) {
                        return fallbackNavBotPx;
                    }
                    return diffH;
                }
                // In landscape on phones where 3-button nav moves to the right side, diffH == 0.
                if (real.widthPixels > usable.widthPixels && diffH <= 0) {
                    return 0;
                }
            }
        } catch (Throwable ignored) {
        }
        return fallbackNavBotPx;
    }

    private void updateSysInsetsFromWindowInsets(android.view.WindowInsets insets) {
        if (insets == null) {
            return;
        }
        int sysTop = Math.max(insets.getSystemWindowInsetTop(), insets.getStableInsetTop());
        int sysBot = Math.max(insets.getSystemWindowInsetBottom(), insets.getStableInsetBottom());
        if (sysTop > 0) {
            lastSysTopPx = sysTop;
        }
        lastSysBotPx = sysBot;
        if (Build.VERSION.SDK_INT >= 28 && insets.getDisplayCutout() != null) {
            int cut = insets.getDisplayCutout().getSafeInsetTop();
            if (cut > 0) {
                lastCutoutTopPx = cut;
            }
        }
    }

    private void installWindowInsetsBridge() {
        int resId = getResources().getIdentifier("status_bar_height", "dimen", "android");
        if (resId > 0) {
            fallbackStatusTopPx = getResources().getDimensionPixelSize(resId);
        }
        if (fallbackStatusTopPx <= 0) {
            fallbackStatusTopPx = (int) (24 * getResources().getDisplayMetrics().density);
        }
        int navId = getResources().getIdentifier("navigation_bar_height", "dimen", "android");
        if (navId > 0) {
            fallbackNavBotPx = Math.min(getResources().getDimensionPixelSize(navId),
                    (int) (56 * getResources().getDisplayMetrics().density));
        }
        lastSysTopPx = fallbackStatusTopPx;
        lastSysBotPx = computeNavigationBarBottomOcclusionPx();
        pushWindowInsetsDedup(lastSysTopPx, lastSysBotPx);

        Window w = getWindow();
        if (w == null) {
            return;
        }
        if (Build.VERSION.SDK_INT >= 28) {
            WindowManager.LayoutParams attrs = w.getAttributes();
            attrs.layoutInDisplayCutoutMode =
                    WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            w.setAttributes(attrs);
        }
        final View decor = w.getDecorView();
        decor.setOnApplyWindowInsetsListener((v, insets) -> {
            updateSysInsetsFromWindowInsets(insets);
            recomputeAndPushInsets(decor);
            return v.onApplyWindowInsets(insets);
        });
        decor.getViewTreeObserver().addOnGlobalLayoutListener(() -> recomputeAndPushInsets(decor));
        decor.post(() -> {
            if (Build.VERSION.SDK_INT >= 23 && decor.getRootWindowInsets() != null) {
                updateSysInsetsFromWindowInsets(decor.getRootWindowInsets());
            }
            recomputeAndPushInsets(decor);
        });
    }

    private void recomputeAndPushInsets(View decor) {
        if (decor == null) {
            return;
        }
        if (Build.VERSION.SDK_INT >= 23 && decor.getRootWindowInsets() != null) {
            updateSysInsetsFromWindowInsets(decor.getRootWindowInsets());
        }
        android.graphics.Rect visible = new android.graphics.Rect();
        decor.getWindowVisibleDisplayFrame(visible);
        int decorH = decor.getHeight();
        // Never allow winit's NativeActivity fullscreen layout flags to wipe out status bar or
        // punch-hole camera cutout top safe area on phones/tablets.
        int top = Math.max(
                fallbackStatusTopPx,
                Math.max(lastCutoutTopPx, Math.max(lastSysTopPx, Math.max(0, visible.top))));
        int frameBot = (decorH > 0 && visible.bottom > 0 && visible.bottom <= decorH)
                ? (decorH - visible.bottom)
                : 0;
        int navOcc = computeNavigationBarBottomOcclusionPx();
        int bot = Math.max(navOcc, Math.max(lastSysBotPx, frameBot));
        if (decorH > 0) {
            bot = Math.min(bot, (int) (decorH * 0.62f));
        }
        pushWindowInsetsDedup(top, bot);
    }

    private void pushWindowInsetsDedup(int topPx, int bottomPx) {
        int t = Math.max(0, topPx);
        int b = Math.max(0, bottomPx);
        if (t == lastPushedTopPx && b == lastPushedBotPx) {
            return;
        }
        lastPushedTopPx = t;
        lastPushedBotPx = b;
        pushWindowInsets(t, b);
    }

    private static void pushWindowInsets(int topPx, int bottomPx) {
        String payload = Math.max(0, topPx) + "," + Math.max(0, bottomPx);
        nativePushInputEvent(8, payload.getBytes(StandardCharsets.UTF_8));
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        if (intent != null && intent.getBooleanExtra(EXTRA_APPLY_OTA_UPDATE, false)) {
            AppUpdateManager.getInstance(this).applyUpdate();
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        currentActivity = this;
        AndroidCdpBridge.ensureStarted(this);
        AppUpdateManager.getInstance(this).onNativeActivityResumed(this);
    }

    @Override
    protected void onDestroy() {
        if (openUrlWatcher != null) {
            openUrlWatcher.stop();
            openUrlWatcher = null;
        }
        setBackgroundKeepAlive(false, "");
        if (currentActivity == this) {
            currentActivity = null;
        }
        super.onDestroy();
    }

    @Override
    public void onBackPressed() {
        nativePushInputEvent(5, new byte[0]);
    }

    private static void ensureBridgeLoopStarted() {
        if (!BRIDGE_STARTED.compareAndSet(false, true)) {
            return;
        }
        Thread t = new Thread(() -> {
            while (true) {
                try {
                    byte[] raw = nativeWaitNextCommand();
                    if (raw == null || raw.length == 0) {
                        continue;
                    }
                    String jsonStr = new String(raw, StandardCharsets.UTF_8);
                    JSONObject cmd = new JSONObject(jsonStr);
                    long reqId = cmd.optLong("id", 0);
                    String op = cmd.optString("op", "");
                    CraftNativeActivity act = currentActivity;
                    if (act == null) {
                        if (reqId != 0) {
                            deliverJson(reqId, new JSONObject());
                        }
                        continue;
                    }
                    act.dispatchBridgeCommand(reqId, op, cmd);
                } catch (Throwable err) {
                    Log.e(TAG, "Bridge loop error", err);
                }
            }
        }, "craft-jni-bridge");
        t.setDaemon(true);
        t.start();
    }

    private static void deliverJson(long reqId, JSONObject obj) {
        byte[] bytes = obj.toString().getBytes(StandardCharsets.UTF_8);
        nativeDeliverResult(reqId, bytes);
    }

    private void dispatchBridgeCommand(final long reqId, final String op, final JSONObject cmd) {
        mainHandler.post(() -> {
            try {
                switch (op) {
                    case "set_ime":
                        handleSetIme(cmd.optBoolean("visible", false));
                        break;
                    case "set_clipboard":
                        handleSetClipboard(cmd.optString("text", ""));
                        break;
                    case "get_clipboard":
                        handleGetClipboard(reqId);
                        break;
                    case "open_url":
                        handleOpenUrl(cmd.optString("url", ""));
                        break;
                    case "open_folder":
                        handleOpenFolder(cmd.optString("path", ""));
                        break;
                    case "pick_file":
                        handlePickFile(reqId, cmd.optString("title", ""),
                                cmd.optBoolean("allow_installed_apk", false));
                        break;
                    case "pick_files":
                        handlePickFiles(reqId);
                        break;
                    case "pick_folder":
                        handlePickFolder(reqId, cmd.optString("title", ""));
                        break;
                    case "save_file":
                        handleSaveFile(reqId, cmd.optString("suggested_name", "report.md"));
                        break;
                    case "ota_check":
                        AppUpdateManager.getInstance(CraftNativeActivity.this).checkForUpdates(true);
                        break;
                    case "ota_install":
                        AppUpdateManager.getInstance(CraftNativeActivity.this).applyUpdate();
                        break;
                    case "set_bg_work":
                        setBackgroundKeepAlive(cmd.optBoolean("active", false), cmd.optString("label", ""));
                        break;
                    case "is_pkg_installed":
                        handleIsPkgInstalled(reqId, cmd.optString("package", ""));
                        break;
                    case "install_or_open_apk":
                        handleInstallOrOpenApk(
                                cmd.optString("apk_path", ""),
                                cmd.optString("package", ""),
                                cmd.optString("project_dir", ""));
                        break;
                    default:
                        if (reqId != 0) {
                            deliverJson(reqId, new JSONObject());
                        }
                        break;
                }
            } catch (Throwable t) {
                Log.e(TAG, "Command failed: " + op, t);
                if (reqId != 0) {
                    deliverJson(reqId, new JSONObject());
                }
            }
        });
    }

    private void setBackgroundKeepAlive(boolean active, String label) {
        try {
            bgWorkLabel = label != null ? label : "";
            if (active) {
                if (!bgWorkActive) {
                    bgWorkActive = true;
                    inProcessWakeLock.release();
                    inProcessWakeLock.acquire(this);
                    if (getWindow() != null) {
                        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
                    }
                    mainHandler.removeCallbacks(startBgServiceDebounced);
                    // Debounce 1.5s so short UI refreshes or quick OTA checks never spawn a Service.
                    mainHandler.postDelayed(startBgServiceDebounced, 1500L);
                } else {
                    // Already active: update notification label if service is already running.
                    CoreServerService.markActive();
                }
            } else if (bgWorkActive) {
                bgWorkActive = false;
                mainHandler.removeCallbacks(startBgServiceDebounced);
                inProcessWakeLock.release();
                if (getWindow() != null) {
                    getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
                }
                CoreServerService.requestGracefulStop();
            }
        } catch (Throwable t) {
            Log.w(TAG, "setBackgroundKeepAlive notice: " + t.getMessage());
        }
    }

    private void handleIsPkgInstalled(long reqId, String pkgName) throws Exception {
        JSONObject out = new JSONObject();
        boolean installed = false;
        if (pkgName != null && !pkgName.trim().isEmpty()) {
            try {
                getPackageManager().getPackageInfo(pkgName.trim(), 0);
                installed = true;
            } catch (PackageManager.NameNotFoundException ignored) {
                installed = false;
            }
        }
        out.put("installed", installed);
        deliverJson(reqId, out);
    }

    private void handleInstallOrOpenApk(String apkPath, String pkgName, String projectDir) {
        try {
            PackageManager pm = getPackageManager();
            if (pkgName != null && !pkgName.trim().isEmpty()) {
                Intent launch = pm.getLaunchIntentForPackage(pkgName.trim());
                if (launch != null) {
                    launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    if (projectDir != null && !projectDir.trim().isEmpty()) {
                        File projFile = new File(projectDir.trim(), "project.godot");
                        if (projFile.isFile()) {
                            launch.putExtra("project_manager_open", projFile.getAbsolutePath());
                        }
                    }
                    startActivity(launch);
                    return;
                }
            }
            if (apkPath != null && !apkPath.trim().isEmpty()) {
                File apk = new File(apkPath.trim());
                if (apk.isFile()) {
                    AppUpdateManager.getInstance(this).installExternalApk(this, apk);
                    return;
                }
            }
            Toast.makeText(this, "No se encontró el APK ni la aplicación instalada", Toast.LENGTH_SHORT).show();
        } catch (Throwable t) {
            Log.w(TAG, "handleInstallOrOpenApk failed", t);
            Toast.makeText(this, "Error al abrir: " + t.getMessage(), Toast.LENGTH_SHORT).show();
        }
    }

    private void handleSetIme(boolean visible) {
        if (imeView == null) {
            return;
        }
        InputMethodManager imm = (InputMethodManager) getSystemService(Context.INPUT_METHOD_SERVICE);
        if (imm == null) {
            return;
        }
        if (visible) {
            if (!imeView.hasFocus()) {
                imeView.resetComposing();
                imeView.requestFocus();
            }
            imm.showSoftInput(imeView, 0);
        } else {
            imeView.resetComposing();
            imm.hideSoftInputFromWindow(imeView.getWindowToken(), 0);
        }
    }

    private void handleSetClipboard(String text) {
        ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm != null) {
            cm.setPrimaryClip(ClipData.newPlainText("Craft Anything", text));
        }
    }

    private void handleGetClipboard(long reqId) throws Exception {
        JSONObject out = new JSONObject();
        ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        if (cm != null && cm.hasPrimaryClip()) {
            ClipData clip = cm.getPrimaryClip();
            if (clip != null && clip.getItemCount() > 0) {
                CharSequence cs = clip.getItemAt(0).coerceToText(this);
                if (cs != null) {
                    out.put("text", cs.toString());
                }
            }
        }
        deliverJson(reqId, out);
    }

    private void handleOpenUrl(String url) {
        if (url == null || url.trim().isEmpty()) {
            return;
        }
        final String clean = url.trim();
        if (clean.startsWith("http://127.0.0.1:") || clean.startsWith("http://localhost:")
                || clean.startsWith("http://[::1]:")) {
            showInAppPreviewDialog(clean);
            return;
        }
        openExternalBrowser(clean);
    }

    private void openExternalBrowser(String url) {
        try {
            Intent i = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
            i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            startActivity(i);
        } catch (Throwable t) {
            Log.w(TAG, "Unable to open URL: " + url, t);
        }
    }

    private void showInAppPreviewDialog(final String url) {
        final Dialog dlg = new Dialog(this, android.R.style.Theme_DeviceDefault_NoActionBar);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setBackgroundColor(Color.parseColor("#121316"));

        LinearLayout bar = new LinearLayout(this);
        bar.setOrientation(LinearLayout.HORIZONTAL);
        bar.setGravity(Gravity.CENTER_VERTICAL);
        bar.setBackgroundColor(Color.parseColor("#101014"));
        int ph = AndroidCdpBridge.dp(this, 14);
        int pv = AndroidCdpBridge.dp(this, 8);
        bar.setPadding(ph, pv, ph, pv);

        final TextView titleView = new TextView(this);
        titleView.setText("Vista previa · " + url);
        titleView.setTextColor(Color.parseColor("#F2F1EE"));
        titleView.setSingleLine(true);
        LinearLayout.LayoutParams tLp = new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1.0f);
        tLp.rightMargin = AndroidCdpBridge.dp(this, 8);
        bar.addView(titleView, tLp);

        final WebView wv = new WebView(this);
        WebSettings ws = wv.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setDomStorageEnabled(true);
        ws.setDatabaseEnabled(true);
        ws.setUseWideViewPort(true);
        ws.setLoadWithOverviewMode(true);
        ws.setMediaPlaybackRequiresUserGesture(false);

        final FrameLayout stage = new FrameLayout(this);
        stage.setBackgroundColor(Color.parseColor("#0B0C0E"));
        final FrameLayout.LayoutParams wvLp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT, Gravity.CENTER);
        stage.addView(wv, wvLp);

        final boolean[] phoneViewport = new boolean[]{false};
        final TextView vpBtn = AndroidCdpBridge.makePillButton(this, "Tablet", "#222326", "#F2F1EE");
        vpBtn.setOnClickListener(v -> {
            phoneViewport[0] = !phoneViewport[0];
            vpBtn.setText(phoneViewport[0] ? "Móvil (390px)" : "Tablet");
            wvLp.width = phoneViewport[0] ? AndroidCdpBridge.dp(this, 390) : ViewGroup.LayoutParams.MATCH_PARENT;
            wv.setLayoutParams(wvLp);
        });
        LinearLayout.LayoutParams btnGap = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        btnGap.rightMargin = AndroidCdpBridge.dp(this, 6);
        bar.addView(vpBtn, btnGap);

        TextView reloadBtn = AndroidCdpBridge.makePillButton(this, "Recargar", "#222326", "#F2F1EE");
        reloadBtn.setOnClickListener(v -> wv.reload());
        bar.addView(reloadBtn, btnGap);

        TextView extBtn = AndroidCdpBridge.makePillButton(this, "Abrir en navegador", "#222326", "#74AAFF");
        extBtn.setOnClickListener(v -> openExternalBrowser(url));
        bar.addView(extBtn, btnGap);

        TextView closeBtn = AndroidCdpBridge.makePillButton(this, "Cerrar", "#1659C4", "#FFFFFF");
        closeBtn.setOnClickListener(v -> dlg.dismiss());
        bar.addView(closeBtn);

        root.addView(bar, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        View sep = new View(this);
        sep.setBackgroundColor(Color.parseColor("#242527"));
        root.addView(sep, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 2));
        root.addView(stage, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1.0f));

        wv.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView view, String loadedUrl) {
                String t = view.getTitle();
                if (t != null && !t.trim().isEmpty()) {
                    titleView.setText(t + " · " + loadedUrl);
                }
            }
        });
        wv.setWebChromeClient(new WebChromeClient());

        dlg.setContentView(root);
        Window w = dlg.getWindow();
        if (w != null) {
            w.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT);
            w.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
        }
        dlg.setOnDismissListener(d -> {
            try {
                stage.removeAllViews();
                wv.stopLoading();
                wv.destroy();
            } catch (Throwable ignored) {
            }
        });
        dlg.show();
        wv.loadUrl(url);
    }

    private void handleOpenFolder(final String rawPath) {
        if (rawPath == null || rawPath.trim().isEmpty()) {
            return;
        }
        final File root = new File(rawPath.trim());
        if (!root.exists()) {
            Toast.makeText(this, "La carpeta aún no existe: " + rawPath, Toast.LENGTH_SHORT).show();
            return;
        }
        final File targetDir = new File(root, "app").isDirectory() ? new File(root, "app") : root;
        new Thread(() -> {
            final List<File> files = new ArrayList<>();
            collectProjectFiles(targetDir, files, 0);
            final List<String> labels = new ArrayList<>();
            String base = targetDir.getAbsolutePath();
            for (File f : files) {
                String rel = f.getAbsolutePath();
                if (rel.startsWith(base)) {
                    rel = rel.substring(base.length());
                    if (rel.startsWith("/") || rel.startsWith("\\")) {
                        rel = rel.substring(1);
                    }
                }
                labels.add(rel + "  (" + humanBytes(f.length()) + ")");
            }
            mainHandler.post(() -> {
                LinearLayout box = new LinearLayout(this);
                box.setOrientation(LinearLayout.VERTICAL);
                int pad = AndroidCdpBridge.dp(this, 16);
                box.setPadding(pad, pad / 2, pad, 0);

                TextView pathInfo = new TextView(this);
                pathInfo.setText(targetDir.getAbsolutePath());
                pathInfo.setTextSize(12);
                pathInfo.setTextColor(Color.parseColor("#8D8D8D"));
                box.addView(pathInfo);

                ListView lv = new ListView(this);
                lv.setAdapter(new ArrayAdapter<>(this, android.R.layout.simple_list_item_1, labels));
                box.addView(lv, new LinearLayout.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT, AndroidCdpBridge.dp(this, 320)));

                AlertDialog dlg = new AlertDialog.Builder(this, android.R.style.Theme_DeviceDefault_Dialog_Alert)
                        .setTitle("Archivos del proyecto (" + files.size() + ")")
                        .setView(box)
                        .setPositiveButton("Exportar .zip a Descargas", (d, w) -> exportFolderToDownloadsZip(root, targetDir))
                        .setNeutralButton("Copiar ruta", (d, w) -> {
                            handleSetClipboard(targetDir.getAbsolutePath());
                            Toast.makeText(this, "Ruta copiada al portapapeles", Toast.LENGTH_SHORT).show();
                        })
                        .setNegativeButton("Cerrar", null)
                        .create();

                lv.setOnItemClickListener((parent, view, pos, id) -> {
                    if (pos >= 0 && pos < files.size()) {
                        previewTextFileDialog(files.get(pos));
                    }
                });
                dlg.show();
            });
        }, "craft-open-folder").start();
    }

    private void collectProjectFiles(File dir, List<File> out, int depth) {
        if (dir == null || depth > 7 || out.size() >= 400) {
            return;
        }
        File[] children = dir.listFiles();
        if (children == null) {
            return;
        }
        for (File c : children) {
            String n = c.getName();
            if ("node_modules".equals(n) || ".git".equals(n) || "target".equals(n)) {
                continue;
            }
            if (c.isDirectory()) {
                collectProjectFiles(c, out, depth + 1);
            } else if (c.isFile()) {
                out.add(c);
            }
        }
    }

    private void previewTextFileDialog(File f) {
        if (f.length() > 256 * 1024) {
            Toast.makeText(this, f.getName() + " (" + humanBytes(f.length()) + ") — exporta el .zip para abrir binarios grandes", Toast.LENGTH_SHORT).show();
            return;
        }
        try (FileInputStream fis = new FileInputStream(f)) {
            byte[] data = new byte[(int) f.length()];
            int read = fis.read(data);
            String text = read > 0 ? new String(data, 0, read, StandardCharsets.UTF_8) : "";
            ScrollView sv = new ScrollView(this);
            int pad = AndroidCdpBridge.dp(this, 16);
            TextView tv = new TextView(this);
            tv.setPadding(pad, pad, pad, pad);
            tv.setTextIsSelectable(true);
            tv.setTypeface(android.graphics.Typeface.MONOSPACE);
            tv.setTextSize(12);
            tv.setText(text);
            sv.addView(tv);
            new AlertDialog.Builder(this, android.R.style.Theme_DeviceDefault_Dialog_Alert)
                    .setTitle(f.getName())
                    .setView(sv)
                    .setNeutralButton("Copiar contenido", (d, w) -> {
                        handleSetClipboard(text);
                        Toast.makeText(this, "Copiado al portapapeles", Toast.LENGTH_SHORT).show();
                    })
                    .setPositiveButton("Cerrar", null)
                    .show();
        } catch (Throwable t) {
            Toast.makeText(this, "No se pudo leer " + f.getName(), Toast.LENGTH_SHORT).show();
        }
    }

    private void exportFolderToDownloadsZip(final File projectRoot, final File sourceDir) {
        new Thread(() -> {
            try {
                File downloads = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS);
                if (downloads == null || (!downloads.isDirectory() && !downloads.mkdirs())) {
                    downloads = new File(getFilesDir(), "exports");
                    downloads.mkdirs();
                }
                String baseName = projectRoot.getName().replaceAll("[^a-zA-Z0-9._-]", "_");
                if (baseName.isEmpty()) {
                    baseName = "craft-project";
                }
                final File zipOut = new File(downloads, baseName + ".zip");
                try (ZipOutputStream zos = new ZipOutputStream(new FileOutputStream(zipOut))) {
                    zipDirRecursive(sourceDir, sourceDir.getAbsolutePath(), zos);
                }
                mainHandler.post(() -> Toast.makeText(
                        this,
                        "Proyecto exportado a: " + zipOut.getAbsolutePath(),
                        Toast.LENGTH_LONG).show());
            } catch (Throwable t) {
                Log.e(TAG, "Failed exporting project zip", t);
                mainHandler.post(() -> Toast.makeText(
                        this,
                        "Error al exportar .zip: " + t.getMessage(),
                        Toast.LENGTH_LONG).show());
            }
        }, "craft-export-zip").start();
    }

    private void zipDirRecursive(File dir, String rootPath, ZipOutputStream zos) throws IOException {
        File[] list = dir.listFiles();
        if (list == null) {
            return;
        }
        byte[] buf = new byte[32768];
        for (File f : list) {
            String name = f.getName();
            if ("node_modules".equals(name) || ".git".equals(name) || "target".equals(name)) {
                continue;
            }
            if (f.isDirectory()) {
                zipDirRecursive(f, rootPath, zos);
            } else if (f.isFile()) {
                String rel = f.getAbsolutePath().substring(rootPath.length()).replace('\\', '/');
                if (rel.startsWith("/")) {
                    rel = rel.substring(1);
                }
                zos.putNextEntry(new ZipEntry(rel));
                try (FileInputStream fis = new FileInputStream(f)) {
                    int n;
                    while ((n = fis.read(buf)) > 0) {
                        zos.write(buf, 0, n);
                    }
                }
                zos.closeEntry();
            }
        }
    }

    private static String humanBytes(long b) {
        if (b < 1024) return b + " B";
        if (b < 1024 * 1024) return String.format(java.util.Locale.US, "%.1f KB", b / 1024.0);
        return String.format(java.util.Locale.US, "%.2f MB", b / 1048576.0);
    }

    private void handlePickFile(final long reqId, final String title, boolean allowInstalledApk) {
        if (!allowInstalledApk) {
            launchDocumentPicker(reqId, false);
            return;
        }
        String[] options = new String[]{
                "Archivo del dispositivo (.apk, .so, .elf, .exe, .wasm, .zip…)",
                "App instalada en esta tablet"
        };
        new AlertDialog.Builder(this, android.R.style.Theme_DeviceDefault_Dialog_Alert)
                .setTitle(title == null || title.isEmpty() ? "Elegir objetivo" : title)
                .setItems(options, (d, which) -> {
                    if (which == 0) {
                        launchDocumentPicker(reqId, false);
                    } else {
                        showInstalledAppsDialog(reqId);
                    }
                })
                .setOnCancelListener(d -> deliverJson(reqId, new JSONObject()))
                .show();
    }

    private void launchDocumentPicker(long reqId, boolean multiple) {
        activeDialogReqId = reqId;
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        if (multiple) {
            intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
        }
        startActivityForResult(intent, multiple ? REQ_PICK_FILES : REQ_PICK_FILE);
    }

    private void handlePickFiles(long reqId) {
        launchDocumentPicker(reqId, true);
    }

    private void handlePickFolder(final long reqId, final String title) {
        activeDialogReqId = reqId;
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                | Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        try {
            startActivityForResult(intent, REQ_PICK_FOLDER);
        } catch (Throwable t) {
            File fallback = runtimeManager.getProjectsDir();
            if (!fallback.isDirectory()) {
                fallback.mkdirs();
            }
            JSONObject out = new JSONObject();
            try {
                out.put("path", fallback.getAbsolutePath());
            } catch (Exception ignored) {
            }
            activeDialogReqId = 0;
            deliverJson(reqId, out);
        }
    }

    private void handleSaveFile(long reqId, String suggestedName) {
        File downloads = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS);
        if (downloads != null && (downloads.isDirectory() || downloads.mkdirs()) && downloads.canWrite()) {
            File out = new File(downloads, suggestedName == null || suggestedName.isEmpty() ? "report.md" : suggestedName);
            JSONObject res = new JSONObject();
            try {
                res.put("path", out.getAbsolutePath());
            } catch (Exception ignored) {
            }
            deliverJson(reqId, res);
            return;
        }
        activeDialogReqId = reqId;
        pendingSaveSuggestedName = suggestedName != null ? suggestedName : "report.md";
        Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        intent.putExtra(Intent.EXTRA_TITLE, pendingSaveSuggestedName);
        startActivityForResult(intent, REQ_SAVE_FILE);
    }

    private static final class AppEntry implements Comparable<AppEntry> {
        final String label;
        final String pkg;
        final String sourceDir;
        final boolean system;

        AppEntry(String label, String pkg, String sourceDir, boolean system) {
            this.label = label;
            this.pkg = pkg;
            this.sourceDir = sourceDir;
            this.system = system;
        }

        @Override
        public int compareTo(AppEntry o) {
            if (this.system != o.system) {
                return this.system ? 1 : -1;
            }
            return this.label.compareToIgnoreCase(o.label);
        }

        @Override
        public String toString() {
            return label + "\n" + pkg;
        }
    }

    private void showInstalledAppsDialog(final long reqId) {
        new Thread(() -> {
            PackageManager pm = getPackageManager();
            List<ApplicationInfo> apps = pm.getInstalledApplications(0);
            final List<AppEntry> entries = new ArrayList<>();
            for (ApplicationInfo ai : apps) {
                if (ai.sourceDir == null || !new File(ai.sourceDir).isFile()) {
                    continue;
                }
                CharSequence cs = pm.getApplicationLabel(ai);
                String label = cs != null ? cs.toString() : ai.packageName;
                boolean sys = (ai.flags & ApplicationInfo.FLAG_SYSTEM) != 0
                        && (ai.flags & ApplicationInfo.FLAG_UPDATED_SYSTEM_APP) == 0;
                entries.add(new AppEntry(label, ai.packageName, ai.sourceDir, sys));
            }
            Collections.sort(entries);

            mainHandler.post(() -> {
                LinearLayout box = new LinearLayout(this);
                box.setOrientation(LinearLayout.VERTICAL);
                int pad = (int) (16 * getResources().getDisplayMetrics().density);
                box.setPadding(pad, pad / 2, pad, 0);

                EditText search = new EditText(this);
                search.setHint("Filtrar por nombre o paquete…");
                search.setSingleLine(true);
                box.addView(search, new LinearLayout.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

                final List<AppEntry> filtered = new ArrayList<>(entries);
                final ArrayAdapter<AppEntry> adapter = new ArrayAdapter<>(
                        this, android.R.layout.simple_list_item_1, filtered);
                ListView listView = new ListView(this);
                listView.setAdapter(adapter);
                LinearLayout.LayoutParams listLp = new LinearLayout.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT,
                        (int) (360 * getResources().getDisplayMetrics().density));
                box.addView(listView, listLp);

                search.addTextChangedListener(new TextWatcher() {
                    @Override public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
                    @Override public void onTextChanged(CharSequence s, int start, int before, int count) {}
                    @Override
                    public void afterTextChanged(Editable s) {
                        String q = s.toString().trim().toLowerCase();
                        filtered.clear();
                        for (AppEntry e : entries) {
                            if (q.isEmpty() || e.label.toLowerCase().contains(q) || e.pkg.toLowerCase().contains(q)) {
                                filtered.add(e);
                            }
                        }
                        adapter.notifyDataSetChanged();
                    }
                });

                final AlertDialog dlg = new AlertDialog.Builder(this, android.R.style.Theme_DeviceDefault_Dialog_Alert)
                        .setTitle("Elegir app instalada (" + entries.size() + ")")
                        .setView(box)
                        .setNegativeButton("Cancelar", (d, w) -> deliverJson(reqId, new JSONObject()))
                        .setOnCancelListener(d -> deliverJson(reqId, new JSONObject()))
                        .create();

                listView.setOnItemClickListener((parent, view, position, id) -> {
                    AppEntry picked = filtered.get(position);
                    dlg.dismiss();
                    stageApkAsync(reqId, picked);
                });
                dlg.show();
            });
        }, "craft-list-apks").start();
    }

    private void stageApkAsync(final long reqId, final AppEntry app) {
        new Thread(() -> {
            JSONObject out = new JSONObject();
            try {
                File stagedDir = new File(getFilesDir(), "staged-targets");
                if (!stagedDir.isDirectory()) {
                    stagedDir.mkdirs();
                }
                String safeName = app.pkg.replaceAll("[^a-zA-Z0-9._-]", "_") + ".apk";
                File dst = new File(stagedDir, safeName);
                try (InputStream in = new FileInputStream(app.sourceDir);
                     OutputStream os = new FileOutputStream(dst)) {
                    byte[] buf = new byte[65536];
                    int n;
                    while ((n = in.read(buf)) > 0) {
                        os.write(buf, 0, n);
                    }
                }
                out.put("path", dst.getAbsolutePath());
            } catch (Throwable t) {
                Log.e(TAG, "Failed staging APK " + app.pkg, t);
            }
            deliverJson(reqId, out);
        }, "craft-stage-apk").start();
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        final long reqId = activeDialogReqId;
        activeDialogReqId = 0;
        if (reqId == 0) {
            return;
        }
        if (resultCode != RESULT_OK || data == null) {
            deliverJson(reqId, new JSONObject());
            return;
        }
        new Thread(() -> {
            JSONObject out = new JSONObject();
            try {
                if (requestCode == REQ_PICK_FILE) {
                    Uri u = data.getData();
                    String path = resolveOrStageDocumentUri(u);
                    if (path != null) {
                        out.put("path", path);
                    }
                } else if (requestCode == REQ_PICK_FILES) {
                    JSONArray arr = new JSONArray();
                    ClipData clip = data.getClipData();
                    if (clip != null) {
                        for (int i = 0; i < clip.getItemCount(); i++) {
                            String p = resolveOrStageDocumentUri(clip.getItemAt(i).getUri());
                            if (p != null) {
                                arr.put(p);
                            }
                        }
                    } else if (data.getData() != null) {
                        String p = resolveOrStageDocumentUri(data.getData());
                        if (p != null) {
                            arr.put(p);
                        }
                    }
                    out.put("paths", arr);
                } else if (requestCode == REQ_PICK_FOLDER) {
                    Uri treeUri = data.getData();
                    String folderPath = resolveTreeUriToPath(treeUri);
                    if (folderPath != null) {
                        out.put("path", folderPath);
                    }
                } else if (requestCode == REQ_SAVE_FILE) {
                    File stagedDir = new File(getFilesDir(), "exports");
                    if (!stagedDir.isDirectory()) {
                        stagedDir.mkdirs();
                    }
                    File f = new File(stagedDir, pendingSaveSuggestedName);
                    out.put("path", f.getAbsolutePath());
                }
            } catch (Throwable t) {
                Log.e(TAG, "onActivityResult failed", t);
            }
            deliverJson(reqId, out);
        }, "craft-picker-resolve").start();
    }

    private String resolveOrStageDocumentUri(Uri uri) throws Exception {
        if (uri == null) {
            return null;
        }
        if ("file".equalsIgnoreCase(uri.getScheme())) {
            return uri.getPath();
        }
        if (DocumentsContract.isDocumentUri(this, uri)) {
            String docId = DocumentsContract.getDocumentId(uri);
            if (docId != null && docId.startsWith("primary:")) {
                File direct = new File(Environment.getExternalStorageDirectory(), docId.substring("primary:".length()));
                if (direct.exists() && direct.canRead()) {
                    return direct.getAbsolutePath();
                }
            } else if (docId != null && docId.startsWith("raw:")) {
                File raw = new File(docId.substring("raw:".length()));
                if (raw.exists() && raw.canRead()) {
                    return raw.getAbsolutePath();
                }
            }
        }
        String displayName = "target_" + System.currentTimeMillis();
        try (Cursor c = getContentResolver().query(uri, null, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                int idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (idx >= 0) {
                    String n = c.getString(idx);
                    if (n != null && !n.trim().isEmpty()) {
                        displayName = n.replaceAll("[^a-zA-Z0-9._ -]", "_");
                    }
                }
            }
        } catch (Throwable ignored) {
        }
        File stagedDir = new File(getFilesDir(), "staged-targets");
        if (!stagedDir.isDirectory()) {
            stagedDir.mkdirs();
        }
        File dst = new File(stagedDir, displayName);
        try (InputStream in = getContentResolver().openInputStream(uri);
             OutputStream os = new FileOutputStream(dst)) {
            if (in == null) {
                return null;
            }
            byte[] buf = new byte[65536];
            int n;
            while ((n = in.read(buf)) > 0) {
                os.write(buf, 0, n);
            }
        }
        return dst.getAbsolutePath();
    }

    private String resolveTreeUriToPath(Uri treeUri) {
        if (treeUri == null) {
            return null;
        }
        try {
            String docId = DocumentsContract.getTreeDocumentId(treeUri);
            if (docId != null) {
                if (docId.startsWith("primary:")) {
                    String rel = docId.substring("primary:".length());
                    File f = rel.isEmpty()
                            ? Environment.getExternalStorageDirectory()
                            : new File(Environment.getExternalStorageDirectory(), rel);
                    if (f.isDirectory() || f.mkdirs()) {
                        return f.getAbsolutePath();
                    }
                } else if (docId.startsWith("raw:")) {
                    File f = new File(docId.substring("raw:".length()));
                    if (f.isDirectory()) {
                        return f.getAbsolutePath();
                    }
                }
            }
        } catch (Throwable ignored) {
        }
        File fallback = new File(runtimeManager.getProjectsDir(), "workspace-" + (System.currentTimeMillis() % 100000));
        fallback.mkdirs();
        return fallback.getAbsolutePath();
    }

    /**
     * 1x1 invisible focus target that provides a full {@link Editable}-backed {@link InputConnection}
     * for Android's soft keyboard (Gboard, Xiaomi HyperOS IME, Spanish accents, swipe words,
     * autocorrect chips, and reliable Backspace on pre-existing egui fields) without intercepting
     * touch events on the {@link NativeActivity} surface.
     */
    private static final class ImeCaptureView extends View {

        private static final char SENTINEL_CHAR = '\u200B';
        private static final int SENTINEL_LEN = 64;
        private final Editable buffer = Editable.Factory.getInstance().newEditable("");

        ImeCaptureView(Context context) {
            super(context);
            setFocusable(true);
            setFocusableInTouchMode(true);
            setClickable(false);
            setLongClickable(false);
            setBackgroundColor(Color.TRANSPARENT);
            resetComposing();
        }

        private static String makeSentinel(int count) {
            StringBuilder sb = new StringBuilder(count);
            for (int i = 0; i < count; i++) {
                sb.append(SENTINEL_CHAR);
            }
            return sb.toString();
        }

        void resetComposing() {
            BaseInputConnection.removeComposingSpans(buffer);
            buffer.replace(0, buffer.length(), makeSentinel(SENTINEL_LEN));
            android.text.Selection.setSelection(buffer, buffer.length());
        }

        private void ensureSentinelHeadroom() {
            if (buffer.length() < 16) {
                BaseInputConnection.removeComposingSpans(buffer);
                String pad = makeSentinel(32);
                int selStart = Math.max(0, android.text.Selection.getSelectionStart(buffer));
                int selEnd = Math.max(selStart, android.text.Selection.getSelectionEnd(buffer));
                buffer.insert(0, pad);
                android.text.Selection.setSelection(
                        buffer,
                        Math.min(buffer.length(), selStart + 32),
                        Math.min(buffer.length(), selEnd + 32));
            }
        }

        private static String stripSentinels(String s) {
            if (s == null || s.isEmpty()) {
                return "";
            }
            StringBuilder sb = new StringBuilder(s.length());
            for (int i = 0; i < s.length(); i++) {
                char c = s.charAt(i);
                if (c != SENTINEL_CHAR) {
                    sb.append(c);
                }
            }
            return sb.toString();
        }

        private void emitDiff(String before, String after) {
            int oldCpLen = before.codePointCount(0, before.length());
            int newCpLen = after.codePointCount(0, after.length());
            int minCp = Math.min(oldCpLen, newCpLen);
            int commonCp = 0;
            while (commonCp < minCp) {
                int c1 = before.codePointAt(before.offsetByCodePoints(0, commonCp));
                int c2 = after.codePointAt(after.offsetByCodePoints(0, commonCp));
                if (c1 != c2) {
                    break;
                }
                commonCp++;
            }
            int backspaces = oldCpLen - commonCp;
            for (int i = 0; i < backspaces; i++) {
                nativePushInputEvent(2, new byte[0]);
            }
            if (commonCp < newCpLen) {
                int byteStart = after.offsetByCodePoints(0, commonCp);
                String tail = stripSentinels(after.substring(byteStart));
                if (!tail.isEmpty()) {
                    nativePushInputEvent(1, tail.getBytes(StandardCharsets.UTF_8));
                }
            }
            ensureSentinelHeadroom();
        }

        @Override
        public boolean onCheckIsTextEditor() {
            return true;
        }

        @Override
        public InputConnection onCreateInputConnection(EditorInfo outAttrs) {
            outAttrs.inputType = InputType.TYPE_CLASS_TEXT
                    | InputType.TYPE_TEXT_FLAG_MULTI_LINE
                    | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES;
            outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI
                    | EditorInfo.IME_FLAG_NO_FULLSCREEN
                    | EditorInfo.IME_ACTION_SEND;
            outAttrs.initialSelStart = android.text.Selection.getSelectionStart(buffer);
            outAttrs.initialSelEnd = android.text.Selection.getSelectionEnd(buffer);
            return new CraftInputConnection(this);
        }

        private final class CraftInputConnection extends BaseInputConnection {

            CraftInputConnection(View targetView) {
                super(targetView, true);
            }

            @Override
            public Editable getEditable() {
                return buffer;
            }

            @Override
            public boolean commitText(CharSequence text, int newCursorPosition) {
                String before = buffer.toString();
                boolean ok = super.commitText(text, newCursorPosition);
                emitDiff(before, buffer.toString());
                return ok;
            }

            @Override
            public boolean setComposingText(CharSequence text, int newCursorPosition) {
                String before = buffer.toString();
                boolean ok = super.setComposingText(text, newCursorPosition);
                emitDiff(before, buffer.toString());
                return ok;
            }

            @Override
            public boolean finishComposingText() {
                return super.finishComposingText();
            }

            @Override
            public boolean deleteSurroundingText(int beforeLength, int afterLength) {
                String before = buffer.toString();
                boolean ok = super.deleteSurroundingText(beforeLength, afterLength);
                String after = buffer.toString();
                if (before.equals(after) && beforeLength > 0) {
                    for (int i = 0; i < beforeLength; i++) {
                        nativePushInputEvent(2, new byte[0]);
                    }
                } else {
                    emitDiff(before, after);
                }
                for (int i = 0; i < afterLength; i++) {
                    nativePushInputEvent(7, new byte[0]);
                }
                return ok;
            }

            @Override
            public boolean deleteSurroundingTextInCodePoints(int beforeLength, int afterLength) {
                String before = buffer.toString();
                boolean ok = super.deleteSurroundingTextInCodePoints(beforeLength, afterLength);
                emitDiff(before, buffer.toString());
                return ok;
            }

            @Override
            public boolean performEditorAction(int editorAction) {
                BaseInputConnection.removeComposingSpans(buffer);
                nativePushInputEvent(3, new byte[0]);
                return true;
            }

            @Override
            public boolean sendKeyEvent(KeyEvent event) {
                if (event.getAction() == KeyEvent.ACTION_DOWN) {
                    BaseInputConnection.removeComposingSpans(buffer);
                    int code = event.getKeyCode();
                    if (code == KeyEvent.KEYCODE_DEL) {
                        if (buffer.length() > 0) {
                            buffer.delete(buffer.length() - 1, buffer.length());
                            ensureSentinelHeadroom();
                        }
                        nativePushInputEvent(2, new byte[0]);
                        return true;
                    } else if (code == KeyEvent.KEYCODE_FORWARD_DEL) {
                        nativePushInputEvent(7, new byte[0]);
                        return true;
                    } else if (code == KeyEvent.KEYCODE_ENTER || code == KeyEvent.KEYCODE_NUMPAD_ENTER) {
                        nativePushInputEvent(3, new byte[0]);
                        return true;
                    } else if (code == KeyEvent.KEYCODE_TAB) {
                        nativePushInputEvent(6, new byte[0]);
                        return true;
                    } else if (code == KeyEvent.KEYCODE_ESCAPE) {
                        nativePushInputEvent(5, new byte[0]);
                        return true;
                    }
                    int uni = event.getUnicodeChar();
                    if (uni > 0) {
                        String s = new String(Character.toChars(uni));
                        buffer.append(s);
                        nativePushInputEvent(1, s.getBytes(StandardCharsets.UTF_8));
                        return true;
                    }
                }
                return true;
            }
        }
    }
}
