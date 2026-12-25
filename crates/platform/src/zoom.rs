//! Whole-window zoom (`window.zoomLevel`), like browser zoom in VS Code: the GPUI platform is
//! wrapped so each window's scale factor is multiplied by the zoom factor. Everything GPUI draws
//! (layout, text, icons, custom elements) grows along without special units in UI code. Conversely,
//! content size and mouse positions from the OS are divided by the zoom factor to match the layout.
//!
//! The content is not OS-specific, but lives in this crate because the `PlatformWindow` trait has a
//! Windows-specific method (`get_raw_handle`) that must be forwarded.
//!
//! When bumping the GPUI rev: new methods in `Platform`/`PlatformWindow` that have a default
//! implementation go unnoticed by the compiler, so compare both traits and forward the new methods.
// ponytail: the IME candidate box on Windows asks the GPUI input handler for the text position directly
// (cannot be wrapped), so that box is offset when zoom is not 0. Fix it if GPUI
// provides the conversion.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use anyhow::Result;
use futures::channel::oneshot;
use gpui::*;
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle};
use smallvec::SmallVec;

thread_local! {
    /// The zoom factor currently in effect (1 = no zoom).
    static FACTOR: Cell<f32> = const { Cell::new(1.) };
    static WINDOWS: RefCell<Vec<Weak<Shared>>> = const { RefCell::new(Vec::new()) };
    static EXECUTOR: RefCell<Option<ForegroundExecutor>> = const { RefCell::new(None) };
}

/// Scale factor for `window.zoomLevel`: 20% per level (VS Code rule), clamped to -8..8.
pub fn factor_for_level(level: f32) -> f32 {
    1.2f32.powf(level.clamp(-8., 8.))
}

/// Wrap the GPUI platform; call once before `Application::with_platform`.
pub fn wrap(inner: Rc<dyn Platform>) -> Rc<dyn Platform> {
    EXECUTOR.set(Some(inner.foreground_executor()));
    Rc::new(ZoomPlatform(inner))
}

/// Change the zoom of all windows (`window.zoomLevel`). New windows use it right away; windows that
/// are already open are notified via the executor after the running GPUI update finishes, so it is
/// safe to call from inside an update.
pub fn set_level(level: f32) {
    let factor = factor_for_level(level);
    if FACTOR.replace(factor) == factor {
        return;
    }
    if let Some(executor) = EXECUTOR.with_borrow(|e| e.clone()) {
        executor.spawn(async { apply() }).detach();
    }
}

fn apply() {
    let factor = FACTOR.get();
    let windows: Vec<Rc<Shared>> = WINDOWS.with_borrow_mut(|list| {
        list.retain(|w| w.strong_count() > 0);
        list.iter().filter_map(Weak::upgrade).collect()
    });
    for window in windows {
        if window.zoom.replace(factor) != factor {
            window.emit_resize();
        }
    }
}

type ResizeCallback = Box<dyn FnMut(Size<Pixels>, f32)>;

/// Zoom state of one window, shared by the wrapper and the callbacks given to the
/// real window.
struct Shared {
    zoom: Cell<f32>,
    /// Last content size and scale factor from the OS (without zoom).
    raw: Cell<(Size<Pixels>, f32)>,
    on_resize: RefCell<Option<ResizeCallback>>,
}

impl Shared {
    /// Tell GPUI the zoomed size and scale factor (GPUI rereads the scale
    /// factor and relayouts the window here).
    fn emit_resize(&self) {
        let (raw, scale) = self.raw.get();
        let z = self.zoom.get();
        let callback = self.on_resize.borrow_mut().take();
        if let Some(mut callback) = callback {
            callback(unzoom_size(raw, z), scale * z);
            self.on_resize.borrow_mut().get_or_insert(callback);
        }
    }
}

fn unzoom_point(p: Point<Pixels>, z: f32) -> Point<Pixels> {
    point(p.x / z, p.y / z)
}

