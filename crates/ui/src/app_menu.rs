//! Native macOS menu bar. Its content comes from the `MENUS` table (same as the Windows titlebar menu),
//! between the application menu (Settings, Services, Hide, Quit) and the Window menu. GPUI shows the
//! shortcuts from the active keymap; items whose action isn't available in the focused element
//! are dimmed.

use gpui::{App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType, actions};

use crate::workspace::Workspace;

actions!(app_menu, [Quit, Hide, HideOthers, ShowAll, Minimize, Zoom]);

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
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-alt-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
    // ponytail: the app quits when the last Tubruk window closes, like on Windows. The usual Mac
    // behavior (app stays alive without windows, clicking the Dock icon opens a new one) needs
    // `cx.on_reopen` + New Window/Open Folder as global actions without a Workspace.
    cx.on_window_closed(|cx, _| {
        if !cx.windows().iter().any(|w| w.downcast::<Workspace>().is_some()) {
            cx.quit();
        }
    })
    .detach();
    cx.set_menus(menus());
}

fn with_active_window(cx: &mut App, f: impl FnOnce(&mut gpui::Window)) {
    if let Some(window) = cx.active_window() {
        window.update(cx, |_, window, _| f(window)).ok();
    }
}

/// Cmd+Q: ask to save per window in turn; Cancel in any of them cancels quitting.
fn quit(cx: &mut App) {
    let windows: Vec<_> = cx.windows().into_iter().filter_map(|w| w.downcast::<Workspace>()).collect();
    cx.spawn(async move |cx| {
        for window in windows {
            let confirm = window.update(cx, |workspace, window, cx| workspace.confirm_quit(window, cx));
            if let Ok(Some(confirm)) = confirm
                && !confirm.await
            {
                return;
            }
        }
        cx.update(|cx| cx.quit());
    })
    .detach();
}

fn menus() -> Vec<Menu> {
    let app = Menu::new(crate::APP_NAME).items([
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
        Menu::new(*title).items(items.iter().map(|item| match item {
            Some((label, command)) => command_item(label, command),
            None => MenuItem::separator(),
        }))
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
