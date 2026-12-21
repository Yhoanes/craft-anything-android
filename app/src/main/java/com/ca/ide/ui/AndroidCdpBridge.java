package com.ca.ide.ui;

import android.app.Activity;
import android.app.Dialog;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.util.Base64;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.webkit.ConsoleMessage;
import android.webkit.CookieManager;
import android.webkit.JavascriptInterface;
import android.webkit.JsPromptResult;
import android.webkit.JsResult;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedOutputStream;
import java.io.ByteArrayOutputStream;
import java.io.EOFException;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URLDecoder;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Embedded Loopback Chrome DevTools Protocol (CDP) server backed by Android's native Chromium
 * {@link WebView}. Powers all Craft Anything website tools ({@code web_site_open},
 * {@code web_site_capture}, {@code web_page_states_capture}, {@code web_site_sign_in},
 * {@code web_browser_connect}, and Website Rebuild visual verification) with zero external
 * desktop Chromium download.
 */
public final class AndroidCdpBridge {

    private static final String TAG = "AndroidCdpBridge";
    private static final String WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
    private static final String DESKTOP_UA =
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.6723.58 Safari/537.36";
    private static final String MOBILE_UA =
            "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.6723.58 Mobile Safari/537.36";

    private static final AtomicBoolean WHOLE_DOC_ENABLED = new AtomicBoolean(false);
    private static volatile AndroidCdpBridge INSTANCE;

    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final ConcurrentHashMap<Integer, CdpSession> sessions = new ConcurrentHashMap<>();
    private final AtomicLong nextEvalId = new AtomicLong(1);
    private ServerSocket controlSocket;
    private volatile int controlPort;
    private volatile CraftNativeActivity hostActivity;
    private volatile FrameLayout offscreenContainer;

    private AndroidCdpBridge() {
    }

    public static synchronized AndroidCdpBridge ensureStarted(CraftNativeActivity activity) {
        if (Looper.myLooper() == Looper.getMainLooper() && WHOLE_DOC_ENABLED.compareAndSet(false, true)) {
            try {
                if (Build.VERSION.SDK_INT >= 21) {
                    WebView.enableSlowWholeDocumentDraw();
                }
            } catch (Throwable ignored) {
            }
        }
        if (INSTANCE == null) {
            INSTANCE = new AndroidCdpBridge();
            INSTANCE.startControlServer();
        }
        INSTANCE.attachActivity(activity);
        return INSTANCE;
    }

    public int getControlPort() {
        return controlPort;
    }

    public void attachActivity(CraftNativeActivity activity) {
        this.hostActivity = activity;
        if (activity != null) {
            mainHandler.post(() -> ensureOffscreenContainer(activity));
        }
    }

    private FrameLayout ensureOffscreenContainer(CraftNativeActivity activity) {
        if (offscreenContainer != null && offscreenContainer.getContext() == activity) {
            return offscreenContainer;
        }
        FrameLayout box = new FrameLayout(activity);
        box.setClipChildren(true);
        box.setClipToPadding(true);
        box.setAlpha(0.0f);
        box.setClickable(false);
        box.setFocusable(false);
        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(1, 1, Gravity.TOP | Gravity.LEFT);
        activity.addContentView(box, lp);
        offscreenContainer = box;
        return box;
    }

    private void startControlServer() {
        try {
            controlSocket = new ServerSocket(0, 32, InetAddress.getByName("127.0.0.1"));
            controlPort = controlSocket.getLocalPort();
            Thread t = new Thread(() -> {
                while (!controlSocket.isClosed()) {
                    try {
                        final Socket client = controlSocket.accept();
                        Thread worker = new Thread(() -> handleControlClient(client), "cdp-ctl-client");
                        worker.setDaemon(true);
                        worker.start();
                    } catch (Throwable e) {
                        if (!controlSocket.isClosed()) {
                            Log.w(TAG, "Control accept error", e);
                        }
                    }
                }
            }, "cdp-ctl-server");
            t.setDaemon(true);
            t.start();
            Log.i(TAG, "Android WebView CDP controller listening on 127.0.0.1:" + controlPort);
        } catch (IOException e) {
            Log.e(TAG, "Failed starting CDP control server", e);
        }
    }

    private void handleControlClient(Socket socket) {
        try (Socket s = socket) {
            s.setSoTimeout(40_000);
            InputStream in = s.getInputStream();
            OutputStream out = new BufferedOutputStream(s.getOutputStream());
            HttpReq req = readHttpHeader(in);
            if (req == null) {
                return;
            }
            Map<String, String> q = parseQuery(req.query);
            if ("/session/start".equals(req.path)) {
                String profile = q.get("profile");
                boolean headless = !"0".equals(q.get("headless")) && !"false".equalsIgnoreCase(q.get("headless"));
                String startUrl = q.get("url");
                if (startUrl == null || startUrl.trim().isEmpty()) {
                    startUrl = "about:blank";
                }
                CdpSession sess = createSession(profile, headless, startUrl);
                JSONObject res = new JSONObject();
                res.put("ok", sess != null);
                if (sess != null) {
                    res.put("port", sess.port);
                }
                writeHttpJson(out, sess != null ? 200 : 500, res.toString());
            } else if ("/session/wait".equals(req.path)) {
                int port = parseInt(q.get("port"), 0);
                CdpSession sess = sessions.get(port);
                boolean alive = false;
                if (sess != null) {
                    sess.awaitClose(20_000);
                    alive = !sess.closed.get();
                }
                JSONObject res = new JSONObject();
                res.put("alive", alive);
                writeHttpJson(out, 200, res.toString());
            } else if ("/session/stop".equals(req.path)) {
                int port = parseInt(q.get("port"), 0);
                CdpSession sess = sessions.remove(port);
                if (sess != null) {
                    sess.closeSession();
                }
                JSONObject res = new JSONObject();
                res.put("stopped", true);
                writeHttpJson(out, 200, res.toString());
            } else {
                writeHttpJson(out, 404, "{\"error\":\"not_found\"}");
            }
        } catch (Throwable t) {
            Log.w(TAG, "Control request failed", t);
        }
    }

