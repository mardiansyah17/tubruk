//! Native macOS menu bar. Its content comes from the `MENUS` table (same as the Windows titlebar menu),
//! between the application menu (Settings, Services, Hide, Quit) and the Window menu. GPUI shows the
//! shortcuts from the active keymap; items whose action isn't available in the focused element
//! are dimmed. Also the macOS app life cycle: the app stays alive without windows, the Dock icon and menu,
//! files opened from Finder, and quitting from the Dock or by logging out.

use std::path::{Path, PathBuf};

use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use futures::{FutureExt, StreamExt};
use gpui::{Action, App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType, WindowHandle, actions};

use crate::workspace::{NewFile, NewWindow, Open, OpenFolder, OpenRecent, OpenSettingsUi, Workspace, open_window};

actions!(app_menu, [About, Quit, Hide, HideOthers, ShowAll, Minimize, Zoom, CloseWindow, ToggleFullScreen]);

enum Request {
    /// Files/folders opened from Finder, the Dock, or `open -a Tubruk`.
    Open(Vec<PathBuf>),
    /// The system wants to quit while there are unsaved changes.
    Quit,
}

/// Requests from the system to the running app (macOS; never any on other OSes).
pub struct SystemRequests(UnboundedReceiver<Request>);

impl SystemRequests {
    /// Must be called before the app runs, otherwise the files that launched it are missed.
    pub fn listen(app: &gpui::Application) -> Self {
        let (tx, rx) = unbounded();
        if platform::MACOS {
            let quit = tx.clone();
            platform::app_lifecycle::on_quit_request(move || drop(quit.unbounded_send(Request::Quit)));
            app.on_open_urls(move |urls| {
                let paths = urls.iter().filter_map(|u| lsp::uri_to_path(u)).collect();
                tx.unbounded_send(Request::Open(paths)).ok();
            });
            // Dock icon clicked without a visible window (AppKit restores minimized ones itself).
            app.on_reopen(|cx| {
                if workspaces(cx).is_empty() {
                    open(crate::folder_to_restore().into_iter().collect(), cx);
                }
            });
        }
        Self(rx)
    }

    /// Paths for the first window: those the app was launched with from Finder, otherwise `paths`.
    pub fn launch_paths(mut self, paths: Vec<PathBuf>) -> (Vec<PathBuf>, Self) {
        match self.0.next().now_or_never() {
            Some(Some(Request::Open(opened))) if !opened.is_empty() => (opened, self),
            _ => (paths, self),
        }
    }

    /// Handle requests for as long as the app runs.
    pub fn serve(mut self, cx: &App) {
        cx.spawn(async move |cx| {
            while let Some(request) = self.0.next().await {
                cx.update(|cx| match request {
                    Request::Open(paths) => open_paths(paths, cx),
                    Request::Quit => quit(cx),
                });
            }
        })
        .detach();
    }
}

fn workspaces(cx: &App) -> Vec<WindowHandle<Workspace>> {
    cx.windows().into_iter().filter_map(|w| w.downcast::<Workspace>()).collect()
}

fn open(paths: Vec<PathBuf>, cx: &mut App) {
    if let Err(e) = open_window(paths, Vec::new(), cx) {
        eprintln!("failed to open window: {e:#}");
    }
    cx.activate(true);
}

/// Which window gets `path`, from the folder open in each window (`None` = no folder): the index into
/// `roots`, or `None` for a new window. A folder never replaces the one a window has open; a file goes to
/// the window whose folder contains it, otherwise to the `active` one.
fn target_window(path: &Path, is_dir: bool, roots: &[Option<PathBuf>], active: Option<usize>) -> Option<usize> {
    if is_dir {
        let same = roots.iter().position(|r| r.as_deref() == Some(path));
        return same.or_else(|| roots.iter().position(Option::is_none));
    }
    let inside = roots.iter().position(|r| r.as_ref().is_some_and(|r| path.starts_with(r)));
    inside.or(active).or((!roots.is_empty()).then_some(0))
}

