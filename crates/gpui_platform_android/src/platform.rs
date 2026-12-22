use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::Arc,
    time::Duration,
};

use anyhow::{Result, anyhow};
use futures::channel::oneshot;
use gpui::{
    Action, ActivityGuard, AnyWindowHandle, AppLifecyclePhase, BackgroundExecutor, Bounds,
    ClipboardEntry, ClipboardItem, CursorStyle, DisplayId, DummyKeyboardMapper, ExternalPaths,
    ForegroundExecutor, GestureTuning, Keymap, Menu, MenuItem, OperatingSystem, PathPromptOptions,
    Pixels, Platform, PlatformDisplay, PlatformGestures, PlatformInfo, PlatformKeyboardLayout,
    PlatformKeyboardMapper, PlatformTarget, PlatformTextSystem, PlatformWindow, Point,
    ScrollPhysics, Task, ThermalState, WindowAppearance, WindowInsets, WindowParams, px, size,
};
use gpui_renderer_wgpu::{CosmicTextSystem, GpuContext};

use crate::{
    bridge,
    dispatcher::AndroidDispatcher,
    window::{AndroidWindow, Surface, WindowState},
};

#[derive(Clone, Copy)]
pub(crate) struct Config {
    pub(crate) density: f32,
    pub(crate) font_scale: f32,
    pub(crate) refresh_rate: f32,
    pub(crate) dark: bool,
}

/// What Java tells us, and whom to tell. Lives on the UI thread, as long as the process: Android
/// may destroy and recreate the activity under a running application.
pub(crate) struct Shared {
    pub(crate) config: Cell<Config>,
    /// What the application asked for, whatever the system uses.
    appearance: Cell<Option<WindowAppearance>>,
    pub(crate) insets: RefCell<WindowInsets>,
    pub(crate) surface: RefCell<Option<Surface>>,
    pub(crate) active: Cell<bool>,
    pub(crate) gpu_context: GpuContext,
    window: RefCell<Weak<WindowState>>,
    pub(crate) lifecycle: RefCell<Option<Box<dyn FnMut(AppLifecyclePhase)>>>,
    pub(crate) memory_warning: RefCell<Option<Box<dyn FnMut()>>>,
    pub(crate) text_scale: RefCell<Option<Box<dyn FnMut()>>>,
    /// The file being pasted: the clipboard, while its paste key runs.
    pub(crate) pasted: RefCell<Option<PathBuf>>,
}

thread_local! {
    static SHARED: Rc<Shared> = Rc::new(Shared {
        config: Cell::new(Config {
            density: 1.,
            font_scale: 1.,
            refresh_rate: 60.,
            dark: true,
        }),
        appearance: Cell::new(None),
        insets: RefCell::default(),
        surface: RefCell::default(),
        active: Cell::new(false),
        gpu_context: GpuContext::default(),
        window: RefCell::default(),
        lifecycle: RefCell::default(),
        memory_warning: RefCell::default(),
        text_scale: RefCell::default(),
        pasted: RefCell::default(),
    });
}

impl Shared {
    pub(crate) fn get() -> Rc<Self> {
        SHARED.with(Rc::clone)
    }

    pub(crate) fn window(&self) -> Option<Rc<WindowState>> {
        self.window.borrow().upgrade()
    }

    pub(crate) fn appearance(&self) -> WindowAppearance {
        if let Some(appearance) = self.appearance.get() {
            appearance
        } else if self.config.get().dark {
            WindowAppearance::Dark
        } else {
            WindowAppearance::Light
        }
    }

    pub(crate) fn display(&self) -> Rc<dyn PlatformDisplay> {
        let config = self.config.get();
        let physical = self
            .surface
            .borrow()
            .as_ref()
            .map(|surface| surface.size)
            .unwrap_or_default();
        Rc::new(Display {
            bounds: Bounds::new(
                Point::default(),
                size(
                    px(physical.width.0 as f32 / config.density),
                    px(physical.height.0 as f32 / config.density),
                ),
            ),
            refresh_rate: config.refresh_rate,
        })
    }
}

/// Calls a stored callback without holding its cell, so that it may replace itself.
pub(crate) fn call<F: ?Sized, R>(
    slot: &RefCell<Option<Box<F>>>,
    f: impl FnOnce(&mut F) -> R,
) -> Option<R> {
    let mut callback = slot.borrow_mut().take()?;
    let result = f(&mut callback);
    slot.borrow_mut().get_or_insert(callback);
    Some(result)
}