    private CdpSession createSession(String profilePath, boolean headless, String startUrl) throws Exception {
        final CraftNativeActivity act = this.hostActivity;
        if (act == null) {
            return null;
        }
        ServerSocket ss = new ServerSocket(0, 24, InetAddress.getByName("127.0.0.1"));
        final CdpSession sess = new CdpSession(ss, profilePath != null ? new File(profilePath) : null, headless);
        sessions.put(sess.port, sess);

        final CountDownLatch initLatch = new CountDownLatch(1);
        final Throwable[] initErr = new Throwable[1];
        mainHandler.post(() -> {
            try {
                sess.initWebViewOnUi(act, startUrl);
            } catch (Throwable t) {
                initErr[0] = t;
            } finally {
                initLatch.countDown();
            }
        });
        initLatch.await(15, TimeUnit.SECONDS);
        if (initErr[0] != null) {
            sessions.remove(sess.port);
            sess.closeSession();
            throw new IOException("WebView init failed", initErr[0]);
        }

        sess.writeProfileFiles();
        sess.startAcceptLoop();
        return sess;
    }

    // -----------------------------------------------------------------------------------------
    // Per-launch CDP session + WebView host
    // -----------------------------------------------------------------------------------------

    private final class CdpSession {
        final ServerSocket serverSocket;
        final int port;
        final File profileDir;
        final boolean headless;
        final AtomicBoolean closed = new AtomicBoolean(false);
        final CountDownLatch closedLatch = new CountDownLatch(1);
        final Set<OutputStream> wsClients = Collections.synchronizedSet(new HashSet<>());
        final ConcurrentHashMap<String, String> pendingScripts = new ConcurrentHashMap<>();
        final ConcurrentHashMap<String, EvalResult> evalResults = new ConcurrentHashMap<>();
        final Set<String> visitedOrigins = Collections.synchronizedSet(new HashSet<>());

        volatile WebView webView;
        volatile Dialog signInDialog;
        volatile int viewportW = 1440;
        volatile int viewportH = 900;
        volatile String currentUrl = "about:blank";
        volatile String currentTitle = "";
        volatile String lastLoadError = null;
        volatile CountDownLatch navLatch = new CountDownLatch(0);
        volatile boolean pageEnabled = false;
        volatile boolean runtimeEnabled = false;
        volatile boolean networkEnabled = false;
        volatile boolean logEnabled = false;
        private final AtomicLong netReqSeq = new AtomicLong(1);

        CdpSession(ServerSocket ss, File profileDir, boolean headless) {
            this.serverSocket = ss;
            this.port = ss.getLocalPort();
            this.profileDir = profileDir;
            this.headless = headless;
        }

        void writeProfileFiles() {
            if (profileDir == null) {
                return;
            }
            if (!profileDir.isDirectory()) {
                profileDir.mkdirs();
            }
            try {
                File lock = new File(profileDir, "SingletonLock");
                try (FileOutputStream fos = new FileOutputStream(lock)) {
                    fos.write(("android-cdp-" + port).getBytes(StandardCharsets.UTF_8));
                }
                File tmp = new File(profileDir, "DevToolsActivePort.tmp");
                String content = port + "\n/devtools/browser/1\n";
                try (FileOutputStream fos = new FileOutputStream(tmp)) {
                    fos.write(content.getBytes(StandardCharsets.UTF_8));
                }
                File active = new File(profileDir, "DevToolsActivePort");
                if (active.exists()) {
                    active.delete();
                }
                tmp.renameTo(active);
            } catch (Throwable t) {
                Log.w(TAG, "Failed writing DevToolsActivePort", t);
            }
        }