fn open_paths(paths: Vec<PathBuf>, cx: &mut App) {
    for path in paths {
        let windows = workspaces(cx);
        let roots: Vec<Option<PathBuf>> = windows.iter().map(|w| w.read(cx).ok().and_then(|w| w.root().map(PathBuf::from))).collect();
        let active = cx.active_window().and_then(|a| windows.iter().position(|w| w.window_id() == a.window_id()));
        match target_window(&path, path.is_dir(), &roots, active).map(|i| windows[i]) {
            Some(window) => {
                window
                    .update(cx, |workspace, window, cx| {
                        if workspace.root() != Some(path.as_path()) {
                            workspace.open_path(path, window, cx);
                        }
                        window.activate_window();
                    })
                    .ok();
                cx.activate(true);
            }
            None => open(vec![path], cx),
        }
    }
}

/// Make `A` usable without any window: open an empty one and run it there. With a window open, `Workspace`
/// handles the action before it gets here.
fn in_new_window<A: Action + Clone>(cx: &mut App) {
    cx.on_action(|action: &A, cx| {
        if !workspaces(cx).is_empty() {
            return;
        }
        open(Vec::new(), cx);
        if let Some(window) = workspaces(cx).first() {
            let action = action.boxed_clone();
            window.update(cx, |_, window, cx| window.dispatch_action(action, cx)).ok();
        }
    });
}

/// Install the native menu and application-level actions. Does nothing outside macOS (the menu
/// is drawn in the titlebar). Called before the default and user keymaps are bound, so both
/// can override Cmd+Q/H/M.
pub fn install(cx: &mut App) {
    if !platform::MACOS {
        return;
    }
    cx.on_action(|_: &Quit, cx| quit(cx));
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Minimize, cx| with_active_window(cx, |w| w.minimize_window()));
    cx.on_action(|_: &Zoom, cx| with_active_window(cx, |w| w.zoom_window()));
    cx.on_action(|_: &About, _| platform::app_lifecycle::show_about());
    cx.on_action(|_: &ToggleFullScreen, cx| with_active_window(cx, |w| w.toggle_fullscreen()));
    cx.on_action(|_: &CloseWindow, cx| {
        if let Some(window) = cx.active_window().and_then(|w| w.downcast::<Workspace>()) {
            window.update(cx, |workspace, window, cx| workspace.close_window(window, cx)).ok();
        }
    });
    cx.on_action(|_: &NewWindow, cx| open(Vec::new(), cx));
    in_new_window::<NewFile>(cx);
    in_new_window::<Open>(cx);
    in_new_window::<OpenFolder>(cx);
    in_new_window::<OpenRecent>(cx);
    in_new_window::<OpenSettingsUi>(cx);
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-shift-w", CloseWindow, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
    ]);
    cx.set_menus(menus());
    cx.set_dock_menu(vec![command_item("New Window", "workbench.action.newWindow")]);
}

fn with_active_window(cx: &mut App, f: impl FnOnce(&mut gpui::Window)) {
    if let Some(window) = cx.active_window() {
        window.update(cx, |_, window, _| f(window)).ok();
    }
}

/// Cmd+Q: ask to save per window in turn; Cancel in any of them cancels quitting.
fn quit(cx: &mut App) {
    quit_after(|_| true, cx);
}

/// Like [`quit`], but once every window has agreed, `before` runs and may still call off quitting (`false`).
pub(crate) fn quit_after(before: impl FnOnce(&mut App) -> bool + 'static, cx: &mut App) {
    let windows = workspaces(cx);
    cx.spawn(async move |cx| {
        for window in windows {
            let confirm = window.update(cx, |workspace, window, cx| {
                let confirm = workspace.confirm_quit(window, cx);
                if confirm.is_some() {
                    window.activate_window();
                }
                confirm
            });
            if let Ok(Some(confirm)) = confirm
                && !confirm.await
            {
                return;
            }
        }
        cx.update(|cx| {
            if before(cx) {
                platform::app_lifecycle::allow_quit();
                cx.quit();
            }
        });
    })
    .detach();
}

