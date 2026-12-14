//! GPUI view for one `terminal::Terminal` session: draws the screen per cell (ANSI colors from the
//! theme), the cursor, mouse selection, scrollback, and forwards the keyboard to the shell.
//!
//! The keyboard is captured via `intercept_keystrokes` before keybindings are processed, so
//! Ctrl+C, Ctrl+W, Esc, etc. reach the shell. Only shortcuts in `SKIP_SHELL` are still
//! run by the workspace.

use futures::StreamExt;
use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, Entity, EventEmitter, FocusHandle, Focusable, Font,
    FontStyle, FontWeight, GlobalElementId, Hsla, InspectorElementId, Keystroke, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, Pixels, Point, ScrollEvent, ShapedLine, StrikethroughStyle, Style, Subscription, Task, TextAlign, TextRun,
    UnderlineStyle, Window, div, fill, font, outline, point, prelude::*, px, relative, rgba, size,
};
use settings::Settings;
use terminal::{Cell, Color, Event, Key, Size, Terminal, TerminalConfig};
use theme::Theme;

/// Workbench commands whose shortcuts still go to the workspace even when the terminal is focused; all other keys
/// are sent to the shell (like `terminal.integrated.commandsToSkipShell` in VS Code).
const SKIP_SHELL: &[&str] = &[
    "workbench.action.showCommands",
    "workbench.action.quickOpen",
    "workbench.action.newWindow",
    "workbench.action.togglePanel",
    "workbench.action.terminal.toggleTerminal",
    "workbench.action.terminal.new",
    "workbench.action.terminal.split",
    "workbench.action.toggleSidebarVisibility",
    "workbench.view.explorer",
    "workbench.action.findInFiles",
    "workbench.action.openSettings",
    "workbench.action.openSettingsJson",
    "workbench.action.nextEditorInGroup",
    "workbench.action.previousEditorInGroup",
    "workbench.action.focusFirstEditorGroup",
    "workbench.action.focusSecondEditorGroup",
    "workbench.action.focusThirdEditorGroup",
    "claude-code.sendTerminalOutput",
];

/// Padding of the terminal contents from the left/right and top/bottom edges of the view.
const PAD_X: f32 = 10.;
const PAD_Y: f32 = 4.;

pub(crate) enum TerminalEvent {
    Title,
    Exited,
    /// Clicked: becomes the active terminal in its group.
    Focused,
    /// Right-click at this position (window coordinates): open the context menu.
    ContextMenu(Point<Pixels>),
}

#[derive(Clone, Copy)]
struct Palette {
    ansi: [Hsla; 16],
    foreground: Hsla,
    background: Hsla,
    cursor: Hsla,
    selection: Hsla,
}

const ANSI_NAMES: [&str; 8] = ["Black", "Red", "Green", "Yellow", "Blue", "Magenta", "Cyan", "White"];

impl Palette {
    fn new(theme: &Theme) -> Self {
        let c = |key: &str| -> Hsla { rgba(theme.color(key)).into() };
        let mut ansi = [Hsla::default(); 16];
        for (i, name) in ANSI_NAMES.iter().enumerate() {
            ansi[i] = c(&format!("terminal.ansi{name}"));
            ansi[i + 8] = c(&format!("terminal.ansiBright{name}"));
        }
        Self {
            ansi,
            foreground: c("terminal.foreground"),
            background: c("panel.background"),
            cursor: c("terminalCursor.foreground"),
            selection: c("terminal.selectionBackground"),
        }
    }

    fn color(&self, color: Color) -> Hsla {
        match color {
            Color::Foreground => self.foreground,
            Color::Background => self.background,
            Color::Ansi(i) => self.ansi[i as usize % 16],
            Color::Rgb(r, g, b) => rgba(u32::from_be_bytes([r, g, b, 0xff])).into(),
        }
    }
}

/// Terminal font along with its ligature features.
fn terminal_font(settings: &Settings) -> Font {
    let mut f = font(settings.terminal_font().to_string());
    f.features = gpui::FontFeatures(std::sync::Arc::new(settings.terminal_font_features()));
    f
}