        void initWebViewOnUi(CraftNativeActivity act, String startUrl) {
            CookieManager cm = CookieManager.getInstance();
            cm.setAcceptCookie(true);
            File cookieFile = profileDir != null ? new File(profileDir, "android_cookies.json") : null;
            if (cookieFile != null && cookieFile.isFile()) {
                restoreSavedCookies(cm, cookieFile);
            } else if (headless) {
                cm.removeSessionCookies(null);
            }

            WebView wv = new WebView(act);
            if (Build.VERSION.SDK_INT >= 21) {
                cm.setAcceptThirdPartyCookies(wv, true);
            }
            WebSettings ws = wv.getSettings();
            ws.setJavaScriptEnabled(true);
            ws.setDomStorageEnabled(true);
            ws.setDatabaseEnabled(true);
            ws.setUseWideViewPort(true);
            ws.setLoadWithOverviewMode(false);
            ws.setSupportZoom(!headless);
            ws.setBuiltInZoomControls(!headless);
            ws.setDisplayZoomControls(false);
            ws.setMediaPlaybackRequiresUserGesture(false);
            ws.setUserAgentString(DESKTOP_UA);
            if (Build.VERSION.SDK_INT >= 21) {
                ws.setMixedContentMode(WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE);
            }

            wv.addJavascriptInterface(new JsEvalBridge(this), "__craftCdp");
            wv.setWebViewClient(new WebViewClient() {
                @Override
                public void onPageStarted(WebView view, String url, Bitmap favicon) {
                    currentUrl = url != null ? url : "";
                    recordOrigin(currentUrl);
                    if (networkEnabled) {
                        try {
                            String reqId = "req-" + netReqSeq.getAndIncrement();
                            JSONObject reqObj = new JSONObject();
                            reqObj.put("url", currentUrl);
                            reqObj.put("method", "GET");
                            JSONObject params = new JSONObject();
                            params.put("requestId", reqId);
                            params.put("documentURL", currentUrl);
                            params.put("request", reqObj);
                            params.put("type", "Document");
                            broadcastEvent("Network.requestWillBeSent", params);
                        } catch (Throwable ignored) {
                        }
                    }
                }

                @Override
                public void onPageFinished(WebView view, String url) {
                    currentUrl = url != null ? url : "";
                    currentTitle = view.getTitle() != null ? view.getTitle() : "";
                    recordOrigin(currentUrl);
                    navLatch.countDown();
                    if (pageEnabled) {
                        try {
                            JSONObject p = new JSONObject();
                            p.put("timestamp", System.currentTimeMillis() / 1000.0);
                            broadcastEvent("Page.loadEventFired", p);
                        } catch (Throwable ignored) {
                        }
                    }
                }

                @Override
                public void onReceivedError(WebView view, WebResourceRequest request, WebResourceError error) {
                    String errDesc = (Build.VERSION.SDK_INT >= 23 && error != null && error.getDescription() != null)
                            ? error.getDescription().toString()
                            : "ERR_FAILED";
                    boolean mainFrame = Build.VERSION.SDK_INT < 21 || (request != null && request.isForMainFrame());
                    if (mainFrame) {
                        lastLoadError = errDesc;
                        navLatch.countDown();
                    }
                    if (networkEnabled) {
                        try {
                            JSONObject p = new JSONObject();
                            p.put("requestId", "err-" + netReqSeq.getAndIncrement());
                            p.put("errorText", errDesc);
                            p.put("canceled", false);
                            p.put("type", mainFrame ? "Document" : "Other");
                            broadcastEvent("Network.loadingFailed", p);
                        } catch (Throwable ignored) {
                        }
                    }
                }

                @Override
                public void onReceivedHttpError(WebView view, WebResourceRequest request, WebResourceResponse errorResponse) {
                    if (networkEnabled && Build.VERSION.SDK_INT >= 21 && request != null && errorResponse != null) {
                        try {
                            JSONObject resp = new JSONObject();
                            resp.put("url", request.getUrl().toString());
                            resp.put("status", errorResponse.getStatusCode());
                            JSONObject p = new JSONObject();
                            p.put("requestId", "http-" + netReqSeq.getAndIncrement());
                            p.put("type", request.isForMainFrame() ? "Document" : "Fetch");
                            p.put("response", resp);
                            broadcastEvent("Network.responseReceived", p);
                        } catch (Throwable ignored) {
                        }
                    }
                }
            });

            wv.setWebChromeClient(new WebChromeClient() {
                @Override
                public boolean onConsoleMessage(ConsoleMessage cm) {
                    if (runtimeEnabled && cm != null && cm.messageLevel() == ConsoleMessage.MessageLevel.ERROR) {
                        try {
                            JSONObject arg = new JSONObject();
                            arg.put("type", "string");
                            arg.put("value", cm.message());
                            JSONArray args = new JSONArray();
                            args.put(arg);
                            JSONObject p = new JSONObject();
                            p.put("type", "error");
                            p.put("args", args);
                            broadcastEvent("Runtime.consoleAPICalled", p);
                        } catch (Throwable ignored) {
                        }
                    }
                    return true;
                }

                @Override
                public boolean onJsAlert(WebView view, String url, String message, JsResult result) {
                    emitJsDialog("alert", message);
                    result.confirm();
                    return true;
                }

                @Override
                public boolean onJsConfirm(WebView view, String url, String message, JsResult result) {
                    emitJsDialog("confirm", message);
                    result.cancel();
                    return true;
                }

                @Override
                public boolean onJsPrompt(WebView view, String url, String message, String defaultValue, JsPromptResult result) {
                    emitJsDialog("prompt", message);
                    result.cancel();
                    return true;
                }
            });

            this.webView = wv;

            if (headless) {
                FrameLayout host = ensureOffscreenContainer(act);
                host.addView(wv, new FrameLayout.LayoutParams(viewportW, viewportH));
                applyViewportOnUi(viewportW, viewportH, false);
            } else {
                showInteractiveSignInDialog(act, wv, startUrl);
            }

            if (startUrl != null && !startUrl.isEmpty() && !"about:blank".equals(startUrl)) {
                currentUrl = startUrl;
                recordOrigin(startUrl);
                wv.loadUrl(startUrl);
            }
        }

        private void showInteractiveSignInDialog(Activity act, WebView wv, String startUrl) {
            Dialog dlg = new Dialog(act, android.R.style.Theme_DeviceDefault_NoActionBar);
            LinearLayout root = new LinearLayout(act);
            root.setOrientation(LinearLayout.VERTICAL);
            root.setBackgroundColor(Color.parseColor("#121316"));

            LinearLayout bar = new LinearLayout(act);
            bar.setOrientation(LinearLayout.HORIZONTAL);
            bar.setGravity(Gravity.CENTER_VERTICAL);
            bar.setBackgroundColor(Color.parseColor("#101014"));
            int padH = dp(act, 14);
            int padV = dp(act, 8);
            bar.setPadding(padH, padV, padH, padV);

            TextView title = new TextView(act);
            title.setText("Iniciar sesión · " + (startUrl != null ? startUrl : ""));
            title.setTextColor(Color.parseColor("#F2F1EE"));
            title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14);
            title.setSingleLine(true);
            LinearLayout.LayoutParams titleLp = new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1.0f);
            titleLp.rightMargin = dp(act, 10);
            bar.addView(title, titleLp);

            TextView doneBtn = makePillButton(act, "Guardar sesión y cerrar", "#1659C4", "#FFFFFF");
            doneBtn.setOnClickListener(v -> closeSession());
            bar.addView(doneBtn);

            root.addView(bar, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
            View sep = new View(act);
            sep.setBackgroundColor(Color.parseColor("#242527"));
            root.addView(sep, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 2));

