# gpui_platform_android

Android backend for GPUI (Android 11 and later). Added by the Neuron fork; the rest of this
repository only changed where it lists its platforms, and in `gpui_renderer_wgpu/src/system_fonts.rs`
(Android's fonts), `gpui/src/text_system.rs` (Roboto as a fallback), `gpui/src/gpui.rs` (its queue) and, for touch,
`gpui/src/window.rs`, `gpui/src/gestures.rs`, `gpui/src/elements/div.rs` and `gpui/src/elements/list.rs`.

## An application

- A `cdylib` that defines

  ```rust
  #[unsafe(no_mangle)]
  fn gpui_android_main() {
      let app = gpui_platform::application();
      // the application lives as long as the process
      std::mem::forget(app.run_embedded(|cx| { /* open one window */ }));
  }
  ```

- The classes in `java/`, compiled into the APK.
- A manifest whose activity is `dev.gpui.android.GpuiActivity`, with
  - `<meta-data android:name="dev.gpui.lib" android:value="library_name" />`
  - `android:configChanges="orientation|screenSize|smallestScreenSize|screenLayout|density|fontScale|keyboard|keyboardHidden|navigation|uiMode|locale|layoutDirection|colorMode"`
  - `android:windowSoftInputMode="adjustResize"` and, on the application,
    `android:enableOnBackInvokedCallback="false"`.

The window covers the whole screen: keep content clear of `Window::insets()` (bars, notch,
keyboard). The back button arrives as a key named `back`; unhandled, it leaves the application.

## Not done yet

File pickers, images in the clipboard, notifications, credentials, a second window, mice.
