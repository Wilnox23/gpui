//! The two directions of the Java layer. Everything here runs on Android's UI thread.

use std::{cell::RefCell, path::PathBuf, ptr::NonNull, sync::Arc, sync::OnceLock};

use gpui::{
    AppLifecyclePhase, Corners, DevicePixels, Edges, Keystroke, Pixels, TouchPhase, WindowInsets,
    px, size,
};
use jni::{
    JNIEnv, JavaVM,
    objects::{GlobalRef, JClass, JIntArray, JObject, JString, JValue},
    sys::{jboolean, jfloat, jint, jstring},
};

use crate::{
    keys, logger,
    platform::{Config, Shared, call},
    window::{NativeWindow, Surface},
};

unsafe extern "Rust" {
    fn gpui_android_main();
}

static VM: OnceLock<JavaVM> = OnceLock::new();
static DIRECTORIES: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();

thread_local! {
    static ACTIVITY: RefCell<Option<GlobalRef>> = const { RefCell::new(None) };
    static STARTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The application's private storage.
pub fn files_dir() -> Option<PathBuf> {
    DIRECTORIES.get().map(|(files, _)| files.clone())
}

/// Storage Android may empty at any time.
pub fn cache_dir() -> Option<PathBuf> {
    DIRECTORIES.get().map(|(_, cache)| cache.clone())
}

// Rust to Java

fn java<R>(f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<R>) -> Option<R> {
    let mut env = VM.get()?.get_env().ok()?;
    let activity = ACTIVITY.with(|activity| activity.borrow().clone())?;
    let result = env.with_local_frame(8, |env| f(env, activity.as_obj()));
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
    result
        .inspect_err(|error| log::error!("Java call failed: {error}"))
        .ok()
}

fn send(method: &str) {
    java(|env, activity| env.call_method(activity, method, "()V", &[]).map(drop));
}

fn send_text(method: &str, text: &str) {
    java(|env, activity| {
        let text = env.new_string(text)?;
        env.call_method(
            activity,
            method,
            "(Ljava/lang/String;)V",
            &[JValue::Object(&text)],
        )
        .map(drop)
    });
}

pub(crate) fn show_keyboard() {
    send("showKeyboard");
}

pub(crate) fn hide_keyboard() {
    send("hideKeyboard");
}

/// Tells the keyboard to read the focused field again, once GPUI is done updating.
pub(crate) fn input_changed() {
    send("inputChanged");
}

pub(crate) fn finish() {
    send("finishAndRemoveTask");
}

pub(crate) fn move_to_back() {
    send("moveToBack");
}

pub(crate) fn set_bars(light: bool) {
    java(|env, activity| {
        env.call_method(activity, "setBars", "(Z)V", &[JValue::Bool(light.into())])
            .map(drop)
    });
}

pub(crate) fn open_url(url: &str) {
    send_text("openUrl", url);
}

pub(crate) fn write_clipboard(text: &str) {
    send_text("writeClipboard", text);
}

pub(crate) fn read_clipboard() -> Option<String> {
    java(|env, activity| {
        let text = env
            .call_method(activity, "readClipboard", "()Ljava/lang/String;", &[])?
            .l()?;
        if text.is_null() {
            return Ok(None);
        }
        Ok(Some(env.get_string(&JString::from(text))?.into()))
    })
    .flatten()
}

// Java to Rust

fn string(env: &mut JNIEnv, text: &JString) -> String {
    env.get_string(text).map(Into::into).unwrap_or_default()
}

/// Libraries (network, DNS…) find the application through `ndk_context`, and panic without it. Called once.
fn share_context(env: &mut JNIEnv, activity: &JObject, vm: *mut jni::sys::JavaVM) {
    let context = env
        .call_method(
            activity,
            "getApplicationContext",
            "()Landroid/content/Context;",
            &[],
        )
        .and_then(|context| context.l())
        .and_then(|context| env.new_global_ref(context));
    match context {
        Ok(context) => {
            // SAFETY: the machine and the application live as long as the process, and so does the
            // reference, never released.
            unsafe {
                ndk_context::initialize_android_context(vm.cast(), context.as_raw().cast());
            }
            std::mem::forget(context);
        }
        Err(error) => {
            // A pending Java exception would break the next call.
            let _ = env.exception_clear();
            log::error!("no application context: {error}");
        }
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiActivity_nativeCreate(
    mut env: JNIEnv,
    _class: JClass,
    activity: JObject,
    files: JString,
    cache: JString,
) {
    logger::init();
    if let Ok(vm) = env.get_java_vm() {
        let vm_pointer = vm.get_java_vm_pointer();
        if VM.set(vm).is_ok() {
            share_context(&mut env, &activity, vm_pointer);
        }
    }
    let directories = (
        string(&mut env, &files).into(),
        string(&mut env, &cache).into(),
    );
    let _ = DIRECTORIES.set(directories);
    let activity = env.new_global_ref(activity).ok();
    ACTIVITY.with(|slot| *slot.borrow_mut() = activity);
}

/// Forgets a destroyed activity, unless a newer one already took its place.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiActivity_nativeDestroy(
    env: JNIEnv,
    _class: JClass,
    activity: JObject,
) {
    ACTIVITY.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|current| env.is_same_object(current, &activity).unwrap_or(false))
        {
            *slot = None;
        }
    });
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiActivity_nativeConfig(
    _env: JNIEnv,
    _class: JClass,
    density: jfloat,
    font_scale: jfloat,
    refresh_rate: jfloat,
    dark: jboolean,
) {
    let shared = Shared::get();
    let config = Config {
        density: density.max(0.5),
        font_scale,
        refresh_rate,
        dark: dark != 0,
    };
    let old = shared.config.replace(config);
    if let Some(window) = shared.window() {
        if old.dark != config.dark {
            window.appearance_changed();
        }
        if old.density != config.density {
            window.resized();
        }
    }
    set_bars(matches!(shared.appearance(), gpui::WindowAppearance::Light));
    if old.font_scale != config.font_scale {
        call(&shared.text_scale, |f| f());
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiView_nativeSurfaceChanged(
    env: JNIEnv,
    _class: JClass,
    surface: JObject,
    width: jint,
    height: jint,
) {
    // SAFETY: valid JNI handles from this very call. The returned window carries a reference.
    let window = unsafe {
        ndk_sys::ANativeWindow_fromSurface(env.get_raw().cast(), surface.as_raw().cast())
    };
    let Some(window) = NonNull::new(window) else {
        return;
    };
    // SAFETY: see above.
    let window = unsafe { NativeWindow::from_owned(window) };
    let surface = Surface {
        window: Arc::new(window),
        size: size(DevicePixels(width.max(1)), DevicePixels(height.max(1))),
    };
    let shared = Shared::get();
    let old = shared.surface.borrow_mut().replace(surface.clone());
    if let Some(window) = shared.window() {
        let same = old.is_some_and(|old| old.window.is_same(&surface.window));
        window.surface_changed(&surface, same);
    } else if !STARTED.replace(true) {
        // SAFETY: defined by the application with this very signature; see the crate's docs.
        unsafe { gpui_android_main() };
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiView_nativeSurfaceDestroyed(
    _env: JNIEnv,
    _class: JClass,
) {
    let shared = Shared::get();
    if let Some(window) = shared.window() {
        window.surface_destroyed();
    }
    shared.surface.borrow_mut().take();
}

/// `values`: the bars' and cutouts' left, top, right, bottom, the keyboard's bottom, then the
/// screen's corner radii from the top left, clockwise. All in physical pixels.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiView_nativeInsets(
    env: JNIEnv,
    _class: JClass,
    values: JIntArray,
) {
    let mut physical = [0; 9];
    if env.get_int_array_region(&values, 0, &mut physical).is_err() {
        return;
    }
    let shared = Shared::get();
    let density = shared.config.get().density;
    let [left, top, right, bottom, ime, tl, tr, br, bl] =
        physical.map(|value| -> Pixels { px(value as f32 / density) });
    let insets = WindowInsets {
        safe_area: Edges {
            top,
            right,
            bottom,
            left,
        },
        ime: Edges {
            bottom: ime,
            ..Default::default()
        },
        corner_radii: Corners {
            top_left: tl,
            top_right: tr,
            bottom_right: br,
            bottom_left: bl,
        },
    };
    if shared.insets.replace(insets.clone()) != insets
        && let Some(window) = shared.window()
    {
        window.insets_changed();
    }
}

/// `phase`: 0 started, 1 moved, 2 ended, 3 cancelled.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiView_nativeTouch(
    _env: JNIEnv,
    _class: JClass,
    phase: jint,
    pointer: jint,
    x: jfloat,
    y: jfloat,
    pressure: jfloat,
) {
    if let Some(window) = Shared::get().window() {
        let phase = match phase {
            0 => TouchPhase::Started,
            1 => TouchPhase::Moved,
            2 => TouchPhase::Ended,
            _ => TouchPhase::Cancelled,
        };
        window.touch(phase, pointer, x, y, pressure);
    }
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiView_nativeKey(
    _env: JNIEnv,
    _class: JClass,
    down: jboolean,
    code: jint,
    character: jint,
    meta: jint,
    repeated: jboolean,
) -> jboolean {
    let used = Shared::get()
        .window()
        .zip(keys::keystroke(code, character, meta))
        .is_some_and(|(window, keystroke)| window.key(down != 0, keystroke, repeated != 0));
    used.into()
}

/// An image from the keyboard or the clipboard, already copied to `path`: pasted like any other content, so that the
/// focused field decides what to do with it.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiView_nativePasteFile(
    mut env: JNIEnv,
    _class: JClass,
    path: JString,
) {
    const KEYCODE_V: jint = 50;
    const META_CTRL_ON: jint = 0x1000;
    let shared = Shared::get();
    let Some((window, paste)) = shared
        .window()
        .zip(keys::keystroke(KEYCODE_V, 0, META_CTRL_ON))
    else {
        return;
    };
    let path = PathBuf::from(string(&mut env, &path));
    shared.pasted.replace(Some(path));
    window.key(true, paste, false);
    shared.pasted.take();
}

/// Android's back button or gesture, as a key named `back`. Returns whether the app used it.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiActivity_nativeBack(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let used = Shared::get().window().is_some_and(|window| {
        let keystroke = Keystroke {
            key: "back".into(),
            ..Default::default()
        };
        window.key(true, keystroke, false)
    });
    used.into()
}

