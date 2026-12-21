package com.ca.ide.runtime;

import android.content.Context;
import android.os.Environment;
import android.util.Log;

import com.ca.ide.util.AtomicFileWriter;
import com.ca.ide.util.IoUtil;

import org.json.JSONObject;

import java.io.File;
import java.io.FileInputStream;
import java.io.InputStream;

/**
 * Seeds CraftAnything Android user configuration on launch:
 *  - ~/.craftanything/craftanything.json (preserving all user providers, bots, channels, and MCP servers)
 *  - ~/AGENTS.md & /storage/emulated/0/Documents/CraftAnything/AGENTS.md
 *  - ~/.craftanything/{skills,rules,plugins-hub,workspaces,models,bots}
 *  - Convenience symlinks in $HOME (~/Storage -> /storage/emulated/0, ~/Documents, ~/Projects)
 *  - ~/.gitconfig (safe.directory = *)
 */
public final class OnboardingSeeder {

    private static final String TAG = "OnboardingSeeder";

    private OnboardingSeeder() {
    }

    public static void seed(Context context, File craftanythingDir, File projectsDir, int port, String authToken) {
        try {
            File filesDir = context.getFilesDir();
            mkdirsQuiet(craftanythingDir);
            mkdirsQuiet(new File(craftanythingDir, "tmp"));
            mkdirsQuiet(projectsDir);
            mkdirsQuiet(new File(craftanythingDir, "skills"));
            mkdirsQuiet(new File(craftanythingDir, "rules"));
            mkdirsQuiet(new File(craftanythingDir, "plugins-hub"));
            mkdirsQuiet(new File(craftanythingDir, "models"));
            mkdirsQuiet(new File(craftanythingDir, "bots"));
            mkdirsQuiet(new File(filesDir, ".agents"));
            try {
                android.system.Os.chmod(craftanythingDir.getAbsolutePath(), 0700);
                android.system.Os.chmod(new File(craftanythingDir, "tmp").getAbsolutePath(), 0700);
            } catch (Throwable ignored) {
            }

            seedCraftAnythingJson(craftanythingDir, port);
            seedBundledAgentsMd(context, new File(filesDir, "AGENTS.md"));

            try {
                File extRoot = Environment.getExternalStorageDirectory();
                File defaultWs = new File(extRoot, "Documents/CraftAnything");
                if ((defaultWs.isDirectory() || defaultWs.mkdirs()) && defaultWs.canWrite()) {
                    File wsAgentsMd = new File(defaultWs, "AGENTS.md");
                    if (!wsAgentsMd.isFile()) {
                        seedBundledAgentsMd(context, wsAgentsMd);
                    }
                }
                ensureStorageSymlink(new File(filesDir, "Storage"), extRoot);
                ensureStorageSymlink(new File(filesDir, "Documents"), new File(extRoot, "Documents"));
                ensureStorageSymlink(new File(filesDir, "Projects"), defaultWs);
            } catch (Throwable ignored) {
            }

            ensureGitSafeDirectory(filesDir);
        } catch (Exception e) {
            Log.w(TAG, "OnboardingSeeder notice: " + e.getMessage());
        }
    }

    private static void seedCraftAnythingJson(File craftanythingDir, int port) {
        File cfgFile = new File(craftanythingDir, "craftanything.json");
        JSONObject root = new JSONObject();
        boolean dirty = false;

        if (cfgFile.isFile() && cfgFile.length() > 0) {
            try (FileInputStream fis = new FileInputStream(cfgFile)) {
                String raw = IoUtil.readAll(fis, "UTF-8").trim();
                if (raw.startsWith("{")) {
                    root = new JSONObject(raw);
                } else {
                    dirty = true;
                }
            } catch (Exception e) {
                Log.w(TAG, "Existing craftanything.json unreadable; leaving intact: " + e.getMessage());
                return;
            }
        } else {
            dirty = true;
        }

        try {
            JSONObject server = root.optJSONObject("server");
            if (server == null) {
                server = new JSONObject();
                root.put("server", server);
                dirty = true;
            }
            if (!server.has("port") || server.optInt("port", 0) <= 0) {
                server.put("port", port);
                dirty = true;
            }
            if (!server.has("llamaPort")) {
                server.put("llamaPort", 45269);
                dirty = true;
            }
            if (!root.has("mcp")) {
                JSONObject mcp = new JSONObject();
                mcp.put("servers", new JSONObject());
                root.put("mcp", mcp);
                dirty = true;
            }
            if (dirty) {
                AtomicFileWriter.writeText(cfgFile, root.toString(2) + "\n");
                try {
                    android.system.Os.chmod(cfgFile.getAbsolutePath(), 0600);
                } catch (Throwable ignored) {
                }
            }
        } catch (Exception e) {
            Log.w(TAG, "seedCraftAnythingJson warning: " + e.getMessage());
        }
    }

    private static void seedBundledAgentsMd(Context context, File dst) {
        try {
            if (dst.isFile() && dst.length() > 0) return;
            try (InputStream in = context.getAssets().open(RuntimePaths.SEED_ASSET + "/AGENTS.md")) {
                String content = IoUtil.readAll(in, "UTF-8");
                if (content != null && !content.isEmpty()) {
                    AtomicFileWriter.writeText(dst, content);
                }
            }
        } catch (Throwable ignored) {
        }
    }

    private static void ensureStorageSymlink(File link, File target) {
        if (target == null || !target.exists()) return;
        try {
            if (!link.exists()) {
                android.system.Os.symlink(target.getAbsolutePath(), link.getAbsolutePath());
            }
        } catch (Throwable ignored) {
        }
    }

    private static void ensureGitSafeDirectory(File filesDir) {
        File gitConfig = new File(filesDir, ".gitconfig");
        try {
            if (gitConfig.isFile()) {
                try (FileInputStream fis = new FileInputStream(gitConfig)) {
                    String content = IoUtil.readAll(fis, "UTF-8");
                    if (content != null && content.contains("directory = *")) {
                        return;
                    }
                }
            }
            String existing = "";
            if (gitConfig.isFile()) {
                try (FileInputStream fis = new FileInputStream(gitConfig)) {
                    existing = IoUtil.readAll(fis, "UTF-8");
                }
            }
            String appended = existing + (existing.endsWith("\n") || existing.isEmpty() ? "" : "\n")
                    + "[safe]\n\tdirectory = *\n";
            AtomicFileWriter.writeText(gitConfig, appended);
        } catch (Throwable ignored) {
        }
    }

    private static void mkdirsQuiet(File d) {
        if (d != null && !d.isDirectory()) {
            d.mkdirs();
        }
    }
}
