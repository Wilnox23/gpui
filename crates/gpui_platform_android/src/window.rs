use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ops::Range,
    ptr::NonNull,
    rc::Rc,
    sync::Arc,
};

use gpui::{
    AnyWindowHandle, Autocapitalize, Bounds, Capslock, DevicePixels, DispatchEventResult, GpuSpecs,
    KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, Pixels, PlatformAtlas, PlatformDisplay,
    PlatformInput, PlatformInputHandler, PlatformWindow, Point, PromptButton, PromptLevel,
    RequestFrameOptions, Scene, Size, TextInputAction, TextInputConfiguration,
    TextInputStateChange, TouchEvent, TouchId, TouchPhase, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowControlArea, WindowInsets, WindowVisibility,
    point, px, size,
};
use gpui_renderer_wgpu::{WgpuRenderer, WgpuSurfaceConfig};
use raw_window_handle as rwh;

use crate::{
    bridge,
    platform::{Shared, call},
    text_diff,
};

/// An acquired `ANativeWindow`, released on drop.
#[derive(Debug)]
pub(crate) struct NativeWindow(NonNull<ndk_sys::ANativeWindow>);

// SAFETY: `ANativeWindow` is reference counted and usable from any thread.
unsafe impl Send for NativeWindow {}
unsafe impl Sync for NativeWindow {}

impl NativeWindow {
    /// # Safety
    /// `window` must carry a reference that this value takes over.
    pub(crate) unsafe fn from_owned(window: NonNull<ndk_sys::ANativeWindow>) -> Self {
        Self(window)
    }

    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Drop for NativeWindow {
    fn drop(&mut self) {
        // SAFETY: releases the reference taken in `from_owned`, once.
        unsafe { ndk_sys::ANativeWindow_release(self.0.as_ptr()) }
    }
}

#[derive(Clone, Debug)]
struct RawWindow(Arc<NativeWindow>);

impl rwh::HasWindowHandle for RawWindow {
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let handle = rwh::AndroidNdkWindowHandle::new(self.0.0.cast());
        // SAFETY: the native window lives as long as `self`.
        Ok(unsafe { rwh::WindowHandle::borrow_raw(handle.into()) })
    }
}

impl rwh::HasDisplayHandle for RawWindow {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        Ok(rwh::DisplayHandle::android())
    }
}

/// The surface Android currently lends us.
#[derive(Clone)]
pub(crate) struct Surface {
    pub(crate) window: Arc<NativeWindow>,
    pub(crate) size: Size<DevicePixels>,
}

impl Surface {
    fn config(&self) -> WgpuSurfaceConfig {
        WgpuSurfaceConfig {
            size: self.size,
            transparent: false,
            preferred_present_mode: None,
        }
    }
}

type Slot<F> = RefCell<Option<Box<F>>>;

#[derive(Default)]
struct Callbacks {
    request_frame: Slot<dyn FnMut(RequestFrameOptions)>,
    input: Slot<dyn FnMut(PlatformInput) -> DispatchEventResult>,
    active: Slot<dyn FnMut(bool)>,
    visibility: Slot<dyn FnMut(WindowVisibility)>,
    resize: Slot<dyn FnMut(Size<Pixels>, f32)>,
    appearance: Slot<dyn FnMut()>,
    insets: Slot<dyn FnMut(WindowInsets)>,
    viewport: Slot<dyn FnMut()>,
}

pub(crate) struct WindowState {
    pub(crate) handle: AnyWindowHandle,
    shared: Rc<Shared>,
    renderer: RefCell<WgpuRenderer>,
    /// The size of the last surface: layout keeps it while there is none.
    size: Cell<Size<DevicePixels>>,
    has_surface: Cell<bool>,
    frame_posted: Cell<bool>,
    force_render: Cell<bool>,
    callbacks: Callbacks,
    input_handler: RefCell<Option<PlatformInputHandler>>,
    text_input: RefCell<TextInputConfiguration>,
    /// Set while the keyboard's own edit is applied, which must not be echoed to it.
    syncing: Cell<bool>,
    focused_field: Cell<Option<gpui::FocusId>>,
    touches: RefCell<HashMap<i32, TouchId>>,
    next_touch: Cell<u64>,
    pointer: Cell<Point<Pixels>>,
    modifiers: Cell<Modifiers>,
    title: RefCell<String>,
}

impl Drop for WindowState {
    fn drop(&mut self) {
        self.renderer.get_mut().destroy();
    }
}