#[derive(Debug)]
struct Display {
    bounds: Bounds<Pixels>,
    refresh_rate: f32,
}

impl PlatformDisplay for Display {
    fn id(&self) -> DisplayId {
        DisplayId::new(0)
    }

    fn uuid(&self) -> Result<uuid::Uuid> {
        Ok(uuid::Uuid::nil())
    }

    fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    fn refresh_interval(&self) -> Option<Duration> {
        (self.refresh_rate > 0.).then(|| Duration::from_secs_f32(1. / self.refresh_rate))
    }
}

struct Gestures;

impl PlatformGestures for Gestures {
    fn tuning(&self) -> GestureTuning {
        GestureTuning {
            scroll_physics: ScrollPhysics::android(),
            ..Default::default()
        }
    }
}

struct KeyboardLayout;

impl PlatformKeyboardLayout for KeyboardLayout {
    fn id(&self) -> &str {
        "android"
    }

    fn name(&self) -> &str {
        "Android"
    }
}

pub struct AndroidPlatform {
    background_executor: BackgroundExecutor,
    foreground_executor: ForegroundExecutor,
    text_system: Arc<dyn PlatformTextSystem>,
    shared: Rc<Shared>,
}

impl AndroidPlatform {
    /// Must be called on the UI thread, which `gpui_android_main` runs on.
    pub fn new() -> Result<Self> {
        let dispatcher = Arc::new(AndroidDispatcher::new()?);
        Ok(Self {
            background_executor: BackgroundExecutor::new(dispatcher.clone()),
            foreground_executor: ForegroundExecutor::new(dispatcher),
            text_system: Arc::new(CosmicTextSystem::new("Roboto")),
            shared: Shared::get(),
        })
    }
}

fn unsupported<T: 'static>(what: &str) -> Task<Result<T>> {
    Task::ready(Err(anyhow!("{what} is not supported on Android yet")))
}

impl Platform for AndroidPlatform {
    fn platform_info(&self) -> PlatformInfo {
        PlatformInfo {
            os: OperatingSystem::Android,
            target: PlatformTarget::Native,
        }
    }

    fn background_executor(&self) -> BackgroundExecutor {
        self.background_executor.clone()
    }

