package dev.gpui.android;

import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.graphics.Color;
import android.net.Uri;
import android.os.Bundle;
import android.util.Log;
import android.view.Display;
import android.view.Window;
import android.view.WindowInsetsController;
import android.view.WindowManager;

/**
 * Hosts a GPUI application. The manifest names its library with the activity's {@code dev.gpui.lib}
 * meta-data, handles configuration changes itself (see the crate's README) and turns the
 * predictive back callback off.
 *
 * <p>The methods without callers in Java are called from Rust, on the UI thread, possibly in the
 * middle of an update: they must never call a native method before they return.
 */
public class GpuiActivity extends Activity {
    private GpuiView view;

    static native void nativeCreate(GpuiActivity activity, String files, String cache);

    static native void nativeDestroy(GpuiActivity activity);

    static native void nativeConfig(
            float density, float fontScale, float refreshRate, boolean dark);

    static native boolean nativeBack();

    static native void nativeLifecycle(int phase);

    static native void nativeLowMemory();

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        System.loadLibrary(libraryName());
        nativeCreate(this, getFilesDir().getPath(), getCacheDir().getPath());

        Window window = getWindow();
        window.setDecorFitsSystemWindows(false);
        window.setStatusBarColor(Color.TRANSPARENT);
        window.setNavigationBarColor(Color.TRANSPARENT);
        WindowManager.LayoutParams attributes = window.getAttributes();
        attributes.layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
        attributes.preferredDisplayModeId = fastestMode();
        window.setAttributes(attributes);

        view = new GpuiView(this);
        setContentView(view);
        updateConfig(getResources().getConfiguration());
        view.requestFocus();
    }

    private String libraryName() {
        try {
            ActivityInfo info =
                    getPackageManager()
                            .getActivityInfo(getComponentName(), PackageManager.GET_META_DATA);
            return info.metaData.getString("dev.gpui.lib");
        } catch (PackageManager.NameNotFoundException e) {
            throw new IllegalStateException(e);
        }
    }

    /** Many phones run applications at 60 Hz unless they ask for more. */
    private int fastestMode() {
        Display.Mode best = getDisplay().getMode();
        for (Display.Mode mode : getDisplay().getSupportedModes()) {
            if (mode.getPhysicalWidth() == best.getPhysicalWidth()
                    && mode.getPhysicalHeight() == best.getPhysicalHeight()
                    && mode.getRefreshRate() > best.getRefreshRate()) {
                best = mode;
            }
        }
        return best.getModeId();
    }

    private void updateConfig(Configuration configuration) {
        nativeConfig(
                getResources().getDisplayMetrics().density,
                configuration.fontScale,
                getDisplay().getRefreshRate(),
                configuration.isNightModeActive());
    }

    @Override
    public void onConfigurationChanged(Configuration configuration) {
        super.onConfigurationChanged(configuration);
        updateConfig(configuration);
    }

    @Override
    protected void onStart() {
        super.onStart();
        nativeLifecycle(0);
    }

    @Override
    protected void onResume() {
        super.onResume();
        nativeLifecycle(1);
    }

    @Override
    protected void onPause() {
        nativeLifecycle(2);
        super.onPause();
    }

    @Override
    protected void onStop() {
        nativeLifecycle(3);
        super.onStop();
    }

    @Override
    protected void onDestroy() {
        nativeDestroy(this);
        super.onDestroy();
    }

    @Override
    public void onLowMemory() {
        super.onLowMemory();
        nativeLowMemory();
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onBackPressed() {
        if (!nativeBack()) {
            moveToBack();
        }
    }

    // Called from Rust.

    void showKeyboard() {
        view.post(view::showKeyboard);
    }

    void hideKeyboard() {
        view.post(view::hideKeyboard);
    }

    void inputChanged() {
        view.inputChanged();
    }

    void moveToBack() {
        moveTaskToBack(true);
    }

    /** {@code lightBars}: the application is light, so the clock and battery must be dark. */
    void setBars(boolean lightBars) {
        WindowInsetsController bars = getWindow().getInsetsController();
        if (bars != null) {
            int light =
                    WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                            | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
            bars.setSystemBarsAppearance(lightBars ? light : 0, light);
        }
    }

    void openUrl(String url) {
        try {
            startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(url)));
        } catch (ActivityNotFoundException e) {
            Log.w("gpui", "nothing opens this link", e);
        }
    }

    void writeClipboard(String text) {
        clipboard().setPrimaryClip(ClipData.newPlainText(null, text));
    }

    String readClipboard() {
        ClipData clip = clipboard().getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) {
            return null;
        }
        CharSequence text = clip.getItemAt(0).coerceToText(this);
        return text == null ? null : text.toString();
    }

    private ClipboardManager clipboard() {
        return (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
    }
}