/// `phase`: 0 start, 1 resume, 2 pause, 3 stop.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiActivity_nativeLifecycle(
    _env: JNIEnv,
    _class: JClass,
    phase: jint,
) {
    let shared = Shared::get();
    let active = phase == 1;
    if shared.active.replace(active) != active
        && let Some(window) = shared.window()
    {
        window.active_changed(active);
    }
    let phase = match phase {
        0 => AppLifecyclePhase::Foreground,
        1 => AppLifecyclePhase::Active,
        2 => AppLifecyclePhase::Inactive,
        _ => AppLifecyclePhase::Background,
    };
    call(&shared.lifecycle, |f| f(phase));
}

#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiActivity_nativeLowMemory(
    _env: JNIEnv,
    _class: JClass,
) {
    call(&Shared::get().memory_warning, |f| f());
}

/// The keyboard changed its copy of the field. Returns false if it must read the field again.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiView_nativeInputSync(
    mut env: JNIEnv,
    _class: JClass,
    text: JString,
    selection_start: jint,
    selection_end: jint,
    composing_start: jint,
    composing_end: jint,
) -> jboolean {
    let Some(window) = Shared::get().window() else {
        return 0;
    };
    let text: Vec<u16> = string(&mut env, &text).encode_utf16().collect();
    let edge = |offset: jint| usize::try_from(offset).map_or(0, |offset| offset.min(text.len()));
    let range = |start: jint, end: jint| edge(start.min(end))..edge(start.max(end));
    let composing =
        (composing_start >= 0 && composing_end >= 0).then(|| range(composing_start, composing_end));
    window
        .sync_input(&text, range(selection_start, selection_end), composing)
        .into()
}

/// The focused field's text, null without one. Fills `state` as `WindowState::input_state` says.
#[unsafe(no_mangle)]
extern "system" fn Java_dev_gpui_android_GpuiView_nativeInputState(
    env: JNIEnv,
    _class: JClass,
    state: JIntArray,
) -> jstring {
    let Some((text, values)) = Shared::get()
        .window()
        .and_then(|window| window.input_state())
    else {
        return std::ptr::null_mut();
    };
    if env.set_int_array_region(&state, 0, &values).is_err() {
        return std::ptr::null_mut();
    }
    env.new_string(String::from_utf16_lossy(&text))
        .map_or(std::ptr::null_mut(), |text| text.into_raw())
}