impl WindowState {
    pub(crate) fn new(handle: AnyWindowHandle, shared: Rc<Shared>) -> anyhow::Result<Self> {
        let surface = shared
            .surface
            .borrow()
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Android has not given the app a surface yet"))?;
        let renderer = WgpuRenderer::new(
            shared.gpu_context.clone(),
            &RawWindow(surface.window.clone()),
            surface.config(),
            None,
        )?;
        Ok(Self {
            handle,
            shared,
            renderer: RefCell::new(renderer),
            size: Cell::new(surface.size),
            has_surface: Cell::new(true),
            frame_posted: Cell::new(false),
            force_render: Cell::new(true),
            callbacks: Callbacks::default(),
            input_handler: RefCell::new(None),
            text_input: RefCell::default(),
            syncing: Cell::new(false),
            focused_field: Cell::new(None),
            touches: RefCell::default(),
            next_touch: Cell::new(1),
            pointer: Cell::default(),
            modifiers: Cell::default(),
            title: RefCell::default(),
        })
    }

    fn scale(&self) -> f32 {
        self.shared.config.get().density
    }

    fn content_size(&self) -> Size<Pixels> {
        let scale = self.scale();
        let physical = self.size.get();
        size(
            px(physical.width.0 as f32 / scale),
            px(physical.height.0 as f32 / scale),
        )
    }

    // Surface and frames

    pub(crate) fn surface_changed(&self, surface: &Surface, same_window: bool) {
        let result = {
            let mut renderer = self.renderer.borrow_mut();
            if same_window && self.has_surface.get() {
                renderer.update_drawable_size(surface.size);
                Ok(())
            } else {
                let instance = self
                    .shared
                    .gpu_context
                    .borrow()
                    .as_ref()
                    .map(|context| context.instance.clone());
                match instance {
                    Some(instance) => renderer.replace_surface(
                        &RawWindow(surface.window.clone()),
                        surface.config(),
                        &instance,
                    ),
                    None => Err(anyhow::anyhow!("the GPU context is gone")),
                }
            }
        };
        if let Err(error) = result {
            log::error!("cannot draw on the new surface: {error:#}");
            return;
        }
        let was_hidden = !self.has_surface.replace(true);
        self.size.set(surface.size);
        self.resized();
        if was_hidden {
            call(&self.callbacks.visibility, |f| f(WindowVisibility::Visible));
        }
        // Drawn before returning to Android, which shows the surface right after.
        self.force_render.set(true);
        self.frame();
    }

    pub(crate) fn surface_destroyed(&self) {
        self.renderer.borrow_mut().unconfigure_surface();
        if self.has_surface.replace(false) {
            call(&self.callbacks.visibility, |f| f(WindowVisibility::Hidden));
        }
    }

    pub(crate) fn resized(&self) {
        let (size, scale) = (self.content_size(), self.scale());
        call(&self.callbacks.resize, |f| f(size, scale));
        call(&self.callbacks.viewport, |f| f());
    }

    pub(crate) fn frame(&self) {
        self.frame_posted.set(false);
        if !self.has_surface.get() {
            return;
        }
        let options = RequestFrameOptions {
            force_render: self.force_render.take(),
            ..Default::default()
        };
        call(&self.callbacks.request_frame, |f| f(options));
        if self.force_render.get() {
            self.post_frame();
        }
    }

    /// Asks Android for one call to [`Self::frame`] at the next display refresh.
    fn post_frame(&self) {
        if self.has_surface.get() && !self.frame_posted.replace(true) {
            // SAFETY: called on the UI thread, which has a looper and so a choreographer.
            unsafe {
                ndk_sys::AChoreographer_postFrameCallback64(
                    ndk_sys::AChoreographer_getInstance(),
                    Some(on_vsync),
                    std::ptr::null_mut(),
                );
            }
        }
    }

    // System state

    pub(crate) fn active_changed(&self, active: bool) {
        call(&self.callbacks.active, |f| f(active));
    }

    pub(crate) fn appearance_changed(&self) {
        call(&self.callbacks.appearance, |f| f());
    }

    pub(crate) fn insets_changed(&self) {
        let insets = self.shared.insets.borrow().clone();
        call(&self.callbacks.insets, |f| f(insets));
        call(&self.callbacks.viewport, |f| f());
    }

    // Touch and keys

