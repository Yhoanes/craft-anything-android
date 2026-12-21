package com.ca.ide.core;

import com.ca.ide.install.EnvInstaller;
import com.ca.ide.runtime.RuntimeManager;

import java.io.File;
import java.util.Map;

/** Builds the clean Android ARM64 ProcessBuilder environment for Craft Anything Host. */
public final class CoreEnvironment {

    private CoreEnvironment() {
    }

    public static void apply(RuntimeManager runtime, ProcessBuilder pb) {
        Map<String, String> env = pb.environment();
        File filesDir = runtime.appContext().getFilesDir();
        File bin = runtime.getBinDir();
        File cert = runtime.getCertFile();
        File caDir = runtime.getCraftAnythingDir();
        File appData = runtime.getAppDataDir();
        File prefix = EnvInstaller.prefix(runtime.appContext());
        File prefixBin = new File(prefix, "bin");
        File tmpDir = new File(prefix, "tmp");
        if (!tmpDir.isDirectory()) {
            tmpDir.mkdirs();
        }
        File caTmpDir = new File(tmpDir, "craft-anything");
        if (!caTmpDir.isDirectory()) {
            caTmpDir.mkdirs();
        }
        if (!caDir.isDirectory()) {
            caDir.mkdirs();
        }
        tightenPrivateDir(tmpDir);
        tightenPrivateDir(caTmpDir);
        tightenPrivateDir(caDir);

        File localBin = new File(filesDir, ".local/bin");
        if (!localBin.isDirectory()) {
            localBin.mkdirs();
        }

        env.put("HOME", filesDir.getAbsolutePath());
        env.put("PREFIX", prefix.getAbsolutePath());
        env.put("TERMUX_VERSION", "0.118.1");
        env.put("TMPDIR", tmpDir.getAbsolutePath());
        env.put("TEMP", tmpDir.getAbsolutePath());
        env.put("TMP", tmpDir.getAbsolutePath());
        env.put("HOSTNAME", "craft-anything-android");

        env.put("CRAFT_PORT", String.valueOf(runtime.getHttpsPort()));
        env.put("CRAFT_ANYTHING_CONFIG_DIR", caDir.getAbsolutePath());
        env.put("CRAFT_ANYTHING_NO_KEYCHAIN", "1");
        env.put("CRAFT_WEB_DIR", runtime.getWebDistDir().getAbsolutePath());
        env.put("CRAFT_ANDROID_HOST", "1");
        env.put("CRAFT_ANDROID_PKG", runtime.appContext().getPackageName());
        env.put("CRAFT_OAUTH_SCHEME", com.ca.ide.BuildConfig.OAUTH_SCHEME);
        env.put("CRAFT_APP_DATA_DIR", appData.getAbsolutePath());

        try {
            android.app.ActivityManager am = (android.app.ActivityManager)
                    runtime.appContext().getSystemService(android.content.Context.ACTIVITY_SERVICE);
            if (am != null) {
                android.app.ActivityManager.MemoryInfo mi = new android.app.ActivityManager.MemoryInfo();
                am.getMemoryInfo(mi);
                env.put("CRAFT_TOTAL_RAM_MB", String.valueOf(mi.totalMem / (1024L * 1024L)));
                env.put("CRAFT_AVAIL_RAM_MB", String.valueOf(mi.availMem / (1024L * 1024L)));
            }
            android.os.StatFs sf = new android.os.StatFs(filesDir.getAbsolutePath());
            env.put("CRAFT_FREE_STORAGE_MB", String.valueOf(sf.getAvailableBytes() / (1024L * 1024L)));
            env.put("CRAFT_DEVICE_MODEL", android.os.Build.MODEL != null ? android.os.Build.MODEL : "Android ARM64");
        } catch (Throwable ignored) {
        }

        String masterSecret = runtime.getGatewayToken();
        if (masterSecret != null && !masterSecret.isEmpty()) {
            env.put("CRAFT_AUTH_TOKEN", masterSecret);
        }

        File defaultWs = runtime.getDefaultWorkspaceDir();
        if (defaultWs != null && (defaultWs.isDirectory() || defaultWs.mkdirs())) {
            env.put("CRAFT_WORKSPACE", defaultWs.getAbsolutePath());
        }

        File javaHome = new File(prefix, "lib/jvm/java-21-openjdk");
        if (javaHome.isDirectory()) {
            env.put("JAVA_HOME", javaHome.getAbsolutePath());
        }
        File ghidraDir = new File(prefix, "opt/ghidra/ghidra_12.1.4_PUBLIC");
        if (ghidraDir.isDirectory()) {
            env.put("GHIDRA_INSTALL_DIR", ghidraDir.getAbsolutePath());
        }
        env.put("JDK_JAVA_OPTIONS", "-Duser.home=" + filesDir.getAbsolutePath()
                + " -Djava.io.tmpdir=" + tmpDir.getAbsolutePath());

        env.put("XDG_CONFIG_HOME", new File(filesDir, ".config").getAbsolutePath());
        env.put("XDG_DATA_HOME", new File(filesDir, ".local/share").getAbsolutePath());
        env.put("XDG_STATE_HOME", new File(filesDir, ".local/state").getAbsolutePath());
        env.put("XDG_CACHE_HOME", new File(filesDir, ".cache").getAbsolutePath());

        env.put("SSL_CERT_FILE", cert.getAbsolutePath());
        env.put("SSL_CERT_DIR", cert.getParentFile().getAbsolutePath());
        env.put("CURL_CA_BUNDLE", cert.getAbsolutePath());
        env.put("NODE_EXTRA_CA_CERTS", cert.getAbsolutePath());
        env.put("GIT_SSL_CAINFO", cert.getAbsolutePath());
        env.put("GIT_CONFIG_NOSYSTEM", "1");
        String cdpCtl = System.getenv("CRAFT_ANDROID_WEBVIEW_CTL_PORT");
        if (cdpCtl != null && !cdpCtl.isEmpty()) {
            env.put("CRAFT_ANDROID_WEBVIEW_CTL_PORT", cdpCtl);
        }
        File gitCore = new File(prefix, "libexec/git-core");
        if (gitCore.isDirectory()) {
            env.put("GIT_EXEC_PATH", gitCore.getAbsolutePath());
        }
        File gitTemplates = new File(prefix, "share/git-core/templates");
        if (gitTemplates.isDirectory()) {
            env.put("GIT_TEMPLATE_DIR", gitTemplates.getAbsolutePath());
        }

        File opensslCnf = new File(prefix, "etc/tls/openssl.cnf");
        if (opensslCnf.isFile()) {
            env.put("OPENSSL_CONF", opensslCnf.getAbsolutePath());
        }

        String basePath = bin.getAbsolutePath()
                + File.pathSeparator + prefixBin.getAbsolutePath()
                + File.pathSeparator + localBin.getAbsolutePath();
        if (javaHome.isDirectory()) {
            basePath = basePath + File.pathSeparator + new File(javaHome, "bin").getAbsolutePath();
        }
        env.put("PATH", basePath + ":/system/bin");

        env.put("SHELL", new File(bin, "bash").getAbsolutePath());
        env.put("BROWSER", new File(bin, "xdg-open").getAbsolutePath());
        env.put("TERM", "xterm-256color");
        env.put("COLORTERM", "truecolor");
        env.put("LANG", "C.UTF-8");
        env.put("RUST_LOG", "info");

        env.remove("NODE_OPTIONS");
        env.remove("LD_PRELOAD");
        env.remove("LD_LIBRARY_PATH");
    }