fn zoom_point(p: Point<Pixels>, z: f32) -> Point<Pixels> {
    point(p.x * z, p.y * z)
}

fn unzoom_size(s: Size<Pixels>, z: f32) -> Size<Pixels> {
    size(s.width / z, s.height / z)
}

fn zoom_size(s: Size<Pixels>, z: f32) -> Size<Pixels> {
    size(s.width * z, s.height * z)
}

fn zoom_bounds(b: Bounds<Pixels>, z: f32) -> Bounds<Pixels> {
    Bounds::new(zoom_point(b.origin, z), zoom_size(b.size, z))
}

/// Positions in input events from OS coordinates to zoomed coordinates.
fn unzoom_input(mut input: PlatformInput, z: f32) -> PlatformInput {
    if z == 1. {
        return input;
    }
    let p = |p: &mut Point<Pixels>| *p = unzoom_point(*p, z);
    match &mut input {
        PlatformInput::MouseDown(e) => p(&mut e.position),
        PlatformInput::MouseUp(e) => p(&mut e.position),
        PlatformInput::MousePressure(e) => p(&mut e.position),
        PlatformInput::MouseMove(e) => p(&mut e.position),
        PlatformInput::MouseExited(e) => p(&mut e.position),
        PlatformInput::Scroll(e) => {
            p(&mut e.position);
            if let ScrollDelta::Pixels(delta) = &mut e.delta {
                p(delta);
            }
        }
        PlatformInput::Pinch(e) => p(&mut e.position),
        PlatformInput::LongPress(e) => {
            p(&mut e.start_position);
            p(&mut e.position);
        }
        PlatformInput::TouchDrag(e) => {
            p(&mut e.start_position);
            p(&mut e.position);
        }
        PlatformInput::BackGesture(e) => p(&mut e.start_position),
        PlatformInput::Touch(e) => p(&mut e.position),
        PlatformInput::FileDrop(e) => match e {
            FileDropEvent::Entered { position, .. } | FileDropEvent::Pending { position } | FileDropEvent::Submit { position } => p(position),
            FileDropEvent::Exited | FileDropEvent::Ended => {}
        },
        _ => {}
    }
    input
}

struct ZoomPlatform(Rc<dyn Platform>);

