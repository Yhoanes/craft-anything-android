package com.ca.ide.update;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;

import java.io.File;
import java.io.FileNotFoundException;

/**
 * Minimal read-only ContentProvider that exposes the staged OTA update APK
 * ({@code update.apk}) and verified managed engine APKs (such as {@code Godot_v4.4.1-stable_android_editor.apk}
 * via {@code external.apk}) to Android's system PackageInstaller without AndroidX.
 */
public final class UpdateApkProvider extends ContentProvider {

    private static final String MIME_APK = "application/vnd.android.package-archive";
    private static volatile File externalApkFile;

    public static Uri buildUpdateUri(Context context) {
        return Uri.parse("content://" + context.getPackageName() + ".updateprovider/update.apk");
    }

    public static Uri buildExternalUri(Context context, File apkFile) {
        externalApkFile = apkFile;
        return Uri.parse("content://" + context.getPackageName() + ".updateprovider/external.apk");
    }

    private File resolveTargetApk(Context ctx, Uri uri) {
        String path = uri != null ? uri.getPath() : null;
        if (path != null && path.endsWith("/external.apk")) {
            File ext = externalApkFile;
            if (ext != null && ext.isFile()) {
                try {
                    String canon = ext.getCanonicalPath();
                    String filesRoot = ctx.getFilesDir().getCanonicalPath();
                    String cacheRoot = ctx.getCacheDir().getCanonicalPath();
                    if (canon.startsWith(filesRoot) || canon.startsWith(cacheRoot)) {
                        return ext;
                    }
                } catch (Throwable ignored) {
                }
            }
        }
        return AppUpdateManager.getStagedApkFile(ctx);
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    @Override
    public String getType(Uri uri) {
        return MIME_APK;
    }

    @Override
    public Cursor query(Uri uri, String[] projection, String selection,
                        String[] selectionArgs, String sortOrder) {
        Context ctx = getContext();
        if (ctx == null) {
            return null;
        }
        File apk = resolveTargetApk(ctx, uri);
        String[] cols = projection != null && projection.length > 0
                ? projection
                : new String[]{OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE};
        MatrixCursor cursor = new MatrixCursor(cols, 1);
        Object[] row = new Object[cols.length];
        for (int i = 0; i < cols.length; i++) {
            String col = cols[i];
            if (OpenableColumns.DISPLAY_NAME.equals(col)) {
                row[i] = apk.getName();
            } else if (OpenableColumns.SIZE.equals(col)) {
                row[i] = apk.isFile() ? apk.length() : 0L;
            } else {
                row[i] = null;
            }
        }
        cursor.addRow(row);
        return cursor;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (mode != null && !"r".equals(mode)) {
            throw new SecurityException("UpdateApkProvider is read-only");
        }
        Context ctx = getContext();
        if (ctx == null) {
            throw new FileNotFoundException("No context");
        }
        File apk = resolveTargetApk(ctx, uri);
        if (!apk.isFile() || apk.length() <= 0L) {
            throw new FileNotFoundException("Staged APK not found");
        }
        return ParcelFileDescriptor.open(apk, ParcelFileDescriptor.MODE_READ_ONLY);
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        throw new UnsupportedOperationException("Read-only provider");
    }

    @Override
    public int delete(Uri uri, String selection, String[] selectionArgs) {
        throw new UnsupportedOperationException("Read-only provider");
    }

    @Override
    public int update(Uri uri, ContentValues values, String selection, String[] selectionArgs) {
        throw new UnsupportedOperationException("Read-only provider");
    }
}