            wv.setFocusable(true);
            wv.setFocusableInTouchMode(true);
            root.addView(wv, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1.0f));

            dlg.setContentView(root);
            Window w = dlg.getWindow();
            if (w != null) {
                w.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT);
                w.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
            }
            dlg.setOnDismissListener(d -> closeSession());
            this.signInDialog = dlg;
            dlg.show();
        }

        private void emitJsDialog(String type, String message) {
            if (!pageEnabled) {
                return;
            }
            try {
                JSONObject p = new JSONObject();
                p.put("type", type);
                p.put("message", message != null ? message : "");
                p.put("url", currentUrl);
                broadcastEvent("Page.javascriptDialogOpening", p);
            } catch (Throwable ignored) {
            }
        }

        private void recordOrigin(String url) {
            if (url == null || (!url.startsWith("http://") && !url.startsWith("https://"))) {
                return;
            }
            try {
                Uri u = Uri.parse(url);
                if (u.getScheme() != null && u.getHost() != null) {
                    String origin = u.getScheme() + "://" + u.getHost() + (u.getPort() > 0 ? ":" + u.getPort() : "");
                    visitedOrigins.add(origin);
                }
            } catch (Throwable ignored) {
            }
        }

        private void restoreSavedCookies(CookieManager cm, File file) {
            try (FileInputStream fis = new FileInputStream(file)) {
                ByteArrayOutputStream bos = new ByteArrayOutputStream();
                byte[] buf = new byte[8192];
                int n;
                while ((n = fis.read(buf)) > 0) {
                    bos.write(buf, 0, n);
                }
                JSONObject obj = new JSONObject(new String(bos.toByteArray(), StandardCharsets.UTF_8));
                JSONArray items = obj.optJSONArray("origins");
                if (items != null) {
                    for (int i = 0; i < items.length(); i++) {
                        JSONObject entry = items.getJSONObject(i);
                        String origin = entry.optString("origin", "");
                        String rawCookie = entry.optString("cookies", "");
                        if (!origin.isEmpty() && !rawCookie.isEmpty()) {
                            visitedOrigins.add(origin);
                            for (String pair : rawCookie.split(";")) {
                                String trimmed = pair.trim();
                                if (!trimmed.isEmpty()) {
                                    cm.setCookie(origin, trimmed);
                                }
                            }
                        }
                    }
                    if (Build.VERSION.SDK_INT >= 21) {
                        cm.flush();
                    }
                }
            } catch (Throwable t) {
                Log.w(TAG, "Failed restoring saved sign-in cookies", t);
            }
        }

        private void saveCookiesToProfile() {
            if (profileDir == null || !profileDir.isDirectory()) {
                return;
            }
            try {
                CookieManager cm = CookieManager.getInstance();
                if (Build.VERSION.SDK_INT >= 21) {
                    cm.flush();
                }
                JSONArray arr = new JSONArray();
                Set<String> snap;
                synchronized (visitedOrigins) {
                    snap = new HashSet<>(visitedOrigins);
                }
                for (String origin : snap) {
                    String c = cm.getCookie(origin);
                    if (c != null && !c.trim().isEmpty()) {
                        JSONObject item = new JSONObject();
                        item.put("origin", origin);
                        item.put("cookies", c);
                        arr.put(item);
                    }
                }
                if (arr.length() > 0) {
                    JSONObject root = new JSONObject();
                    root.put("version", 1);
                    root.put("origins", arr);
                    File out = new File(profileDir, "android_cookies.json");
                    try (FileOutputStream fos = new FileOutputStream(out)) {
                        fos.write(root.toString().getBytes(StandardCharsets.UTF_8));
                    }
                }
            } catch (Throwable t) {
                Log.w(TAG, "Failed saving cookies to profile", t);
            }
        }

        void awaitClose(long timeoutMs) {
            try {
                closedLatch.await(timeoutMs, TimeUnit.MILLISECONDS);
            } catch (InterruptedException ignored) {
            }
        }

        void closeSession() {
            if (!closed.compareAndSet(false, true)) {
                return;
            }
            sessions.remove(port);
            saveCookiesToProfile();
            try {
                serverSocket.close();
            } catch (Throwable ignored) {
            }
            if (profileDir != null) {
                File lock = new File(profileDir, "SingletonLock");
                if (lock.exists()) {
                    lock.delete();
                }
            }
            mainHandler.post(() -> {
                try {
                    if (signInDialog != null && signInDialog.isShowing()) {
                        signInDialog.dismiss();
                    }
                } catch (Throwable ignored) {
                }
                signInDialog = null;
                WebView wv = this.webView;
                this.webView = null;
                if (wv != null) {
                    try {
                        ViewGroup parent = (ViewGroup) wv.getParent();
                        if (parent != null) {
                            parent.removeView(wv);
                        }
                        wv.stopLoading();
                        wv.destroy();
                    } catch (Throwable ignored) {
                    }
                }
            });
            closedLatch.countDown();
        }

        void startAcceptLoop() {
            Thread t = new Thread(() -> {
                while (!closed.get() && !serverSocket.isClosed()) {
                    try {
                        final Socket s = serverSocket.accept();
                        Thread clientThread = new Thread(() -> handleCdpConnection(s), "cdp-ws-" + port);
                        clientThread.setDaemon(true);
                        clientThread.start();
                    } catch (Throwable e) {
                        if (!closed.get()) {
                            Log.w(TAG, "CDP accept error", e);
                        }
                    }
                }
            }, "cdp-accept-" + port);
            t.setDaemon(true);
            t.start();
        }

        private void handleCdpConnection(Socket socket) {
            try (Socket s = socket) {
                s.setTcpNoDelay(true);
                InputStream in = s.getInputStream();
                OutputStream out = new BufferedOutputStream(s.getOutputStream());
                HttpReq req = readHttpHeader(in);
                if (req == null) {
                    return;
                }
                String wsKey = req.headers.get("sec-websocket-key");
                if (wsKey != null && "websocket".equalsIgnoreCase(req.headers.get("upgrade"))) {
                    String accept = computeWsAccept(wsKey.trim());
                    String hs = "HTTP/1.1 101 Switching Protocols\r\n"
                            + "Upgrade: websocket\r\n"
                            + "Connection: Upgrade\r\n"
                            + "Sec-WebSocket-Accept: " + accept + "\r\n\r\n";
                    out.write(hs.getBytes(StandardCharsets.US_ASCII));
                    out.flush();
                    wsClients.add(out);
                    try {
                        serveWebSocketLoop(in, out);
                    } finally {
                        wsClients.remove(out);
                    }
                    return;
                }

                if ("/json/version".equals(req.path)) {
                    JSONObject v = new JSONObject();
                    v.put("Browser", "Chrome/130.0.6723.58");
                    v.put("Protocol-Version", "1.3");
                    v.put("User-Agent", DESKTOP_UA);
                    v.put("V8-Version", "13.0.245.18");
                    v.put("WebKit-Version", "537.36");
                    v.put("webSocketDebuggerUrl", "ws://127.0.0.1:" + port + "/devtools/browser/1");
                    writeHttpJson(out, 200, v.toString());
                } else if ("/json/list".equals(req.path) || "/json".equals(req.path)) {
                    JSONObject tab = new JSONObject();
                    tab.put("description", "");
                    tab.put("devtoolsFrontendUrl", "");
                    tab.put("id", "page-1");
                    tab.put("title", currentTitle);
                    tab.put("type", "page");
                    tab.put("url", currentUrl);
                    tab.put("webSocketDebuggerUrl", "ws://127.0.0.1:" + port + "/devtools/page/page-1");
                    JSONArray list = new JSONArray();
                    list.put(tab);
                    writeHttpJson(out, 200, list.toString());
                } else {
                    writeHttpJson(out, 404, "{\"error\":\"unknown endpoint\"}");
                }
            } catch (Throwable ignored) {
            }
        }

        private void serveWebSocketLoop(InputStream in, OutputStream out) throws Exception {
            ByteArrayOutputStream fragBuf = new ByteArrayOutputStream();
            int fragOpcode = 0;
            while (!closed.get()) {
                int b0 = in.read();
                if (b0 < 0) {
                    break;
                }
                int b1 = in.read();
                if (b1 < 0) {
                    break;
                }
                boolean fin = (b0 & 0x80) != 0;
                int opcode = b0 & 0x0F;
                boolean masked = (b1 & 0x80) != 0;
                long len = b1 & 0x7F;
                if (len == 126) {
                    len = ((readByteExact(in) & 0xFF) << 8) | (readByteExact(in) & 0xFF);
                } else if (len == 127) {
                    len = 0;
                    for (int i = 0; i < 8; i++) {
                        len = (len << 8) | (readByteExact(in) & 0xFFL);
                    }
                }
                if (len < 0 || len > (64L << 20)) {
                    break;
                }
                byte[] mask = new byte[4];
                if (masked) {
                    readFully(in, mask, 4);
                }
                byte[] payload = new byte[(int) len];
                if (len > 0) {
                    readFully(in, payload, (int) len);
                    if (masked) {
                        for (int i = 0; i < payload.length; i++) {
                            payload[i] ^= mask[i & 3];
                        }
                    }
                }
                if (opcode == 0x8) { // CLOSE
                    sendWsFrame(out, 0x8, new byte[0]);
                    break;
                } else if (opcode == 0x9) { // PING
                    sendWsFrame(out, 0xA, payload);
                    continue;
                } else if (opcode == 0xA) { // PONG
                    continue;
                } else if (opcode == 0x1 || opcode == 0x2) {
                    fragOpcode = opcode;
                    fragBuf.reset();
                    fragBuf.write(payload);
                    if (fin) {
                        onCdpMessage(out, new String(fragBuf.toByteArray(), StandardCharsets.UTF_8));
                        fragBuf.reset();
                    }
                } else if (opcode == 0x0) {
                    fragBuf.write(payload);
                    if (fin && fragOpcode == 0x1) {
                        onCdpMessage(out, new String(fragBuf.toByteArray(), StandardCharsets.UTF_8));
                        fragBuf.reset();
                    }
                }
            }
        }

        private void broadcastEvent(String method, JSONObject params) {
            try {
                JSONObject ev = new JSONObject();
                ev.put("method", method);
                ev.put("params", params != null ? params : new JSONObject());
                byte[] utf8 = ev.toString().getBytes(StandardCharsets.UTF_8);
                List<OutputStream> targets;
                synchronized (wsClients) {
                    targets = new ArrayList<>(wsClients);
                }
                for (OutputStream out : targets) {
                    try {
                        sendWsFrame(out, 0x1, utf8);
                    } catch (Throwable ignored) {
                    }
                }
            } catch (Throwable ignored) {
            }
        }

        private void onCdpMessage(OutputStream out, String text) {
            long id = -1;
            try {
                JSONObject msg = new JSONObject(text);
                id = msg.optLong("id", -1);
                String method = msg.optString("method", "");
                JSONObject params = msg.optJSONObject("params");
                if (params == null) {
                    params = new JSONObject();
                }
                JSONObject result = dispatchCdpMethod(method, params);
                JSONObject reply = new JSONObject();
                reply.put("id", id);
                reply.put("result", result);
                sendWsFrame(out, 0x1, reply.toString().getBytes(StandardCharsets.UTF_8));
            } catch (CdpRpcException rpcErr) {
                try {
                    JSONObject errObj = new JSONObject();
                    errObj.put("code", rpcErr.code);
                    errObj.put("message", rpcErr.getMessage());
                    JSONObject reply = new JSONObject();
                    reply.put("id", id);
                    reply.put("error", errObj);
                    sendWsFrame(out, 0x1, reply.toString().getBytes(StandardCharsets.UTF_8));
                } catch (Throwable ignored) {
                }
            } catch (Throwable t) {
                try {
                    JSONObject errObj = new JSONObject();
                    errObj.put("code", -32000);
                    errObj.put("message", t.getMessage() != null ? t.getMessage() : "CDP internal error");
                    JSONObject reply = new JSONObject();
                    reply.put("id", id);
                    reply.put("error", errObj);
                    sendWsFrame(out, 0x1, reply.toString().getBytes(StandardCharsets.UTF_8));
                } catch (Throwable ignored) {
                }
            }
        }

        private JSONObject dispatchCdpMethod(String method, JSONObject params) throws Exception {
            switch (method) {
                case "Page.enable":
                    pageEnabled = true;
                    return new JSONObject();
                case "Page.disable":
                    pageEnabled = false;
                    return new JSONObject();
                case "Runtime.enable":
                    runtimeEnabled = true;
                    return new JSONObject();
                case "Runtime.disable":
                    runtimeEnabled = false;
                    return new JSONObject();
                case "Network.enable":
                    networkEnabled = true;
                    return new JSONObject();
                case "Network.disable":
                    networkEnabled = false;
                    return new JSONObject();
                case "Log.enable":
                    logEnabled = true;
                    return new JSONObject();
                case "Log.disable":
                    logEnabled = false;
                    return new JSONObject();
                case "DOM.enable":
                case "DOM.disable":
                case "CSS.enable":
                case "CSS.disable":
                case "Security.enable":
                case "Security.disable":
                case "Performance.enable":
                case "Performance.disable":
                case "Emulation.setEmulatedMedia":
                case "Emulation.setTimezoneOverride":
                case "Emulation.setLocaleOverride":
                case "Emulation.clearDeviceMetricsOverride":
                case "Page.handleJavaScriptDialog":
                case "Network.setCacheDisabled":
                case "Network.setExtraHTTPHeaders":
                    return new JSONObject();

                case "Emulation.setUserAgentOverride": {
                    final String ua = params.optString("userAgent", DESKTOP_UA);
                    runOnUiSync(() -> {
                        if (webView != null) {
                            webView.getSettings().setUserAgentString(ua);
                        }
                    }, 5_000);
                    return new JSONObject();
                }

                case "Emulation.setDeviceMetricsOverride": {
                    final int w = Math.max(320, Math.min(3840, params.optInt("width", 1440)));
                    final int h = Math.max(320, Math.min(4000, params.optInt("height", 900)));
                    final boolean mobile = params.optBoolean("mobile", w < 600);
                    runOnUiSync(() -> applyViewportOnUi(w, h, mobile), 8_000);
                    return new JSONObject();
                }

                case "Page.navigate": {
                    final String url = params.optString("url", "about:blank");
                    lastLoadError = null;
                    final CountDownLatch latch = new CountDownLatch(1);
                    navLatch = latch;
                    runOnUiSync(() -> {
                        if (webView != null) {
                            currentUrl = url;
                            recordOrigin(url);
                            webView.loadUrl(url);
                        } else {
                            latch.countDown();
                        }
                    }, 8_000);
                    // Allow fast connection failures to report errorText directly while Page.loadEventFired
                    // is also emitted asynchronously over WebSocket.
                    latch.await(300, TimeUnit.MILLISECONDS);
                    JSONObject res = new JSONObject();
                    res.put("frameId", "frame-1");
                    if (lastLoadError != null && !lastLoadError.isEmpty()) {
                        res.put("errorText", lastLoadError);
                    }
                    return res;
                }

                case "Page.reload": {
                    runOnUiSync(() -> {
                        if (webView != null) {
                            webView.reload();
                        }
                    }, 5_000);
                    return new JSONObject();
                }

                case "Runtime.evaluate": {
                    String expr = params.optString("expression", "null");
                    boolean awaitPromise = params.optBoolean("awaitPromise", false);
                    return evaluateInWebView(expr, awaitPromise);
                }

                case "DOM.getDocument": {
                    JSONObject root = new JSONObject();
                    root.put("nodeId", 1);
                    root.put("backendNodeId", 1);
                    root.put("nodeType", 9);
                    root.put("nodeName", "#document");
                    root.put("localName", "");
                    root.put("nodeValue", "");
                    JSONObject out = new JSONObject();
                    out.put("root", root);
                    return out;
                }

                case "DOM.getOuterHTML": {
                    JSONObject ev = evaluateInWebView("document.documentElement ? document.documentElement.outerHTML : ''", false);
                    String html = "";
                    JSONObject r = ev.optJSONObject("result");
                    if (r != null) {
                        html = r.optString("value", "");
                    }
                    JSONObject out = new JSONObject();
                    out.put("outerHTML", html);
                    return out;
                }

                case "Page.captureScreenshot": {
                    JSONObject clip = params.optJSONObject("clip");
                    return captureScreenshotPng(clip);
                }

                case "Input.dispatchKeyEvent": {
                    final String type = params.optString("type", "");
                    final String key = params.optString("key", "");
                    if ("Escape".equals(key)) {
                        if ("keyDown".equals(type)) {
                            evaluateInWebView(
                                    "(() => { const t = document.activeElement || document.body || document; "
                                            + "t.dispatchEvent(new KeyboardEvent('keydown', {key:'Escape', code:'Escape', keyCode:27, bubbles:true})); "
                                            + "for (const d of document.querySelectorAll('dialog[open]')) { try { d.close(); } catch(e){} } return true; })()",
                                    false);
                        } else if ("keyUp".equals(type)) {
                            evaluateInWebView(
                                    "(() => { const t = document.activeElement || document.body || document; "
                                            + "t.dispatchEvent(new KeyboardEvent('keyup', {key:'Escape', code:'Escape', keyCode:27, bubbles:true})); return true; })()",
                                    false);
                        }
                    }
                    return new JSONObject();
                }

                case "Target.createTarget": {
                    JSONObject out = new JSONObject();
                    out.put("targetId", "page-1");
                    return out;
                }

                case "Target.closeTarget": {
                    JSONObject out = new JSONObject();
                    out.put("success", true);
                    return out;
                }

                case "Browser.close": {
                    new Thread(this::closeSession, "cdp-browser-close").start();
                    return new JSONObject();
                }

                case "Browser.getVersion": {
                    JSONObject out = new JSONObject();
                    out.put("protocolVersion", "1.3");
                    out.put("product", "Chrome/130.0.6723.58");
                    out.put("userAgent", DESKTOP_UA);
                    out.put("jsVersion", "13.0.245.18");
                    return out;
                }

                default:
                    throw new CdpRpcException(-32601, "Method not found: " + method);
            }
        }

        private void applyViewportOnUi(int w, int h, boolean mobile) {
            viewportW = w;
            viewportH = h;
            WebView wv = this.webView;
            if (wv == null) {
                return;
            }
            wv.getSettings().setUserAgentString(mobile ? MOBILE_UA : DESKTOP_UA);
            if (headless) {
                ViewGroup.LayoutParams lp = wv.getLayoutParams();
                if (lp != null) {
                    lp.width = w;
                    lp.height = h;
                    wv.setLayoutParams(lp);
                }
                wv.measure(
                        View.MeasureSpec.makeMeasureSpec(w, View.MeasureSpec.EXACTLY),
                        View.MeasureSpec.makeMeasureSpec(h, View.MeasureSpec.EXACTLY));
                wv.layout(0, 0, w, h);
            }
        }

        private JSONObject evaluateInWebView(final String expression, final boolean awaitPromise) throws Exception {
            final String evalId = "ev-" + nextEvalId.getAndIncrement();
            final EvalResult slot = new EvalResult();
            pendingScripts.put(evalId, expression);
            evalResults.put(evalId, slot);

            final String runner = "(async () => {"
                    + "try {"
                    + "  const __src = __craftCdp.takeScript('" + evalId + "');"
                    + "  let __val = (0, eval)(__src);"
                    + (awaitPromise ? "  if (__val && typeof __val.then === 'function') { __val = await __val; }" : "")
                    + "  const __t = typeof __val;"
                    + "  __craftCdp.onResult('" + evalId + "', JSON.stringify({type: __t, value: __val === undefined ? null : __val}), '');"
                    + "} catch (err) {"
                    + "  __craftCdp.onResult('" + evalId + "', '', String((err && (err.stack || err.message)) || err));"
                    + "}"
                    + "})()";

            mainHandler.post(() -> {
                WebView wv = this.webView;
                if (wv == null) {
                    slot.fail("WebView closed");
                    return;
                }
                wv.evaluateJavascript(runner, null);
            });

            if (!slot.latch.await(35, TimeUnit.SECONDS)) {
                pendingScripts.remove(evalId);
                evalResults.remove(evalId);
                throw new IOException("Runtime.evaluate timed out");
            }
            pendingScripts.remove(evalId);
            evalResults.remove(evalId);

            JSONObject out = new JSONObject();
            if (slot.error != null && !slot.error.isEmpty()) {
                JSONObject ex = new JSONObject();
                ex.put("text", slot.error);
                JSONObject inner = new JSONObject();
                inner.put("description", slot.error);
                ex.put("exception", inner);
                out.put("exceptionDetails", ex);
                JSONObject res = new JSONObject();
                res.put("type", "object");
                out.put("result", res);
                return out;
            }
            JSONObject parsed = (slot.okJson != null && !slot.okJson.isEmpty())
                    ? new JSONObject(slot.okJson)
                    : new JSONObject().put("type", "undefined");
            out.put("result", parsed);
            return out;
        }

        private JSONObject captureScreenshotPng(JSONObject clip) throws Exception {
            final int reqX = clip != null ? Math.max(0, clip.optInt("x", 0)) : 0;
            final int reqY = clip != null ? Math.max(0, clip.optInt("y", 0)) : 0;
            final int reqW = clip != null ? Math.max(1, clip.optInt("width", viewportW)) : viewportW;
            final int reqH = clip != null ? Math.max(1, clip.optInt("height", viewportH)) : viewportH;

            // Cap bitmap allocation safely to <= 64 MiB (width * height * 4) so huge pages never OOM Android.
            final int safeW = Math.min(reqW, 3840);
            final int maxSafeH = Math.max(320, Math.min(8192, (16 * 1024 * 1024) / Math.max(1, safeW)));
            final int safeH = Math.min(reqH, maxSafeH);

            final byte[][] pngHolder = new byte[1][];
            final Throwable[] errHolder = new Throwable[1];
            runOnUiSync(() -> {
                try {
                    WebView wv = this.webView;
                    if (wv == null) {
                        throw new IllegalStateException("WebView closed");
                    }
                    if (headless) {
                        int targetH = Math.max(viewportH, reqY + safeH);
                        wv.measure(
                                View.MeasureSpec.makeMeasureSpec(safeW, View.MeasureSpec.EXACTLY),
                                View.MeasureSpec.makeMeasureSpec(targetH, View.MeasureSpec.EXACTLY));
                        wv.layout(0, 0, safeW, targetH);
                    }
                    Bitmap bmp = Bitmap.createBitmap(safeW, safeH, Bitmap.Config.ARGB_8888);
                    try {
                        Canvas canvas = new Canvas(bmp);
                        canvas.drawColor(Color.WHITE);
                        canvas.save();
                        canvas.translate(-reqX, -reqY);
                        wv.draw(canvas);
                        canvas.restore();
                        ByteArrayOutputStream bos = new ByteArrayOutputStream(131072);
                        bmp.compress(Bitmap.CompressFormat.PNG, 100, bos);
                        pngHolder[0] = bos.toByteArray();
                    } finally {
                        bmp.recycle();
                    }
                    if (headless) {
                        wv.measure(
                                View.MeasureSpec.makeMeasureSpec(viewportW, View.MeasureSpec.EXACTLY),
                                View.MeasureSpec.makeMeasureSpec(viewportH, View.MeasureSpec.EXACTLY));
                        wv.layout(0, 0, viewportW, viewportH);
                    }
                } catch (Throwable t) {
                    errHolder[0] = t;
                }
            }, 20_000);

            if (errHolder[0] != null) {
                throw new IOException("Screenshot failed: " + errHolder[0].getMessage(), errHolder[0]);
            }
            String b64 = Base64.encodeToString(pngHolder[0], Base64.NO_WRAP);
            JSONObject out = new JSONObject();
            out.put("data", b64);
            return out;
        }
    }

    private static final class EvalResult {
        final CountDownLatch latch = new CountDownLatch(1);
        volatile String okJson;
        volatile String error;

        void ok(String json) {
            this.okJson = json;
            latch.countDown();
        }

        void fail(String err) {
            this.error = err;
            latch.countDown();
        }
    }

    private static final class JsEvalBridge {
        private final CdpSession session;

        JsEvalBridge(CdpSession session) {
            this.session = session;
        }

        @JavascriptInterface
        public String takeScript(String id) {
            String s = session.pendingScripts.get(id);
            return s != null ? s : "null";
        }

        @JavascriptInterface
        public void onResult(String id, String okJson, String errText) {
            EvalResult slot = session.evalResults.get(id);
            if (slot == null) {
                return;
            }
            if (errText != null && !errText.isEmpty()) {
                slot.fail(errText);
            } else {
                slot.ok(okJson);
            }
        }
    }

    private static final class CdpRpcException extends Exception {
        final int code;

        CdpRpcException(int code, String message) {
            super(message);
            this.code = code;
        }
    }

    // -----------------------------------------------------------------------------------------
    // HTTP + WebSocket helpers + UI utilities
    // -----------------------------------------------------------------------------------------

    private void runOnUiSync(final Runnable r, long timeoutMs) throws InterruptedException {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            r.run();
            return;
        }
        final CountDownLatch latch = new CountDownLatch(1);
        mainHandler.post(() -> {
            try {
                r.run();
            } finally {
                latch.countDown();
            }
        });
        latch.await(timeoutMs, TimeUnit.MILLISECONDS);
    }

    static TextView makePillButton(Activity act, String label, String bgHex, String fgHex) {
        TextView tv = new TextView(act);
        tv.setText(label);
        tv.setTextColor(Color.parseColor(fgHex));
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        int ph = dp(act, 12);
        int pv = dp(act, 6);
        tv.setPadding(ph, pv, ph, pv);
        GradientDrawable gd = new GradientDrawable();
        gd.setColor(Color.parseColor(bgHex));
        gd.setCornerRadius(dp(act, 8));
        gd.setStroke(1, Color.parseColor("#343436"));
        tv.setBackground(gd);
        return tv;
    }

    static int dp(Activity act, int v) {
        return (int) (v * act.getResources().getDisplayMetrics().density + 0.5f);
    }

    private static final class HttpReq {
        String method;
        String path;
        String query;
        final Map<String, String> headers = new HashMap<>();
    }

    private static HttpReq readHttpHeader(InputStream in) throws IOException {
        ByteArrayOutputStream bos = new ByteArrayOutputStream();
        int state = 0;
        while (bos.size() < 32768) {
            int b = in.read();
            if (b < 0) {
                return null;
            }
            bos.write(b);
            if ((state == 0 || state == 2) && b == '\r') {
                state++;
            } else if ((state == 1 || state == 3) && b == '\n') {
                state++;
                if (state == 4) {
                    break;
                }
            } else {
                state = 0;
            }
        }
        String head = new String(bos.toByteArray(), StandardCharsets.ISO_8859_1);
        String[] lines = head.split("\r\n");
        if (lines.length == 0) {
            return null;
        }
        String[] parts = lines[0].split(" ");
        if (parts.length < 2) {
            return null;
        }
        HttpReq req = new HttpReq();
        req.method = parts[0].trim();
        String full = parts[1].trim();
        int qIdx = full.indexOf('?');
        if (qIdx >= 0) {
            req.path = full.substring(0, qIdx);
            req.query = full.substring(qIdx + 1);
        } else {
            req.path = full;
            req.query = "";
        }
        for (int i = 1; i < lines.length; i++) {
            int c = lines[i].indexOf(':');
            if (c > 0) {
                req.headers.put(lines[i].substring(0, c).trim().toLowerCase(), lines[i].substring(c + 1).trim());
            }
        }
        return req;
    }

    private static Map<String, String> parseQuery(String query) {
        Map<String, String> out = new HashMap<>();
        if (query == null || query.isEmpty()) {
            return out;
        }
        for (String pair : query.split("&")) {
            if (pair.isEmpty()) {
                continue;
            }
            int eq = pair.indexOf('=');
            try {
                if (eq >= 0) {
                    out.put(
                            URLDecoder.decode(pair.substring(0, eq), "UTF-8"),
                            URLDecoder.decode(pair.substring(eq + 1), "UTF-8"));
                } else {
                    out.put(URLDecoder.decode(pair, "UTF-8"), "");
                }
            } catch (Throwable ignored) {
            }
        }
        return out;
    }

    private static int parseInt(String s, int def) {
        if (s == null || s.isEmpty()) {
            return def;
        }
        try {
            return Integer.parseInt(s.trim());
        } catch (NumberFormatException e) {
            return def;
        }
    }

    private static void writeHttpJson(OutputStream out, int status, String json) throws IOException {
        byte[] body = json.getBytes(StandardCharsets.UTF_8);
        String reason = status == 200 ? "OK" : (status == 404 ? "Not Found" : "Error");
        String head = "HTTP/1.1 " + status + " " + reason + "\r\n"
                + "Content-Type: application/json; charset=utf-8\r\n"
                + "Content-Length: " + body.length + "\r\n"
                + "Connection: close\r\n\r\n";
        out.write(head.getBytes(StandardCharsets.US_ASCII));
        out.write(body);
        out.flush();
    }

    private static String computeWsAccept(String key) throws Exception {
        MessageDigest sha1 = MessageDigest.getInstance("SHA-1");
        byte[] digest = sha1.digest((key + WS_GUID).getBytes(StandardCharsets.US_ASCII));
        return Base64.encodeToString(digest, Base64.NO_WRAP);
    }

    private static synchronized void sendWsFrame(OutputStream out, int opcode, byte[] payload) throws IOException {
        synchronized (out) {
            out.write(0x80 | (opcode & 0x0F));
            int len = payload != null ? payload.length : 0;
            if (len < 126) {
                out.write(len);
            } else if (len <= 65535) {
                out.write(126);
                out.write((len >> 8) & 0xFF);
                out.write(len & 0xFF);
            } else {
                out.write(127);
                long l = len;
                for (int i = 7; i >= 0; i--) {
                    out.write((int) ((l >> (8 * i)) & 0xFF));
                }
            }
            if (len > 0) {
                out.write(payload);
            }
            out.flush();
        }
    }

    private static int readByteExact(InputStream in) throws IOException {
        int b = in.read();
        if (b < 0) {
            throw new EOFException();
        }
        return b;
    }

    private static void readFully(InputStream in, byte[] buf, int len) throws IOException {
        int off = 0;
        while (off < len) {
            int n = in.read(buf, off, len - off);
            if (n < 0) {
                throw new EOFException();
            }
            off += n;
        }
    }
}