/// Terminal cursor shape from `terminal.integrated.cursorStyle`.
pub(crate) fn cursor_shape(settings: &Settings) -> terminal::CursorShape {
    match settings.terminal_cursor_style.as_str() {
        "line" => terminal::CursorShape::Beam,
        "underline" => terminal::CursorShape::Underline,
        _ => terminal::CursorShape::Block,
    }
}

/// A piece of one line's text drawn at once: start column, text, and a sample cell for
/// its style. Non-ASCII characters stand alone so they always land exactly on their column even if
/// the fallback font's glyph width differs.
fn segments(line: &[Cell]) -> Vec<(usize, String, Cell)> {
    let same = |a: &Cell, b: &Cell| {
        (a.fg, a.bold, a.italic, a.dim, a.underline, a.strike) == (b.fg, b.bold, b.italic, b.dim, b.underline, b.strike)
    };
    let mut out: Vec<(usize, String, Cell)> = Vec::new();
    let mut prev_ascii = false;
    for (col, cell) in line.iter().enumerate() {
        let ascii = cell.c.is_ascii() && !cell.wide;
        match out.last_mut() {
            Some((_, text, style)) if ascii && prev_ascii && same(style, cell) => text.push(cell.c),
            _ => out.push((col, cell.c.to_string(), *cell)),
        }
        prev_ascii = ascii;
    }
    // Plain spaces don't need to be drawn.
    out.retain(|(_, text, style)| style.underline || style.strike || !text.chars().all(|c| c == ' '));
    out
}

