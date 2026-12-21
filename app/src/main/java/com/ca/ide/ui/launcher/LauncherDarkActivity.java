package com.ca.ide.ui.launcher;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Color;
import android.graphics.Typeface;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.Window;
import android.view.WindowManager;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.TextView;

import com.ca.ide.R;
import com.ca.ide.core.CoreEnvironment;
import com.ca.ide.runtime.CoreInstaller;
import com.ca.ide.runtime.RuntimeManager;
import com.ca.ide.ui.CraftNativeActivity;

import java.io.File;

/**
 * Primary launcher entry: verifies/unpacks the Bionic runtime on first boot while showing the
 * official Studio (#121316) Raven splash, exports environment variables, and opens the native
 * GPU {@link CraftNativeActivity} ({@code crates/ui-egui}).
 */
public class LauncherDarkActivity extends Activity {

    private final Handler mainHandler = new Handler(Looper.getMainLooper());

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Window window = getWindow();
        if (window != null) {
            window.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS);
            window.setStatusBarColor(0xFF101014);
            window.setNavigationBarColor(0xFF121316);
        }

        final RuntimeManager runtime = new RuntimeManager(this);
        if (CoreInstaller.isFullyUpToDate(runtime)) {
            runtime.writeNetworkConfig();
            runtime.startNetworkMonitor();
            launchNativeGui(runtime);
            return;
        }

        buildStudioBootstrapSplash();
        new Thread(() -> {
            try {
                runtime.installCore();
                runtime.installEnvSync();
                runtime.writeNetworkConfig();
                runtime.startNetworkMonitor();
            } catch (Throwable t) {
                android.util.Log.e("LauncherDarkActivity", "Bootstrap unpack error", t);
            }
            mainHandler.post(() -> launchNativeGui(runtime));
        }, "craft-bootstrap-init").start();
    }

    private void buildStudioBootstrapSplash() {
        float density = getResources().getDisplayMetrics().density;
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setGravity(Gravity.CENTER);
        root.setBackgroundColor(Color.parseColor("#121316"));

        ImageView raven = new ImageView(this);
        raven.setImageResource(R.drawable.splash_logo);
        int iconPx = (int) (116 * density);
        LinearLayout.LayoutParams iconLp = new LinearLayout.LayoutParams(iconPx, iconPx);
        iconLp.bottomMargin = (int) (20 * density);
        root.addView(raven, iconLp);

        TextView title = new TextView(this);
        title.setText("Craft Anything");
        title.setTextColor(Color.parseColor("#F2F1EE"));
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 20);
        title.setTypeface(Typeface.create("sans-serif-medium", Typeface.NORMAL));
        LinearLayout.LayoutParams titleLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        titleLp.bottomMargin = (int) (18 * density);
        root.addView(title, titleLp);

        ProgressBar spinner = new ProgressBar(this);
        int spinPx = (int) (24 * density);
        root.addView(spinner, new LinearLayout.LayoutParams(spinPx, spinPx));

        setContentView(root);
    }

    private void launchNativeGui(RuntimeManager runtime) {
        CoreEnvironment.exportToCurrentProcess(runtime);
        Intent next = new Intent(this, CraftNativeActivity.class);
        next.addFlags(Intent.FLAG_ACTIVITY_NO_ANIMATION);
        startActivity(next);
        overridePendingTransition(0, 0);
        finish();
    }
}