    pub(crate) fn touch(&self, phase: TouchPhase, pointer: i32, x: f32, y: f32, force: f32) {
        let id = match phase {
            TouchPhase::Started => {
                let id = TouchId(self.next_touch.get());
                self.next_touch.set(id.0 + 1);
                self.touches.borrow_mut().insert(pointer, id);
                Some(id)
            }
            TouchPhase::Moved => self.touches.borrow().get(&pointer).copied(),
            TouchPhase::Ended | TouchPhase::Cancelled => self.touches.borrow_mut().remove(&pointer),
        };
        let Some(id) = id else {
            return;
        };
        let scale = self.scale();
        let position = point(px(x / scale), px(y / scale));
        self.pointer.set(position);
        self.dispatch(PlatformInput::Touch(TouchEvent {
            id,
            phase,
            position,
            predicted_position: None,
            force: Some(force.clamp(0., 1.)),
        }));
    }

    fn dispatch(&self, input: PlatformInput) -> DispatchEventResult {
        call(&self.callbacks.input, |f| f(input)).unwrap_or(DispatchEventResult {
            propagate: true,
            default_prevented: false,
        })
    }

    /// Returns whether the application used the key.
    pub(crate) fn key(&self, down: bool, keystroke: Keystroke, is_held: bool) -> bool {
        self.modifiers.set(keystroke.modifiers);
        if !down {
            let result = self.dispatch(PlatformInput::KeyUp(KeyUpEvent { keystroke }));
            return !result.propagate;
        }
        let typed = keystroke.key_char.clone();
        let result = self.dispatch(PlatformInput::KeyDown(KeyDownEvent {
            keystroke,
            is_held,
            prefer_character_input: false,
        }));
        if !result.propagate {
            return true;
        }
        if let Some(typed) = typed
            && !result.default_prevented
            && self
                .with_input(|input| input.replace_text_in_range(None, &typed))
                .is_some()
        {
            return true;
        }
        false
    }

    // Text input. The Java side mirrors the focused field in an `Editable`, on which Android's
    // stock input connection works; both sides then exchange whole states.

    /// Runs `f` on the focused field, if it takes text.
    fn with_input<R>(&self, f: impl FnOnce(&mut PlatformInputHandler) -> R) -> Option<R> {
        let mut handler = self.input_handler.borrow_mut().take()?;
        let result = handler
            .query_accepts_focused_text_input()
            .then(|| f(&mut handler));
        let mut slot = self.input_handler.borrow_mut();
        if slot.is_none() {
            *slot = Some(handler);
        }
        result
    }

    /// Applies what the keyboard did to its copy of the field. Returns false if the field ended up
    /// different, in which case the keyboard must read it again.
    ///
    /// shortcut: compares the whole text on each edit; fine for chat messages, use the edited
    /// range only if documents of several hundred kilobytes are ever edited on a phone.
    pub(crate) fn sync_input(
        &self,
        text: &[u16],
        selection: Range<usize>,
        composing: Option<Range<usize>>,
    ) -> bool {
        self.syncing.set(true);
        let matches = self.with_input(|input| {
            apply_keyboard_state(input, text, selection.clone(), composing);
            read_text(input) == text
                && input
                    .selected_text_range(true)
                    .is_some_and(|now| now.range == selection)
        });
        self.syncing.set(false);
        matches.unwrap_or(false)
    }

    /// The focused field's text, selection, composing range and options, or `None` without one.
    pub(crate) fn input_state(&self) -> Option<(Vec<u16>, [i32; 8])> {
        let (text, selection, composing) = self.with_input(|input| {
            (
                read_text(input),
                input
                    .selected_text_range(true)
                    .map(|selection| selection.range)
                    .unwrap_or_default(),
                input.marked_text_range(),
            )
        })?;
        let options = self.text_input.borrow();
        let edge = |offset: usize| offset as i32;
        Some((
            text,
            [
                edge(selection.start),
                edge(selection.end),
                composing.as_ref().map_or(-1, |range| edge(range.start)),
                composing.as_ref().map_or(-1, |range| edge(range.end)),
                match options.autocapitalize {
                    Autocapitalize::None => 0,
                    Autocapitalize::Words => 1,
                    Autocapitalize::Sentences => 2,
                    Autocapitalize::Characters => 3,
                },
                options.autocorrect as i32,
                options.suggestions as i32,
                match options.input_action {
                    TextInputAction::Unspecified => 0,
                    TextInputAction::Enter => 1,
                    TextInputAction::Done => 2,
                    TextInputAction::Go => 3,
                    TextInputAction::Next => 4,
                    TextInputAction::Previous => 5,
                    TextInputAction::Search => 6,
                    TextInputAction::Send => 7,
                },
            ],
        ))
    }
}