pub(crate) struct TerminalView {
    terminal: Option<Terminal>,
    /// Tab title: from the program (OSC) or the shell name.
    pub(crate) title: String,
    /// Shell name (program file name, e.g. `pwsh`, `bash`).
    pub(crate) shell_name: String,
    /// Icon in the session list (e.g. Git for Git Bash).
    pub(crate) icon: crate::icons::Icon,
    error: Option<String>,
    focus_handle: FocusHandle,
    font: Font,
    font_size: Pixels,
    /// Line height multiplier (`terminal.integrated.lineHeight`).
    line_scale: f32,
    palette: Palette,
    /// Cell area, width and height of one cell in the last frame; for mapping the mouse.
    grid: Option<(Bounds<Pixels>, Pixels, Pixels)>,
    selecting: bool,
    /// Leftover touchpad scroll (px) not yet amounting to a full line.
    scroll_rest: Pixels,
    _events: Task<()>,
    _intercept: Subscription,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl TerminalView {
    pub(crate) fn new(config: TerminalConfig, settings: &Settings, theme: &Theme, cx: &mut Context<Self>) -> Self {
        let shell_name = std::path::Path::new(&config.shell)
            .file_stem()
            .map_or_else(|| config.shell.clone(), |s| s.to_string_lossy().into_owned());
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<Event>();
        let size = Size { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
        let (terminal, error) = match Terminal::spawn(&config, size, move |e| {
            let _ = tx.unbounded_send(e);
        }) {
            Ok(t) => (Some(t), None),
            Err(e) => (None, Some(format!("Failed to run {}: {e}", config.shell))),
        };
        let events = cx.spawn(async move |this, cx| {
            while let Some(first) = rx.next().await {
                // Bursts of output are merged into one render.
                let mut events = vec![first];
                while let Ok(more) = rx.try_recv() {
                    events.push(more);
                }
                if this.update(cx, |this, cx| events.into_iter().for_each(|e| this.on_event(e, cx))).is_err() {
                    break;
                }
            }
        });
        let weak = cx.weak_entity();
        let intercept = cx.intercept_keystrokes(move |event, window, cx| {
            let Some(view) = weak.upgrade() else { return };
            let focus = view.read(cx).focus_handle.clone();
            if !focus.is_focused(window) || skips_shell(&event.keystroke, window, &focus) {
                return;
            }
            if view.update(cx, |view, cx| view.handle_key(&event.keystroke, cx)) {
                cx.stop_propagation();
            }
        });
        Self {
            terminal,
            title: shell_name.clone(),
            shell_name,
            icon: crate::icons::Icon::Terminal,
            error,
            focus_handle: cx.focus_handle(),
            font: terminal_font(settings),
            font_size: px(settings.terminal_font_size),
            line_scale: settings.terminal_line_height,
            palette: Palette::new(theme),
            grid: None,
            selecting: false,
            scroll_rest: px(0.),
            _events: events,
            _intercept: intercept,
        }
    }

    /// Sends text to the shell as if typed.
    pub(crate) fn send_text(&self, text: &str) {
        if let Some(t) = &self.terminal {
            t.write(text.as_bytes().to_vec());
        }
    }

    pub(crate) fn has_selection(&self) -> bool {
        self.terminal.as_ref().is_some_and(|t| t.selected_text().is_some())
    }

    pub(crate) fn copy(&self, cx: &mut Context<Self>) {
        if let Some(text) = self.terminal.as_ref().and_then(Terminal::selected_text) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(crate) fn paste(&self, cx: &mut Context<Self>) {
        if let (Some(t), Some(text)) = (&self.terminal, cx.read_from_clipboard().and_then(|c| c.text())) {
            t.paste(&text);
        }
    }

    pub(crate) fn select_all(&self, cx: &mut Context<Self>) {
        if let Some(t) = &self.terminal {
            t.select_all();
            cx.notify();
        }
    }

    /// Clears scrollback and screen; the shell redraws the prompt at the top.
    pub(crate) fn clear(&self, cx: &mut Context<Self>) {
        if let Some(t) = &self.terminal {
            t.clear_history();
            t.write(clear_bytes(&self.shell_name));
            cx.notify();
        }
    }

    /// Text for Claude Code: the selection, or the visible screen if there's no selection.
    pub(crate) fn claude_text(&self) -> Option<String> {
        let t = self.terminal.as_ref()?;
        Some(t.selected_text().unwrap_or_else(|| t.snapshot().text())).filter(|s| !s.trim().is_empty())
    }

    pub(crate) fn set_theme(&mut self, theme: &Theme, cx: &mut Context<Self>) {
        self.palette = Palette::new(theme);
        cx.notify();
    }

    /// Changes the font and its size; the grid size (pty columns/rows) adjusts on the next frame.
    pub(crate) fn set_settings(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        self.font = terminal_font(settings);
        self.font_size = px(settings.terminal_font_size);
        self.line_scale = settings.terminal_line_height;
        cx.notify();
    }

    fn on_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Wakeup | Event::Bell => cx.notify(),
            Event::Title(title) => {
                self.title = if title.trim().is_empty() { self.shell_name.clone() } else { title };
                cx.emit(TerminalEvent::Title);
            }
            Event::Exited => {
                self.terminal = None;
                cx.emit(TerminalEvent::Exited);
            }
        }
    }

    /// Key press while the terminal is focused; `true` if handled (not passed on to keybindings).
    fn handle_key(&mut self, k: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(terminal) = &self.terminal else { return false };
        let m = k.modifiers;
        match clipboard_key(&m, &k.key, terminal.selected_text().is_some(), platform::MACOS) {
            Some(Clip::Copy) => {
                if let Some(text) = terminal.selected_text() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    terminal.clear_selection();
                    cx.notify();
                }
                return true;
            }
            Some(Clip::Paste) => {
                if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                    terminal.paste(&text);
                }
                return true;
            }
            None => {}
        }
        // Cmd on macOS (and Win) stays for application shortcuts.
        if m.platform {
            return false;
        }
        let key = Key { key: &k.key, text: k.key_char.as_deref(), ctrl: m.control, alt: m.alt, shift: m.shift };
        let sent = terminal.key(&key);
        if sent {
            terminal.clear_selection();
        }
        sent
    }

    /// Cell under `position`: (row, column, in the right half of the cell).
    fn cell_at(&self, position: Point<Pixels>) -> Option<(usize, usize, bool)> {
        let (area, cw, lh) = self.grid?;
        let x = ((position.x - area.left()) / cw).max(0.);
        let y = ((position.y - area.top()) / lh).max(0.);
        Some((y as usize, x as usize, x.fract() >= 0.5))
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        cx.emit(TerminalEvent::Focused);
        if let (Some(terminal), Some((row, col, right))) = (&self.terminal, self.cell_at(event.position)) {
            terminal.start_selection(row, col, right, event.click_count);
            self.selecting = true;
            cx.notify();
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selecting || event.pressed_button != Some(MouseButton::Left) {
            self.selecting = false;
            return;
        }
        if let (Some(terminal), Some((row, col, right))) = (&self.terminal, self.cell_at(event.position)) {
            terminal.extend_selection(row, col, right);
            cx.notify();
        }
    }

    fn mouse_up(&mut self, cx: &mut Context<Self>) {
        self.selecting = false;
        // A click without dragging doesn't leave a one-character selection.
        if let Some(terminal) = &self.terminal
            && terminal.selected_text().is_none()
        {
            terminal.clear_selection();
        }
        cx.notify();
    }

    fn scroll_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let (Some(terminal), Some((_, _, lh))) = (&self.terminal, self.grid) else { return };
        self.scroll_rest += event.delta.pixel_delta(lh).y;
        let lines = (self.scroll_rest / lh).trunc() as i32;
        if lines == 0 {
            return;
        }
        self.scroll_rest -= lh * lines as f32;
        // Full-screen programs have no scrollback: the mouse wheel becomes up/down arrows.
        if terminal.snapshot().alt_screen {
            let key = Key { key: if lines > 0 { "up" } else { "down" }, ..Key::default() };
            for _ in 0..lines.unsigned_abs() {
                terminal.key(&key);
            }
        } else {
            terminal.scroll(lines);
        }
        cx.notify();
    }
}