impl Platform for ZoomPlatform {
    fn platform_info(&self) -> PlatformInfo {
        self.0.platform_info()
    }
    fn background_executor(&self) -> BackgroundExecutor {
        self.0.background_executor()
    }
    fn foreground_executor(&self) -> ForegroundExecutor {
        self.0.foreground_executor()
    }
    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.0.text_system()
    }
    fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
        self.0.run(on_finish_launching)
    }
    fn quit(&self) {
        self.0.quit()
    }
    fn set_initial_windowing(&self, request: WindowingRequest) {
        self.0.set_initial_windowing(request)
    }
    fn request_windowing(&self, request: WindowingRequest) -> Task<Result<()>> {
        self.0.request_windowing(request)
    }
    fn restart(&self, binary_path: Option<PathBuf>, arguments: Vec<OsString>) {
        self.0.restart(binary_path, arguments)
    }
    fn activate(&self, ignoring_other_apps: bool) {
        self.0.activate(ignoring_other_apps)
    }
    fn set_activation_policy(&self, policy: ActivationPolicy) {
        self.0.set_activation_policy(policy)
    }
    fn hide(&self) {
        self.0.hide()
    }
    fn hide_other_apps(&self) {
        self.0.hide_other_apps()
    }
    fn unhide_other_apps(&self) {
        self.0.unhide_other_apps()
    }
    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        self.0.displays()
    }
    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        self.0.primary_display()
    }
    fn on_displays_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.on_displays_changed(callback)
    }
    fn active_window(&self) -> Option<AnyWindowHandle> {
        self.0.active_window()
    }
    fn window_stack(&self) -> Option<Vec<AnyWindowHandle>> {
        self.0.window_stack()
    }
    fn is_screen_capture_supported(&self) -> bool {
        self.0.is_screen_capture_supported()
    }
    fn screen_capture_sources(&self) -> oneshot::Receiver<Result<Vec<Rc<dyn ScreenCaptureSource>>>> {
        self.0.screen_capture_sources()
    }
    fn open_window(&self, handle: AnyWindowHandle, options: WindowParams) -> Result<Box<dyn PlatformWindow>> {
        let inner = self.0.open_window(handle, options)?;
        #[cfg(windows)]
        crate::cursor::attach(inner.get_raw_handle());
        Ok(Box::new(ZoomWindow::new(inner)))
    }
    fn window_appearance(&self) -> WindowAppearance {
        self.0.window_appearance()
    }
    fn set_window_appearance(&self, appearance: Option<WindowAppearance>) {
        self.0.set_window_appearance(appearance)
    }
    fn button_layout(&self) -> Option<WindowButtonLayout> {
        self.0.button_layout()
    }
    fn text_scale_factor(&self) -> f32 {
        self.0.text_scale_factor()
    }
    fn on_text_scale_factor_change(&self, callback: Box<dyn FnMut()>) {
        self.0.on_text_scale_factor_change(callback)
    }
    fn open_url(&self, url: &str) {
        self.0.open_url(url)
    }
    fn on_open_urls(&self, callback: Box<dyn FnMut(Vec<String>)>) {
        self.0.on_open_urls(callback)
    }
    fn register_url_scheme(&self, url: &str) -> Task<Result<()>> {
        self.0.register_url_scheme(url)
    }
    fn prompt_for_paths(&self, options: PathPromptOptions) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        self.0.prompt_for_paths(options)
    }
    fn prompt_for_new_path(&self, directory: &Path, suggested_name: Option<&str>) -> oneshot::Receiver<Result<Option<PathBuf>>> {
        self.0.prompt_for_new_path(directory, suggested_name)
    }
    fn can_select_mixed_files_and_dirs(&self) -> bool {
        self.0.can_select_mixed_files_and_dirs()
    }
    fn reveal_path(&self, path: &Path) {
        self.0.reveal_path(path)
    }
    fn open_with_system(&self, path: &Path) {
        self.0.open_with_system(path)
    }
    fn on_quit(&self, callback: Box<dyn FnMut() -> bool>) {
        self.0.on_quit(callback)
    }
    fn on_reopen(&self, callback: Box<dyn FnMut()>) {
        self.0.on_reopen(callback)
    }
    fn on_system_sleep(&self, callback: Box<dyn FnMut()>) {
        self.0.on_system_sleep(callback)
    }
    fn on_system_wake(&self, callback: Box<dyn FnMut()>) {
        self.0.on_system_wake(callback)
    }
    fn on_app_lifecycle(&self, callback: Box<dyn FnMut(AppLifecyclePhase)>) {
        self.0.on_app_lifecycle(callback)
    }
    fn on_memory_warning(&self, callback: Box<dyn FnMut()>) {
        self.0.on_memory_warning(callback)
    }
    fn gestures(&self) -> Option<Rc<dyn PlatformGestures>> {
        self.0.gestures()
    }
    fn set_menus(&self, menus: Vec<Menu>, keymap: &Keymap) {
        self.0.set_menus(menus, keymap)
    }
    fn get_menus(&self) -> Option<Vec<OwnedMenu>> {
        self.0.get_menus()
    }
    fn set_dock_menu(&self, menu: Vec<MenuItem>, keymap: &Keymap) {
        self.0.set_dock_menu(menu, keymap)
    }
    fn perform_dock_menu_action(&self, action: usize) {
        self.0.perform_dock_menu_action(action)
    }
    fn add_recent_document(&self, path: &Path) {
        self.0.add_recent_document(path)
    }
    fn update_jump_list(&self, menus: Vec<MenuItem>, entries: Vec<SmallVec<[PathBuf; 2]>>) -> Task<Vec<SmallVec<[PathBuf; 2]>>> {
        self.0.update_jump_list(menus, entries)
    }
    fn on_app_menu_action(&self, callback: Box<dyn FnMut(&dyn Action)>) {
        self.0.on_app_menu_action(callback)
    }
    fn on_will_open_app_menu(&self, callback: Box<dyn FnMut()>) {
        self.0.on_will_open_app_menu(callback)
    }
    fn on_validate_app_menu_command(&self, callback: Box<dyn FnMut(&dyn Action) -> bool>) {
        self.0.on_validate_app_menu_command(callback)
    }
    fn debug_state(&self) -> serde_json::Value {
        self.0.debug_state()
    }
    fn thermal_state(&self) -> ThermalState {
        self.0.thermal_state()
    }
    fn on_thermal_state_change(&self, callback: Box<dyn FnMut()>) {
        self.0.on_thermal_state_change(callback)
    }
    fn prevent_idle_sleep(&self, reason: &str) -> Task<Result<ActivityGuard>> {
        self.0.prevent_idle_sleep(reason)
    }
    fn power_mode(&self) -> PowerMode {
        self.0.power_mode()
    }
    fn on_power_mode_change(&self, callback: Box<dyn FnMut()>) {
        self.0.on_power_mode_change(callback)
    }
    fn set_app_identity(&self, identifier: &str, name: &str) {
        self.0.set_app_identity(identifier, name)
    }
    fn show_system_notification(&self, notification: SystemNotification) {
        self.0.show_system_notification(notification)
    }
    fn dismiss_system_notification(&self, tag: &str) -> Task<()> {
        self.0.dismiss_system_notification(tag)
    }
    fn on_system_notification_response(&self, callback: Box<dyn FnMut(SystemNotificationResponse)>) {
        self.0.on_system_notification_response(callback)
    }
    fn compositor_name(&self) -> &'static str {
        self.0.compositor_name()
    }
    fn graphical_environment(&self) -> Option<GraphicalEnvironment> {
        self.0.graphical_environment()
    }
    fn app_path(&self) -> Result<PathBuf> {
        self.0.app_path()
    }
    fn path_for_auxiliary_executable(&self, name: &str) -> Result<PathBuf> {
        self.0.path_for_auxiliary_executable(name)
    }
    fn set_cursor_style(&self, style: CursorStyle) {
        self.0.set_cursor_style(style);
        #[cfg(windows)]
        crate::cursor::set(style, self.0.is_cursor_visible());
    }
    fn hide_cursor_until_mouse_moves(&self) {
        self.0.hide_cursor_until_mouse_moves()
    }
    fn is_cursor_visible(&self) -> bool {
        self.0.is_cursor_visible()
    }
    fn should_auto_hide_scrollbars(&self) -> bool {
        self.0.should_auto_hide_scrollbars()
    }
    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.0.read_from_clipboard()
    }
    fn write_to_clipboard(&self, item: ClipboardItem) {
        self.0.write_to_clipboard(item)
    }
    fn read_from_clipboard_async(&self) -> Task<Result<Option<ClipboardItem>, ClipboardReadError>> {
        self.0.read_from_clipboard_async()
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn read_from_primary(&self) -> Option<ClipboardItem> {
        self.0.read_from_primary()
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn write_to_primary(&self, item: ClipboardItem) {
        self.0.write_to_primary(item)
    }
    #[cfg(target_os = "macos")]
    fn read_from_find_pasteboard(&self) -> Option<ClipboardItem> {
        self.0.read_from_find_pasteboard()
    }
    #[cfg(target_os = "macos")]
    fn write_to_find_pasteboard(&self, item: ClipboardItem) {
        self.0.write_to_find_pasteboard(item)
    }
    fn write_credentials(&self, url: &str, username: &str, password: &[u8]) -> Task<Result<()>> {
        self.0.write_credentials(url, username, password)
    }
    #[cfg(target_os = "macos")]
    fn write_credentials_if_not_exists(&self, url: &str, username: &str, password: &[u8]) -> Task<Result<bool>> {
        self.0.write_credentials_if_not_exists(url, username, password)
    }
    fn read_credentials(&self, url: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        self.0.read_credentials(url)
    }
    fn delete_credentials(&self, url: &str) -> Task<Result<()>> {
        self.0.delete_credentials(url)
    }
    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        self.0.keyboard_layout()
    }
    fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
        self.0.keyboard_mapper()
    }
    fn on_keyboard_layout_change(&self, callback: Box<dyn FnMut()>) {
        self.0.on_keyboard_layout_change(callback)
    }
}