fn read_text(input: &mut PlatformInputHandler) -> Vec<u16> {
    let length = input.text_length_utf16().unwrap_or(0);
    input
        .text_for_range(0..length, &mut None)
        .unwrap_or_default()
        .encode_utf16()
        .collect()
}

fn apply_keyboard_state(
    input: &mut PlatformInputHandler,
    text: &[u16],
    selection: Range<usize>,
    composing: Option<Range<usize>>,
) {
    let old = read_text(input);
    let edit = text_diff::diff(&old, text);
    let string = |range: &Range<usize>| String::from_utf16_lossy(&text[range.clone()]);
    let composing = composing.filter(|range| !range.is_empty() && range.end <= text.len());

    if let Some(composing) = composing {
        // What the composed word replaces, in the old text's offsets.
        let mut replaced = composing.clone();
        if let Some((removed, inserted)) = edit {
            if composing.start <= inserted.start && inserted.end <= composing.end {
                replaced.end = composing.end + removed.len() - inserted.len();
            } else {
                input.replace_text_in_range(Some(removed), &string(&inserted));
            }
        } else if input.marked_text_range().as_ref() == Some(&composing) {
            replaced = 0..0; // only the caret moved
        }
        if !replaced.is_empty() || old.len() != text.len() {
            let caret = |offset: usize| offset.clamp(composing.start, composing.end);
            input.replace_and_mark_text_in_range(
                Some(replaced),
                &string(&composing),
                Some(
                    caret(selection.start) - composing.start
                        ..caret(selection.end) - composing.start,
                ),
            );
        }
    } else {
        if let Some((removed, inserted)) = edit {
            input.replace_text_in_range(Some(removed), &string(&inserted));
        }
        if input.marked_text_range().is_some() {
            input.unmark_text();
        }
    }
    if input
        .selected_text_range(true)
        .is_none_or(|now| now.range != selection)
    {
        input.set_selected_text_range(selection);
    }
}

unsafe extern "C" fn on_vsync(_nanoseconds: i64, _data: *mut std::ffi::c_void) {
    if let Some(window) = Shared::get().window() {
        window.frame();
    }
}

pub(crate) struct AndroidWindow(pub(crate) Rc<WindowState>);

impl rwh::HasWindowHandle for AndroidWindow {
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        // Android takes the native window back at any time, so none can be borrowed.
        Err(rwh::HandleError::Unavailable)
    }
}

impl rwh::HasDisplayHandle for AndroidWindow {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        Ok(rwh::DisplayHandle::android())
    }
}

fn set<F: ?Sized>(slot: &Slot<F>, callback: Box<F>) {
    *slot.borrow_mut() = Some(callback);
}