#[derive(Debug, PartialEq)]
enum Clip {
    Copy,
    Paste,
}

/// Terminal clipboard keys. Windows/Linux: Ctrl+C copies if there's a selection (otherwise ^C to the
/// shell), Ctrl+Shift+C always copies, Ctrl+V pastes. macOS: Cmd+C / Cmd+V, while Ctrl
/// always reaches the shell (^C, ^V) like Terminal.app.
fn clipboard_key(m: &gpui::Modifiers, key: &str, has_selection: bool, mac: bool) -> Option<Clip> {
    let held = if mac { m.platform && !m.control } else { m.control && !m.platform };
    match key {
        _ if !held => None,
        "c" if mac || m.shift || has_selection => Some(Clip::Copy),
        "v" => Some(Clip::Paste),
        _ => None,
    }
}

/// Input that makes `shell` clear its screen: Ctrl+L (PowerShell, bash, zsh, fish),
/// or Esc (discard the line being typed) + `cls` for cmd.exe, which ignores Ctrl+L.
// ponytail: if a program is running in cmd.exe, `cls` reaches that program, not
// cmd. The complete fix is `ClearPseudoConsole` in ConPTY, which alacritty doesn't expose.
fn clear_bytes(shell: &str) -> &'static [u8] {
    if shell.eq_ignore_ascii_case("cmd") { b"\x1bcls\r" } else { b"\x0c" }
}

/// This keystroke is a single shortcut (not a chord) belonging to one of the commands in `SKIP_SHELL`.
/// Looked up from the terminal side (`focus`), so bindings with a `Terminal` context are counted too.
fn skips_shell(keystroke: &Keystroke, window: &Window, focus: &FocusHandle) -> bool {
    SKIP_SHELL.iter().filter_map(|name| crate::command_action(name)).any(|action| {
        window.bindings_for_action_in(&*action(), focus).iter().any(|b| {
            matches!(b.keystrokes(), [k] if k.inner().key == keystroke.key && k.inner().modifiers == keystroke.modifiers)
        })
    })
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(self.palette.background)
            .cursor(CursorStyle::IBeam);
        if let Some(error) = &self.error {
            return root.p_3().text_color(self.palette.ansi[1]).child(error.clone());
        }
        root.on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            // The selection is kept: the context menu uses it (Copy, Send to Claude Code).
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    cx.emit(TerminalEvent::Focused);
                    cx.emit(TerminalEvent::ContextMenu(e.position));
                }),
            )
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.mouse_up(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| this.mouse_up(cx)))
            .on_scroll(cx.listener(Self::scroll_wheel))
            .child(TerminalElement { view: cx.entity() })
    }
}