struct ZoomWindow {
    inner: Box<dyn PlatformWindow>,
    shared: Rc<Shared>,
}

impl ZoomWindow {
    fn new(inner: Box<dyn PlatformWindow>) -> Self {
        let shared = Rc::new(Shared {
            zoom: Cell::new(FACTOR.get()),
            raw: Cell::new((inner.content_size(), inner.scale_factor())),
            on_resize: RefCell::new(None),
        });
        WINDOWS.with_borrow_mut(|list| list.push(Rc::downgrade(&shared)));
        let s = shared.clone();
        inner.on_resize(Box::new(move |raw, scale| {
            s.raw.set((raw, scale));
            s.emit_resize();
        }));
        Self { inner, shared }
    }

    fn z(&self) -> f32 {
        self.shared.zoom.get()
    }
}

impl HasWindowHandle for ZoomWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        self.inner.window_handle()
    }
}

impl HasDisplayHandle for ZoomWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.inner.display_handle()
    }
}

impl PlatformWindow for ZoomWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.inner.bounds()
    }
    fn is_maximized(&self) -> bool {
        self.inner.is_maximized()
    }
    fn window_bounds(&self) -> WindowBounds {
        self.inner.window_bounds()
    }
    fn content_size(&self) -> Size<Pixels> {
        unzoom_size(self.inner.content_size(), self.z())
    }
    fn visual_viewport_bounds(&self) -> Bounds<Pixels> {
        let b = self.inner.visual_viewport_bounds();
        Bounds::new(unzoom_point(b.origin, self.z()), unzoom_size(b.size, self.z()))
    }
    fn on_visual_viewport_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_visual_viewport_changed(callback)
    }
    fn prepare_frame(&self) -> bool {
        self.inner.prepare_frame()
    }
    fn resize(&mut self, size: Size<Pixels>) {
        let z = self.z();
        self.inner.resize(zoom_size(size, z))
    }
    fn scale_factor(&self) -> f32 {
        self.inner.scale_factor() * self.z()
    }
    fn appearance(&self) -> WindowAppearance {
        self.inner.appearance()
    }
    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        self.inner.display()
    }
    fn mouse_position(&self) -> Point<Pixels> {
        unzoom_point(self.inner.mouse_position(), self.z())
    }
    fn modifiers(&self) -> Modifiers {
        self.inner.modifiers()
    }
    fn capslock(&self) -> Capslock {
        self.inner.capslock()
    }
    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        self.inner.set_input_handler(input_handler)
    }
    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.inner.take_input_handler()
    }
    fn set_text_input_configuration(&mut self, configuration: TextInputConfiguration) {
        self.inner.set_text_input_configuration(configuration)
    }
    fn prompt(&self, level: PromptLevel, msg: &str, detail: Option<&str>, answers: &[PromptButton]) -> Option<oneshot::Receiver<usize>> {
        self.inner.prompt(level, msg, detail, answers)
    }
    fn activate(&self) {
        self.inner.activate()
    }
    fn request_attention(&self) {
        self.inner.request_attention()
    }
    fn is_active(&self) -> bool {
        self.inner.is_active()
    }
    fn visibility(&self) -> WindowVisibility {
        self.inner.visibility()
    }
    fn is_hovered(&self) -> bool {
        self.inner.is_hovered()
    }
    fn background_appearance(&self) -> WindowBackgroundAppearance {
        self.inner.background_appearance()
    }
    fn set_title(&mut self, title: &str) {
        self.inner.set_title(title)
    }
    fn set_background_appearance(&self, background_appearance: WindowBackgroundAppearance) {
        self.inner.set_background_appearance(background_appearance)
    }
    fn minimize(&self) {
        self.inner.minimize()
    }
    fn zoom(&self) {
        self.inner.zoom()
    }
    fn toggle_fullscreen(&self) {
        self.inner.toggle_fullscreen()
    }
    fn is_fullscreen(&self) -> bool {
        self.inner.is_fullscreen()
    }
    fn debug_state(&self) -> serde_json::Value {
        self.inner.debug_state()
    }
    fn frame_waker(&self) -> Option<Rc<dyn Fn()>> {
        self.inner.frame_waker()
    }
    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.inner.on_request_frame(callback)
    }
    fn on_input(&self, mut callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        let shared = self.shared.clone();
        self.inner.on_input(Box::new(move |input| callback(unzoom_input(input, shared.zoom.get()))))
    }
    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.inner.on_active_status_change(callback)
    }
    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        self.inner.on_visibility_change(callback)
    }
    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.inner.on_hover_status_change(callback)
    }
    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        // The real window already calls `Shared::emit_resize` (see `ZoomWindow::new`).
        *self.shared.on_resize.borrow_mut() = Some(callback);
    }
    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_moved(callback)
    }
    fn on_display_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_display_changed(callback)
    }
    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.inner.on_should_close(callback)
    }
    fn on_hit_test_window_control(&self, callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
        self.inner.on_hit_test_window_control(callback)
    }
    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.inner.on_close(callback)
    }
    unsafe fn attach_native_view(&self, id: NativeViewId, view: std::ptr::NonNull<std::ffi::c_void>) -> Option<Box<dyn std::any::Any>> {
        // SAFETY: the caller's requirements are the same as for the forwarded method.
        unsafe { self.inner.attach_native_view(id, view) }
    }
    fn set_focused_native_view(&self, id: Option<NativeViewId>) {
        self.inner.set_focused_native_view(id)
    }
    fn on_hit_test_native_view(&self, mut callback: Box<dyn FnMut(Point<Pixels>) -> Option<NativeViewId>>) {
        let shared = self.shared.clone();
        self.inner.on_hit_test_native_view(Box::new(move |p| callback(unzoom_point(p, shared.zoom.get()))))
    }
    fn on_native_view_focused(&self, callback: Box<dyn FnMut(NativeViewId)>) {
        self.inner.on_native_view_focused(callback)
    }
    fn on_key_down_before_native_view(&self, callback: Box<dyn FnMut(KeyDownEvent) -> bool>) {
        self.inner.on_key_down_before_native_view(callback)
    }
    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_appearance_changed(callback)
    }
    fn on_button_layout_changed(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_button_layout_changed(callback)
    }
    fn draw(&self, scene: &Scene) {
        self.inner.draw(scene)
    }
    fn schedule_frame(&self) {
        self.inner.schedule_frame()
    }
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.inner.sprite_atlas()
    }
    fn is_subpixel_rendering_supported(&self) -> bool {
        self.inner.is_subpixel_rendering_supported()
    }
    fn get_title(&self) -> String {
        self.inner.get_title()
    }
    fn tabbed_windows(&self) -> Option<Vec<SystemWindowTab>> {
        self.inner.tabbed_windows()
    }
    fn tab_bar_visible(&self) -> bool {
        self.inner.tab_bar_visible()
    }
    fn set_edited(&mut self, edited: bool) {
        self.inner.set_edited(edited)
    }
    fn set_document_path(&self, path: Option<&Path>) {
        self.inner.set_document_path(path)
    }
    fn can_preview_files(&self) -> bool {
        self.inner.can_preview_files()
    }
    fn preview_file(&self, path: &Path, dismiss_keystrokes: Vec<KeybindingKeystroke>) {
        self.inner.preview_file(path, dismiss_keystrokes)
    }
    fn toggle_simple_fullscreen(&self) {
        self.inner.toggle_simple_fullscreen()
    }
    fn is_simple_fullscreen(&self) -> bool {
        self.inner.is_simple_fullscreen()
    }
    #[cfg(target_os = "macos")]
    fn set_traffic_light_position(&self, position: Point<Pixels>) {
        self.inner.set_traffic_light_position(zoom_point(position, self.z()))
    }
    #[cfg(target_os = "macos")]
    fn set_native_titlebar_visibility(&self, visible: bool) {
        self.inner.set_native_titlebar_visibility(visible)
    }
    fn show_character_palette(&self) {
        self.inner.show_character_palette()
    }
    fn titlebar_double_click(&self, is_resizable: bool, is_minimizable: bool) {
        self.inner.titlebar_double_click(is_resizable, is_minimizable)
    }
    fn on_move_tab_to_new_window(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_move_tab_to_new_window(callback)
    }
    fn on_merge_all_windows(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_merge_all_windows(callback)
    }
    fn on_select_previous_tab(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_select_previous_tab(callback)
    }
    fn on_select_next_tab(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_select_next_tab(callback)
    }
    fn on_toggle_tab_bar(&self, callback: Box<dyn FnMut()>) {
        self.inner.on_toggle_tab_bar(callback)
    }
    fn merge_all_windows(&self) {
        self.inner.merge_all_windows()
    }
    fn move_tab_to_new_window(&self) {
        self.inner.move_tab_to_new_window()
    }
    fn toggle_window_tab_overview(&self) {
        self.inner.toggle_window_tab_overview()
    }
    fn set_tabbing_identifier(&self, identifier: Option<String>) {
        self.inner.set_tabbing_identifier(identifier)
    }
    fn native_window_state(&self) -> Option<Vec<u8>> {
        self.inner.native_window_state()
    }
    fn restore_native_window_state(&self, state: &[u8]) {
        self.inner.restore_native_window_state(state)
    }
    #[cfg(target_os = "windows")]
    fn get_raw_handle(&self) -> windows::Win32::Foundation::HWND {
        self.inner.get_raw_handle()
    }
    fn inner_window_bounds(&self) -> WindowBounds {
        self.inner.inner_window_bounds()
    }
    fn request_decorations(&self, decorations: WindowDecorations) {
        self.inner.request_decorations(decorations)
    }
    fn show_window_menu(&self, position: Point<Pixels>) {
        self.inner.show_window_menu(zoom_point(position, self.z()))
    }
    fn start_window_move(&self) {
        self.inner.start_window_move()
    }
    fn can_start_external_drag(&self) -> bool {
        self.inner.can_start_external_drag()
    }
    fn start_external_drag(&self, payload: &ExternalDragPayload) -> bool {
        self.inner.start_external_drag(payload)
    }
    fn start_window_resize(&self, edge: ResizeEdge) {
        self.inner.start_window_resize(edge)
    }
    fn set_exclusive_zone(&self, zone: Pixels) {
        self.inner.set_exclusive_zone(zone * self.z())
    }
    fn set_input_region(&self, region: Option<&[Bounds<Pixels>]>) {
        let z = self.z();
        let region: Option<Vec<Bounds<Pixels>>> = region.map(|r| r.iter().map(|b| zoom_bounds(*b, z)).collect());
        self.inner.set_input_region(region.as_deref())
    }
    fn window_decorations(&self) -> Decorations {
        self.inner.window_decorations()
    }
    fn set_app_id(&mut self, app_id: &str) {
        self.inner.set_app_id(app_id)
    }
    fn map_window(&mut self) -> Result<()> {
        self.inner.map_window()
    }
    fn window_controls(&self) -> WindowControls {
        self.inner.window_controls()
    }
    fn set_client_inset(&self, inset: Pixels) {
        self.inner.set_client_inset(inset * self.z())
    }
    fn set_client_corner_radii(&self, radii: Corners<Pixels>) {
        let z = self.z();
        self.inner.set_client_corner_radii(Corners {
            top_left: radii.top_left * z,
            top_right: radii.top_right * z,
            bottom_right: radii.bottom_right * z,
            bottom_left: radii.bottom_left * z,
        })
    }
    fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.inner.gpu_specs()
    }
    fn update_ime_position(&self, bounds: Bounds<Pixels>) {
        self.inner.update_ime_position(zoom_bounds(bounds, self.z()))
    }
    fn insets(&self) -> WindowInsets {
        self.inner.insets()
    }
    fn on_insets_changed(&self, callback: Box<dyn FnMut(WindowInsets)>) {
        self.inner.on_insets_changed(callback)
    }
    fn set_back_handler(&self, callback: Box<dyn FnMut()>) {
        self.inner.set_back_handler(callback)
    }
    fn set_back_enabled(&self, enabled: bool) {
        self.inner.set_back_enabled(enabled)
    }
    fn show_soft_keyboard(&self) {
        self.inner.show_soft_keyboard()
    }
    fn hide_soft_keyboard(&self) {
        self.inner.hide_soft_keyboard()
    }
    fn text_input_state_changed(&self, change: TextInputStateChange) {
        self.inner.text_input_state_changed(change)
    }
    fn play_system_bell(&self) {
        self.inner.play_system_bell()
    }
    fn a11y_init(&self, callbacks: A11yCallbacks) {
        self.inner.a11y_init(callbacks)
    }
    fn a11y_tree_update(&self, tree_update: accesskit::TreeUpdate) {
        self.inner.a11y_tree_update(tree_update)
    }
    fn a11y_update_window_bounds(&self) {
        self.inner.a11y_update_window_bounds()
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the GPUI glob also brings in its own `test` macro.
    use super::{factor_for_level, unzoom_input};
    use gpui::{Modifiers, MouseButton, MouseDownEvent, PlatformInput, ScrollDelta, ScrollEvent, point, px};

    #[test]
    fn zoom_level_follows_vscode() {
        assert_eq!(factor_for_level(0.), 1.);
        assert!((factor_for_level(1.) - 1.2).abs() < 1e-6);
        assert!((factor_for_level(-2.) - 1. / 1.44).abs() < 1e-6);
        assert_eq!(factor_for_level(100.), factor_for_level(8.), "clamped");
    }

    #[test]
    fn input_positions_are_divided_by_zoom() {
        let down = |x: f32| {
            PlatformInput::MouseDown(MouseDownEvent { button: MouseButton::Left, position: point(px(x), px(x)), modifiers: Modifiers::default(), click_count: 1, first_mouse: false })
        };
        let PlatformInput::MouseDown(e) = unzoom_input(down(120.), 1.2) else { unreachable!() };
        assert!((e.position.x - px(100.)).abs() < px(0.001));
        let scroll = PlatformInput::Scroll(ScrollEvent { position: point(px(24.), px(0.)), delta: ScrollDelta::Pixels(point(px(0.), px(48.))), ..Default::default() });
        let PlatformInput::Scroll(e) = unzoom_input(scroll, 2.) else { unreachable!() };
        assert_eq!((e.position.x, e.delta.pixel_delta(px(1.)).y), (px(12.), px(24.)));
    }
}