    fn foreground_executor(&self) -> ForegroundExecutor {
        self.foreground_executor.clone()
    }

    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.text_system.clone()
    }

    /// Android runs the loop, so this returns at once. See `Application::run_embedded`.
    fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
        on_finish_launching();
    }

    fn quit(&self) {
        bridge::finish();
    }

    fn restart(&self, _binary_path: Option<PathBuf>, _arguments: Vec<OsString>) {}

    fn activate(&self, _ignoring_other_apps: bool) {}

    fn hide(&self) {
        bridge::move_to_back();
    }

    fn hide_other_apps(&self) {}

    fn unhide_other_apps(&self) {}

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        vec![self.shared.display()]
    }

    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(self.shared.display())
    }

    fn on_displays_changed(&self, _callback: Box<dyn FnMut()>) {}

    fn active_window(&self) -> Option<AnyWindowHandle> {
        let window = self.shared.window()?;
        self.shared.active.get().then_some(window.handle)
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        _options: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        if self.shared.window().is_some() {
            return Err(anyhow!("an Android application has a single window"));
        }
        let state = Rc::new(WindowState::new(handle, self.shared.clone())?);
        *self.shared.window.borrow_mut() = Rc::downgrade(&state);
        Ok(Box::new(AndroidWindow(state)))
    }

    fn window_appearance(&self) -> WindowAppearance {
        self.shared.appearance()
    }

    /// Also decides whether the clock and battery icons are dark or light.
    fn set_window_appearance(&self, appearance: Option<WindowAppearance>) {
        self.shared.appearance.set(appearance);
        bridge::set_bars(matches!(
            self.shared.appearance(),
            WindowAppearance::Light | WindowAppearance::VibrantLight
        ));
    }

    fn text_scale_factor(&self) -> f32 {
        self.shared.config.get().font_scale
    }

    fn on_text_scale_factor_change(&self, callback: Box<dyn FnMut()>) {
        *self.shared.text_scale.borrow_mut() = Some(callback);
    }

    fn open_url(&self, url: &str) {
        bridge::open_url(url);
    }

    fn on_open_urls(&self, _callback: Box<dyn FnMut(Vec<String>)>) {}

    fn register_url_scheme(&self, _url: &str) -> Task<Result<()>> {
        unsupported("registering a URL scheme")
    }

    // shortcut: no file picker, add Android's document picker with the app's attachments
    fn prompt_for_paths(
        &self,
        _options: PathPromptOptions,
    ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        let (sender, receiver) = oneshot::channel();
        let _ = sender.send(Err(anyhow!(
            "picking files is not supported on Android yet"
        )));
        receiver
    }

    fn prompt_for_new_path(
        &self,
        _directory: &Path,
        _suggested_name: Option<&str>,
    ) -> oneshot::Receiver<Result<Option<PathBuf>>> {
        let (sender, receiver) = oneshot::channel();
        let _ = sender.send(Err(anyhow!("saving files is not supported on Android yet")));
        receiver
    }

    fn can_select_mixed_files_and_dirs(&self) -> bool {
        false
    }

    fn reveal_path(&self, _path: &Path) {}

    fn open_with_system(&self, _path: &Path) {}

    // Android kills the process without asking; see `on_app_lifecycle`.
    fn on_quit(&self, _callback: Box<dyn FnMut() -> bool>) {}
    fn on_reopen(&self, _callback: Box<dyn FnMut()>) {}
    fn on_system_sleep(&self, _callback: Box<dyn FnMut()>) {}
    fn on_system_wake(&self, _callback: Box<dyn FnMut()>) {}

    fn on_app_lifecycle(&self, callback: Box<dyn FnMut(AppLifecyclePhase)>) {
        *self.shared.lifecycle.borrow_mut() = Some(callback);
    }

    fn on_memory_warning(&self, callback: Box<dyn FnMut()>) {
        *self.shared.memory_warning.borrow_mut() = Some(callback);
    }

    fn gestures(&self) -> Option<Rc<dyn PlatformGestures>> {
        Some(Rc::new(Gestures))
    }

    fn set_menus(&self, _menus: Vec<Menu>, _keymap: &Keymap) {}
    fn set_dock_menu(&self, _menu: Vec<MenuItem>, _keymap: &Keymap) {}
    fn on_app_menu_action(&self, _callback: Box<dyn FnMut(&dyn Action)>) {}
    fn on_will_open_app_menu(&self, _callback: Box<dyn FnMut()>) {}
    fn on_validate_app_menu_command(&self, _callback: Box<dyn FnMut(&dyn Action) -> bool>) {}

    fn thermal_state(&self) -> ThermalState {
        ThermalState::Nominal
    }

    fn on_thermal_state_change(&self, _callback: Box<dyn FnMut()>) {}

    fn prevent_idle_sleep(&self, _reason: &str) -> Task<Result<ActivityGuard>> {
        unsupported("keeping the device awake")
    }

    fn app_path(&self) -> Result<PathBuf> {
        Err(anyhow!("an Android application has no executable path"))
    }

    fn path_for_auxiliary_executable(&self, _name: &str) -> Result<PathBuf> {
        Err(anyhow!(
            "an Android application has no auxiliary executables"
        ))
    }

    fn set_cursor_style(&self, _style: CursorStyle) {}
    fn hide_cursor_until_mouse_moves(&self) {}
    fn show_cursor(&self) {}

    fn is_cursor_visible(&self) -> bool {
        false
    }

    fn should_auto_hide_scrollbars(&self) -> bool {
        true
    }

    // shortcut: text only, add images with the app's attachments
    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        if let Some(path) = self.shared.pasted.borrow().clone() {
            let paths = ExternalPaths([path].into_iter().collect());
            return Some(ClipboardItem {
                entries: vec![ClipboardEntry::ExternalPaths(paths)],
            });
        }
        bridge::read_clipboard().map(ClipboardItem::new_string)
    }

    fn write_to_clipboard(&self, item: ClipboardItem) {
        if let Some(text) = item.text() {
            bridge::write_clipboard(&text);
        }
    }

    fn write_credentials(&self, _url: &str, _username: &str, _password: &[u8]) -> Task<Result<()>> {
        unsupported("storing credentials")
    }

    fn read_credentials(&self, _url: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        unsupported("reading credentials")
    }

    fn delete_credentials(&self, _url: &str) -> Task<Result<()>> {
        unsupported("deleting credentials")
    }

    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        Box::new(KeyboardLayout)
    }

    fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
        Rc::new(DummyKeyboardMapper)
    }

    fn on_keyboard_layout_change(&self, _callback: Box<dyn FnMut()>) {}
}