struct TerminalElement {
    view: Entity<TerminalView>,
}

struct Prepaint {
    area: Bounds<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    backgrounds: Vec<(Bounds<Pixels>, Hsla)>,
    texts: Vec<(Point<Pixels>, ShapedLine)>,
    cursor: Option<CursorPaint>,
}

/// Cursor: block/line, filled or outline only (terminal not focused), and the character under
/// the block redrawn with the background color.
struct CursorPaint {
    bounds: Bounds<Pixels>,
    solid: bool,
    glyph: Option<(Point<Pixels>, ShapedLine)>,
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let view = self.view.read(cx);
        let palette = view.palette;
        let font_size = view.font_size;
        let line_height = (font_size * 1.35 * view.line_scale.clamp(1., 3.)).round();
        let run = |len: usize, cell: &Cell, color: Hsla| {
            let mut f = view.font.clone();
            if cell.bold {
                f.weight = FontWeight::BOLD;
            }
            if cell.italic {
                f.style = FontStyle::Italic;
            }
            let color = if cell.dim { color.opacity(0.6) } else { color };
            TextRun {
                len,
                font: f,
                color,
                background_color: None,
                underline: cell.underline.then_some(UnderlineStyle { thickness: px(1.), color: Some(color), wavy: false }),
                strikethrough: cell.strike.then_some(StrikethroughStyle { thickness: px(1.), color: Some(color) }),
            }
        };
        let shape = |text: String, cell: &Cell, color: Hsla, window: &mut Window| {
            let runs = [run(text.len(), cell, color)];
            window.text_system().shape_line(text.into(), font_size, &runs, None)
        };
        let blank = Cell { c: 'M', ..Cell::default() };
        let cell_width = shape("M".into(), &blank, palette.foreground, window).width();
        let area = Bounds::new(
            bounds.origin + point(px(PAD_X), px(PAD_Y)),
            size((bounds.size.width - px(2. * PAD_X)).max(px(0.)), (bounds.size.height - px(2. * PAD_Y)).max(px(0.))),
        );
        let mut out =
            Prepaint { area, cell_width, line_height, backgrounds: Vec::new(), texts: Vec::new(), cursor: None };
        let Some(terminal) = &view.terminal else { return out };
        let cols = ((area.size.width / cell_width).floor() as u16).max(2);
        let rows = ((area.size.height / line_height).floor() as u16).max(1);
        terminal.resize(Size { cols, rows, cell_width: f32::from(cell_width) as u16, cell_height: f32::from(line_height) as u16 });
        let screen = terminal.snapshot();
        let cell_x = |col: usize| area.left() + cell_width * col as f32;
        for (row, line) in screen.lines.iter().enumerate() {
            let y = area.top() + line_height * row as f32;
            // Background: adjacent cells with the same color become one rectangle.
            let mut col = 0;
            while col < line.len() {
                let bg = if line[col].selected { Some(palette.selection) } else {
                    (line[col].bg != Color::Background).then(|| palette.color(line[col].bg))
                };
                let start = col;
                while col < line.len() && (line[col].selected, line[col].bg) == (line[start].selected, line[start].bg) {
                    col += 1;
                }
                if let Some(bg) = bg {
                    out.backgrounds.push((Bounds::new(point(cell_x(start), y), size(cell_width * (col - start) as f32, line_height)), bg));
                }
            }
            for (col, text, style) in segments(line) {
                let shaped = shape(text, &style, palette.color(style.fg), window);
                out.texts.push((point(cell_x(col), y), shaped));
            }
        }
        if let Some(c) = screen.cursor {
            let focused = view.focus_handle.is_focused(window);
            let origin = point(cell_x(c.col), area.top() + line_height * c.row as f32);
            let cell = screen.lines.get(c.row).and_then(|l| l.get(c.col)).copied().unwrap_or_default();
            let cell_w = cell_width * if cell.wide { 2. } else { 1. };
            let bounds = match (c.beam, c.underline) {
                (_, true) => Bounds::new(point(origin.x, origin.y + line_height - px(2.)), size(cell_w, px(2.))),
                (true, false) => Bounds::new(origin, size(px(2.), line_height)),
                (false, false) => Bounds::new(origin, size(cell_w, line_height)),
            };
            let glyph = (focused && !c.beam && cell.c != ' ')
                .then(|| (origin, shape(cell.c.to_string(), &cell, palette.background, window)));
            out.cursor = Some(CursorPaint { bounds, solid: focused || c.beam, glyph });
        }
        out
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        p: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let palette = self.view.read(cx).palette;
        for (b, color) in &p.backgrounds {
            window.paint_quad(fill(*b, *color));
        }
        for (origin, line) in &p.texts {
            line.paint(*origin, p.line_height, TextAlign::Left, None, window, cx).ok();
        }
        if let Some(c) = &p.cursor {
            match c.solid {
                true => window.paint_quad(fill(c.bounds, palette.cursor)),
                false => window.paint_quad(outline(c.bounds, palette.cursor, gpui::BorderStyle::Solid)),
            }
            if let Some((origin, line)) = &c.glyph {
                line.paint(*origin, p.line_height, TextAlign::Left, None, window, cx).ok();
            }
        }
        let grid = (p.area, p.cell_width, p.line_height);
        self.view.update(cx, |view, _| view.grid = Some(grid));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(text: &str) -> Vec<Cell> {
        text.chars().map(|c| Cell { c, ..Cell::default() }).collect()
    }

