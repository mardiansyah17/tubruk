//! Application-level hooks GPUI doesn't offer: asking before the system quits the app, and the
//! standard About panel. Only does something on macOS; no-ops elsewhere.

/// Call `on_request` instead of quitting when the system asks the app to quit (Dock > Quit, logout, shutdown)
/// while a window has unsaved changes (`NSWindow.documentEdited`, set via GPUI's `set_window_edited`).
/// The app then quits by itself after [`allow_quit`]. Must be called before the app runs.
pub fn on_quit_request(on_request: impl Fn() + 'static) {
    imp::on_quit_request(Box::new(on_request));
}

/// The user already decided about the unsaved changes: the next quit isn't held back.
pub fn allow_quit() {
    imp::allow_quit();
}

/// The system's About panel (name, version, and icon from the bundle's Info.plist).
pub fn show_about() {
    imp::show_about();
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::ptr;

    use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
    use objc2::{class, msg_send, sel};

    // `NSApplicationTerminateReply`.
    const CANCEL: usize = 0;
    const NOW: usize = 1;

    thread_local! {
        static ON_REQUEST: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
        static ALLOWED: Cell<bool> = const { Cell::new(false) };
    }

    pub fn on_quit_request(on_request: Box<dyn Fn()>) {
        ON_REQUEST.set(Some(on_request));
        // GPUI's application delegate has no `applicationShouldTerminate:`, so AppKit quits without asking.
        let Some(delegate) = AnyClass::get(c"GPUIApplicationDelegate") else { return };
        // SAFETY: the signature matches the `Q@:@` encoding (NSUInteger, self, selector, sender); if GPUI
        // ever adds this method itself, `class_addMethod` leaves it alone.
        unsafe {
            let imp = std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize, Imp>(should_terminate);
            objc2::ffi::class_addMethod(ptr::from_ref(delegate).cast_mut(), sel!(applicationShouldTerminate:), imp, c"Q@:@".as_ptr());
        }
    }

    pub fn allow_quit() {
        ALLOWED.set(true);
    }

    unsafe extern "C-unwind" fn should_terminate(_: *mut AnyObject, _: Sel, app: *mut AnyObject) -> usize {
        // SAFETY: AppKit calls this on the main thread with the shared application.
        if ALLOWED.get() || !unsafe { has_edited_window(app) } {
            return NOW;
        }
        ON_REQUEST.with_borrow(|f| f.as_ref().map_or(NOW, |f| {
            f();
            CANCEL
        }))
    }

    unsafe fn has_edited_window(app: *mut AnyObject) -> bool {
        // SAFETY: `app` is an NSApplication; `windows` is an autoreleased NSArray of NSWindow.
        unsafe {
            let windows: *mut AnyObject = msg_send![app, windows];
            let count: usize = msg_send![windows, count];
            (0..count).any(|i| {
                let window: *mut AnyObject = msg_send![windows, objectAtIndex: i];
                let edited: Bool = msg_send![window, isDocumentEdited];
                edited.as_bool()
            })
        }
    }

    pub fn show_about() {
        // SAFETY: called from a menu action, on the main thread.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let _: () = msg_send![app, orderFrontStandardAboutPanel: ptr::null_mut::<AnyObject>()];
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn on_quit_request(_: Box<dyn Fn()>) {}
    pub fn allow_quit() {}
    pub fn show_about() {}
}