impl PlatformWindow for AndroidWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        Bounds::new(Point::default(), self.0.content_size())
    }

    fn is_maximized(&self) -> bool {
        true
    }

    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Maximized(self.bounds())
    }

    fn content_size(&self) -> Size<Pixels> {
        self.0.content_size()
    }

    fn visual_viewport_bounds(&self) -> Bounds<Pixels> {
        let mut bounds = self.bounds();
        bounds.size.height =
            (bounds.size.height - self.0.shared.insets.borrow().ime.bottom).max(px(0.));
        bounds
    }

    fn on_visual_viewport_changed(&self, callback: Box<dyn FnMut()>) {
        set(&self.0.callbacks.viewport, callback);
    }

    fn resize(&mut self, _size: Size<Pixels>) {}

    fn scale_factor(&self) -> f32 {
        self.0.scale()
    }

    fn appearance(&self) -> WindowAppearance {
        self.0.shared.appearance()
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(self.0.shared.display())
    }

    fn mouse_position(&self) -> Point<Pixels> {
        self.0.pointer.get()
    }

    fn modifiers(&self) -> Modifiers {
        self.0.modifiers.get()
    }

    fn capslock(&self) -> Capslock {
        Capslock::default()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        let field = input_handler.focus_id();
        *self.0.input_handler.borrow_mut() = Some(input_handler);
        if self.0.focused_field.replace(field) != field {
            bridge::input_changed();
        }
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.0.input_handler.borrow_mut().take()
    }

    fn set_text_input_configuration(&mut self, configuration: TextInputConfiguration) {
        *self.0.text_input.borrow_mut() = configuration;
        bridge::input_changed();
    }

    fn text_input_state_changed(&self, change: TextInputStateChange) {
        match change {
            TextInputStateChange::FocusLost => {
                self.0.focused_field.set(None);
                bridge::input_changed();
                bridge::hide_keyboard();
            }
            _ if self.0.syncing.get() => {}
            _ => bridge::input_changed(),
        }
    }

    fn show_soft_keyboard(&self) {
        bridge::show_keyboard();
    }

    fn hide_soft_keyboard(&self) {
        bridge::hide_keyboard();
    }

    fn prompt(
        &self,
        _level: PromptLevel,
        _msg: &str,
        _detail: Option<&str>,
        _answers: &[PromptButton],
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        // GPUI draws its own prompt.
        None
    }

    fn activate(&self) {}

    fn is_active(&self) -> bool {
        self.0.shared.active.get()
    }

    fn visibility(&self) -> WindowVisibility {
        if self.0.has_surface.get() {
            WindowVisibility::Visible
        } else {
            WindowVisibility::Hidden
        }
    }

    fn is_hovered(&self) -> bool {
        false
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        WindowBackgroundAppearance::Opaque
    }

    fn set_title(&mut self, title: &str) {
        title.clone_into(&mut self.0.title.borrow_mut());
    }

    fn get_title(&self) -> String {
        self.0.title.borrow().clone()
    }

    fn set_background_appearance(&self, _background_appearance: WindowBackgroundAppearance) {}

    fn minimize(&self) {
        bridge::move_to_back();
    }

    fn zoom(&self) {}

    fn toggle_fullscreen(&self) {}

    fn is_fullscreen(&self) -> bool {
        true
    }

    fn frame_waker(&self) -> Option<Rc<dyn Fn()>> {
        let window = Rc::downgrade(&self.0);
        Some(Rc::new(move || {
            if let Some(window) = window.upgrade() {
                window.post_frame();
            }
        }))
    }

    fn schedule_frame(&self) {
        self.0.post_frame();
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        set(&self.0.callbacks.request_frame, callback);
        self.0.post_frame();
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        set(&self.0.callbacks.input, callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        set(&self.0.callbacks.active, callback);
    }

    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        set(&self.0.callbacks.visibility, callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        set(&self.0.callbacks.resize, callback);
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        set(&self.0.callbacks.appearance, callback);
    }

    fn insets(&self) -> WindowInsets {
        self.0.shared.insets.borrow().clone()
    }

    fn on_insets_changed(&self, callback: Box<dyn FnMut(WindowInsets)>) {
        set(&self.0.callbacks.insets, callback);
    }

    // Events that never happen to an Android window.
    fn on_hover_status_change(&self, _callback: Box<dyn FnMut(bool)>) {}
    fn on_moved(&self, _callback: Box<dyn FnMut()>) {}
    fn on_display_changed(&self, _callback: Box<dyn FnMut()>) {}
    fn on_should_close(&self, _callback: Box<dyn FnMut() -> bool>) {}
    fn on_close(&self, _callback: Box<dyn FnOnce()>) {}
    fn on_hit_test_window_control(&self, _callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
    }

    fn draw(&self, scene: &Scene) {
        if !self.0.has_surface.get() {
            return;
        }
        let mut renderer = self.0.renderer.borrow_mut();
        if renderer.device_lost() {
            if let Some(surface) = &*self.0.shared.surface.borrow()
                && let Err(error) = renderer.recover(&RawWindow(surface.window.clone()))
            {
                log::warn!("GPU recovery failed, retrying on the next frame: {error:#}");
            }
            self.0.force_render.set(true);
            return;
        }
        renderer.draw(scene);
        if renderer.needs_redraw() {
            self.0.force_render.set(true);
        }
    }

    fn can_release_idle_gpu_memory(&self) -> bool {
        true
    }

    fn release_idle_gpu_memory(&self) {
        self.0.renderer.borrow_mut().release_idle_targets();
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.0.renderer.borrow().sprite_atlas().clone()
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        // Phone screens have no fixed RGB stripe, and they rotate.
        false
    }

    fn update_ime_position(&self, _bounds: Bounds<Pixels>) {}

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.0.renderer.borrow().gpu_specs()
    }
}