    /**
     * Exports the full Bionic runtime environment directly into the current JVM/NativeActivity
     * process via {@link android.system.Os#setenv} before {@code libcraft_anything_app.so} starts.
     */
    public static void exportToCurrentProcess(RuntimeManager runtime) {
        ProcessBuilder pb = new ProcessBuilder("true");
        apply(runtime, pb);
        Map<String, String> env = pb.environment();
        for (Map.Entry<String, String> entry : env.entrySet()) {
            String k = entry.getKey();
            String v = entry.getValue();
            if (k == null || v == null) {
                continue;
            }
            if ("PATH".equals(k) || "HOME".equals(k) || "PREFIX".equals(k)
                    || "TERMUX_VERSION".equals(k)
                    || "TMPDIR".equals(k) || "TEMP".equals(k) || "TMP".equals(k)
                    || "SHELL".equals(k) || "BROWSER".equals(k) || "TERM".equals(k)
                    || "COLORTERM".equals(k) || "JAVA_HOME".equals(k)
                    || "GHIDRA_INSTALL_DIR".equals(k) || "JDK_JAVA_OPTIONS".equals(k)
                    || "SSL_CERT_FILE".equals(k) || "SSL_CERT_DIR".equals(k)
                    || "CURL_CA_BUNDLE".equals(k) || "NODE_EXTRA_CA_CERTS".equals(k)
                    || "GIT_SSL_CAINFO".equals(k) || "GIT_CONFIG_NOSYSTEM".equals(k)
                    || "GIT_EXEC_PATH".equals(k) || "GIT_TEMPLATE_DIR".equals(k)
                    || "OPENSSL_CONF".equals(k) || "RUST_LOG".equals(k)
                    || k.startsWith("CRAFT_") || k.startsWith("XDG_")) {
                try {
                    android.system.Os.setenv(k, v, true);
                } catch (Throwable ignored) {
                }
            }
        }
        try {
            File ghidraNative = new File(runtime.getBinDir(), "ghidra-arm64");
            android.system.Os.setenv("CRAFT_GHIDRA_NATIVE_DIR", ghidraNative.getAbsolutePath(), true);
            String langTag = java.util.Locale.getDefault().toLanguageTag();
            if (langTag != null && !langTag.isEmpty()) {
                android.system.Os.setenv("CRAFT_LANG", langTag, true);
            }
        } catch (Throwable ignored) {
        }
    }

    private static void tightenPrivateDir(File dir) {
        if (dir == null || !dir.isDirectory()) {
            return;
        }
        try {
            android.system.Os.chmod(dir.getAbsolutePath(), 0700);
        } catch (Throwable ignored) {
        }
    }
}