    #[test]
    fn segments_split_on_style_and_non_ascii() {
        let mut line = cells("ab  cé d  ");
        line[1].bold = true;
        let segs: Vec<(usize, String)> = segments(&line).into_iter().map(|(c, t, _)| (c, t)).collect();
        assert_eq!(segs, vec![(0, "a".into()), (1, "b".into()), (2, "  c".into()), (5, "é".into()), (6, " d  ".into())]);
        assert!(segments(&cells("    ")).is_empty(), "plain spaces skipped");
    }

    #[test]
    fn skip_shell_commands_exist() {
        for name in SKIP_SHELL {
            assert!(crate::command_action(name).is_some(), "{name} missing from COMMANDS");
        }
    }

    #[test]
    fn clipboard_keys_follow_os() {
        let ctrl = gpui::Modifiers { control: true, ..Default::default() };
        let ctrl_shift = gpui::Modifiers { control: true, shift: true, ..Default::default() };
        let cmd = gpui::Modifiers { platform: true, ..Default::default() };
        // Windows/Linux.
        assert_eq!(clipboard_key(&ctrl, "c", false, false), None, "^C to the shell without a selection");
        assert_eq!(clipboard_key(&ctrl, "c", true, false), Some(Clip::Copy));
        assert_eq!(clipboard_key(&ctrl_shift, "c", false, false), Some(Clip::Copy));
        assert_eq!(clipboard_key(&ctrl, "v", false, false), Some(Clip::Paste));
        assert_eq!(clipboard_key(&cmd, "c", true, false), None, "the Win key isn't copy");
        // macOS.
        assert_eq!(clipboard_key(&ctrl, "c", true, true), None, "^C always to the shell");
        assert_eq!(clipboard_key(&ctrl, "v", false, true), None);
        assert_eq!(clipboard_key(&cmd, "c", false, true), Some(Clip::Copy));
        assert_eq!(clipboard_key(&cmd, "v", false, true), Some(Clip::Paste));
        assert_eq!(clipboard_key(&cmd, "k", false, true), None);
    }

    #[test]
    fn cmd_clears_with_cls() {
        assert_eq!(clear_bytes("CMD"), b"\x1bcls\r");
        assert_eq!(clear_bytes("pwsh"), b"\x0c");
    }
}