fn menus() -> Vec<Menu> {
    let app = Menu::new(crate::APP_NAME).items([
        MenuItem::action(format!("About {}", crate::APP_NAME), About),
        MenuItem::separator(),
        command_item("Settings…", "workbench.action.openSettings"),
        MenuItem::separator(),
        MenuItem::os_submenu("Services", SystemMenuType::Services),
        MenuItem::separator(),
        MenuItem::action(format!("Hide {}", crate::APP_NAME), Hide),
        MenuItem::action("Hide Others", HideOthers),
        MenuItem::action("Show All", ShowAll),
        MenuItem::separator(),
        MenuItem::action(format!("Quit {}", crate::APP_NAME), Quit),
    ]);
    let from_table = crate::MENUS.iter().map(|(title, items)| {
        let extra = match *title {
            "File" => vec![MenuItem::action("Close Window", CloseWindow)],
            "View" => vec![MenuItem::separator(), MenuItem::action("Toggle Full Screen", ToggleFullScreen)],
            _ => Vec::new(),
        };
        let shared = items.iter().map(|item| match item {
            Some((label, command)) => command_item(label, command),
            None => MenuItem::separator(),
        });
        Menu::new(*title).items(shared.chain(extra))
    });
    let window = Menu::new("Window").items([MenuItem::action("Minimize", Minimize), MenuItem::action("Zoom", Zoom)]);
    // Help is always rightmost on macOS.
    let (help, rest): (Vec<Menu>, Vec<Menu>) = from_table.partition(|m| m.name.as_ref() == "Help");
    std::iter::once(app).chain(rest).chain([window]).chain(help).collect()
}

/// Menu item for a command in `COMMANDS`. Undo/Redo/Cut/Copy/Paste/Select All are also mapped to
/// the standard macOS actions so they work in system dialogs (Open/Save).
fn command_item(label: &str, command: &str) -> MenuItem {
    let action = crate::command_action(command).map_or_else(|| Box::new(gpui::NoAction) as Box<dyn gpui::Action>, |f| f());
    MenuItem::Action { name: label.to_string().into(), action, os_action: os_action(command), checked: false, disabled: false }
}

fn os_action(command: &str) -> Option<OsAction> {
    Some(match command {
        "undo" => OsAction::Undo,
        "redo" => OsAction::Redo,
        "editor.action.clipboardCutAction" => OsAction::Cut,
        "editor.action.clipboardCopyAction" => OsAction::Copy,
        "editor.action.clipboardPasteAction" => OsAction::Paste,
        "editor.action.selectAll" => OsAction::SelectAll,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opened_paths_find_their_window() {
        let roots = [Some(PathBuf::from("/a")), None, Some(PathBuf::from("/b"))];
        let target = |path: &str, is_dir: bool| target_window(Path::new(path), is_dir, &roots, Some(1));
        assert_eq!(target("/b/x.rs", false), Some(2), "the window whose folder contains it");
        assert_eq!(target("/c/x.rs", false), Some(1), "otherwise the active one");
        assert_eq!(target("/b", true), Some(2), "folder already open");
        assert_eq!(target("/c", true), Some(1), "window without a folder");
        assert_eq!(target_window(Path::new("/c"), true, &roots[..1], Some(0)), None, "never replaces an open folder");
        assert_eq!(target_window(Path::new("/x.rs"), false, &[], None), None);
    }

    #[test]
    fn menus_wrap_table_with_app_and_window_menus() {
        let names: Vec<String> = menus().iter().map(|m| m.name.to_string()).collect();
        assert_eq!(names.first().map(String::as_str), Some(crate::APP_NAME));
        assert_eq!(names.last().map(String::as_str), Some("Help"), "Help is rightmost");
        assert_eq!(names[names.len() - 2], "Window");
        assert_eq!(names.len(), crate::MENUS.len() + 2);
        assert!(matches!(os_action("editor.action.clipboardCopyAction"), Some(OsAction::Copy)));
        assert!(os_action("workbench.action.files.save").is_none());
    }
}
