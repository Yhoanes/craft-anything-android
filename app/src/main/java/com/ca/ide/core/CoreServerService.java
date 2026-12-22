package com.ca.ide.core;

import android.app.Service;
import android.content.Intent;
import android.os.IBinder;

import com.ca.ide.shell.ShizukuBridge;

/**
 * Lightweight foreground keep-alive service for Craft Anything on Android.
 * Prevents HyperOS / Android 14+ from freezing or killing in-process Rust downloads
 * (Ghidra, OpenJDK 21, Rust, Godot 4, OTA) or autonomous AI builds when the screen turns off.
 */
public final class CoreServerService extends Service {

    public static final String EXTRA_KEEP_ALIVE_ONLY = "keep_alive_only";
    public static final String EXTRA_WORK_LABEL = "work_label";
    public static final String EXTRA_STOP = "stop_keep_alive";

    private static volatile CoreServerService runningInstance;
    private static volatile boolean stopRequested = false;

    private WakeLockHolder wakeLock;

    public static void markActive() {
        stopRequested = false;
    }

    public static void requestGracefulStop() {
        stopRequested = true;
        CoreServerService inst = runningInstance;
        if (inst != null) {
            inst.stopSelfSafely();
        }
    }

    private void stopSelfSafely() {
        try {
            stopForeground(true);
        } catch (Throwable ignored) {
        }
        try {
            stopSelf();
        } catch (Throwable ignored) {
        }
    }

    @Override
    public void onCreate() {
        super.onCreate();
        runningInstance = this;
        ForegroundNotification.start(this);
        wakeLock = new WakeLockHolder();
        wakeLock.acquire(this);
        new ShizukuBridge(this).applyBackgroundSurvivabilityTweaksAsync();
        if (stopRequested) {
            stopSelfSafely();
        }
    }

    @Override
    public void onDestroy() {
        if (runningInstance == this) {
            runningInstance = null;
        }
        if (wakeLock != null) {
            wakeLock.release();
        }
        super.onDestroy();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String label = intent != null ? intent.getStringExtra(EXTRA_WORK_LABEL) : null;
        ForegroundNotification.start(this, (label != null && !label.isEmpty()) ? label : null);
        boolean stopIntent = intent != null && intent.getBooleanExtra(EXTRA_STOP, false);
        if (stopIntent || stopRequested) {
            stopSelfSafely();
        }
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
