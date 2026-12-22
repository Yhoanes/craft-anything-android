package com.ca.ide.core;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.util.Log;

import com.ca.ide.ui.CraftNativeActivity;

import java.util.Locale;

/** Builds the low-importance ongoing notification and enters the foreground safely. */
public final class ForegroundNotification {

    private static final String TAG = "ForegroundNotification";
    public static final int NOTIFICATION_ID = 1001;
    public static final String CHANNEL_ID = "core_channel";

    private ForegroundNotification() {
    }

    private static String defaultBody() {
        try {
            String lang = Locale.getDefault().getLanguage();
            if (lang != null) {
                String low = lang.toLowerCase(Locale.ROOT);
                if (low.startsWith("ar")) {
                    return "مهمة نشطة في الخلفية";
                }
                if (low.startsWith("es")) {
                    return "Tarea activa en segundo plano";
                }
            }
        } catch (Throwable ignored) {
        }
        return "Background task active";
    }

    public static void start(Service service) {
        start(service, defaultBody());
    }

    public static void start(Service service, String statusText) {
        try {
            NotificationManager manager =
                    (NotificationManager) service.getSystemService(Service.NOTIFICATION_SERVICE);
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && manager != null) {
                NotificationChannel channel = new NotificationChannel(
                        CHANNEL_ID, "Craft Anything Background", NotificationManager.IMPORTANCE_LOW);
                manager.createNotificationChannel(channel);
            }
            String body = (statusText != null && !statusText.trim().isEmpty())
                    ? statusText.trim()
                    : defaultBody();
            Intent tapIntent = new Intent(service, CraftNativeActivity.class);
            tapIntent.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
            int piFlags = Build.VERSION.SDK_INT >= Build.VERSION_CODES.M
                    ? (PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE)
                    : PendingIntent.FLAG_UPDATE_CURRENT;
            PendingIntent pi = PendingIntent.getActivity(service, NOTIFICATION_ID, tapIntent, piFlags);

            int iconId = service.getResources().getIdentifier("ic_notification", "drawable", service.getPackageName());
            if (iconId == 0) {
                iconId = android.R.drawable.stat_notify_sync;
            }
            Notification.Builder builder = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                    ? new Notification.Builder(service, CHANNEL_ID)
                    : new Notification.Builder(service);
            Notification notification = builder
                    .setContentTitle("Craft Anything")
                    .setContentText(body)
                    .setSmallIcon(iconId)
                    .setContentIntent(pi)
                    .setOnlyAlertOnce(true)
                    .setOngoing(true)
                    .build();
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                try {
                    service.startForeground(NOTIFICATION_ID, notification,
                            ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
                } catch (Throwable typedErr) {
                    Log.w(TAG, "Typed startForeground fallback: " + typedErr.getMessage());
                    service.startForeground(NOTIFICATION_ID, notification);
                }
            } else {
                service.startForeground(NOTIFICATION_ID, notification);
            }
        } catch (Throwable t) {
            Log.w(TAG, "ForegroundNotification.start failed safely: " + t.getMessage());
        }
    }
}
