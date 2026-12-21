//! Integrated terminal: the shell runs in a pseudo-terminal (ConPTY on Windows, pty on Unix,
//! via `alacritty_terminal::tty`) and is emulated by `alacritty_terminal`. The UI reads the screen
//! via `Terminal::snapshot` and sends input as bytes (`key_bytes` translates keys).

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use alacritty_terminal::event::{Event as AlacEvent, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color as AnsiColor, CursorStyle, NamedColor};
pub use alacritty_terminal::vte::ansi::CursorShape;

/// Configuration for running one terminal session.
pub struct TerminalConfig {
    pub shell: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Number of history lines kept (`terminal.integrated.scrollback`).
    pub scrollback: usize,
    /// Cursor shape while the program doesn't request one itself (`terminal.integrated.cursorStyle`).
    pub cursor_shape: CursorShape,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self { shell: platform::default_shell(), args: Vec::new(), cwd: None, scrollback: 1000, cursor_shape: CursorShape::Block }
    }
}

/// Screen size in cells and the size of one cell (px, for programs that ask for it).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl Size {
    fn window(self) -> WindowSize {
        WindowSize { num_lines: self.rows, num_cols: self.cols, cell_width: self.cell_width, cell_height: self.cell_height }
    }

    fn term(self) -> TermSize {
        TermSize::new(self.cols as usize, self.rows as usize)
    }
}

/// Notifications from the terminal to the UI (called from the I/O thread).
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Screen content changed.
    Wakeup,
    /// Title from the program (escape OSC 0/2); empty = back to the shell name.
    Title(String),
    Bell,
    /// The shell has exited.
    Exited,
}

/// Forwards alacritty events to the UI, and answers requests that must be written back to
/// the pty (cursor position report, screen size).
#[derive(Clone)]
struct Listener {
    on_event: Arc<dyn Fn(Event) + Send + Sync>,
    sender: Arc<OnceLock<EventLoopSender>>,
    size: Arc<Mutex<Size>>,
}

impl Listener {
    fn write(&self, text: String) {
        if let Some(sender) = self.sender.get() {
            let _ = sender.send(Msg::Input(Cow::Owned(text.into_bytes())));
        }
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: AlacEvent) {
        let out = match event {
            AlacEvent::Wakeup => Event::Wakeup,
            AlacEvent::Title(title) => Event::Title(title),
            AlacEvent::ResetTitle => Event::Title(String::new()),
            AlacEvent::Bell => Event::Bell,
            AlacEvent::ChildExit(_) | AlacEvent::Exit => Event::Exited,
            AlacEvent::PtyWrite(text) => return self.write(text),
            AlacEvent::TextAreaSizeRequest(format) => return self.write(format(self.size.lock().unwrap().window())),
            // ponytail: OSC 52 clipboard and color requests (OSC 4/10/11) are not answered.
            _ => return,
        };
        (self.on_event)(out);
    }
}

/// One shell session. The shell is terminated when dropped.
pub struct Terminal {
    term: Arc<FairMutex<Term<Listener>>>,
    sender: EventLoopSender,
    size: Arc<Mutex<Size>>,
}

impl Terminal {
    /// Run the shell in a pty of size `size`. `on_event` is called from the I/O thread.
    pub fn spawn(config: &TerminalConfig, size: Size, on_event: impl Fn(Event) + Send + Sync + 'static) -> io::Result<Self> {
        let env = HashMap::from([("TERM".into(), "xterm-256color".into()), ("COLORTERM".into(), "truecolor".into())]);
        let options = tty::Options {
            shell: Some(tty::Shell::new(config.shell.clone(), config.args.clone())),
            working_directory: config.cwd.clone(),
            drain_on_exit: true,
            env,
            ..Default::default()
        };
        let pty = tty::new(&options, size.window(), 0)?;
        let shared_size = Arc::new(Mutex::new(size));
        let listener = Listener { on_event: Arc::new(on_event), sender: Arc::new(OnceLock::new()), size: shared_size.clone() };
        let term = Arc::new(FairMutex::new(Term::new(Config {
            scrolling_history: config.scrollback,
            default_cursor_style: CursorStyle { shape: config.cursor_shape, blinking: false },
            ..Config::default()
        }, &size.term(), listener.clone())));
        let event_loop = EventLoop::new(term.clone(), listener.clone(), pty, true, false)?;
        let sender = event_loop.channel();
        let _ = listener.sender.set(sender.clone());
        event_loop.spawn();
        Ok(Self { term, sender, size: shared_size })
    }

    /// Send bytes to the shell, and scroll to the bottom so what is typed is visible.
    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        self.term.lock().scroll_display(Scroll::Bottom);
        let _ = self.sender.send(Msg::Input(bytes.into()));
    }

    /// Send a key; `false` if that key produces no terminal input.
    pub fn key(&self, key: &Key) -> bool {
        let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);
        match key_bytes(key, app_cursor) {
            Some(bytes) => {
                self.write(bytes);
                true
            }
            None => false,
        }
    }

    /// Paste text; wrapped in bracketed paste if the program requests it.
    pub fn paste(&self, text: &str) {
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        self.write(paste_bytes(text, bracketed));
    }

    pub fn resize(&self, size: Size) {
        let mut current = self.size.lock().unwrap();
        if *current == size || size.cols == 0 || size.rows == 0 {
            return;
        }
        *current = size;
        self.term.lock().resize(size.term());
        let _ = self.sender.send(Msg::Resize(size.window()));
    }

    /// Scroll history; positive = up (older lines).
    pub fn scroll(&self, lines: i32) {
        self.term.lock().scroll_display(Scroll::Delta(lines));
    }

    /// Start a selection at screen cell (`row`, `col`); `right` = in the right half of the cell.
    /// Start a selection from click number `clicks`: 1 = per character, 2 = word, 3+ = line (like VS Code).
    pub fn start_selection(&self, row: usize, col: usize, right: bool, clicks: usize) {
        let mut term = self.term.lock();
        let point = grid_point(&term, row, col);
        term.selection = Some(Selection::new(selection_kind(clicks), point, side(right)));
    }

    pub fn extend_selection(&self, row: usize, col: usize, right: bool) {
        let mut term = self.term.lock();
        let point = grid_point(&term, row, col);
        if let Some(selection) = &mut term.selection {
            selection.update(point, side(right));
        }
    }

    pub fn clear_selection(&self) {
        self.term.lock().selection = None;
    }

    /// Select the whole history and screen.
    pub fn select_all(&self) {
        let mut term = self.term.lock();
        let (top, bottom, last) = (term.topmost_line(), term.bottommost_line(), term.last_column());
        let mut selection = Selection::new(SelectionType::Lines, Point::new(top, Column(0)), Side::Left);
        selection.update(Point::new(bottom, last), Side::Right);
        term.selection = Some(selection);
    }

    /// Clear the scrollback (the visible screen is cleared by the shell itself, see the UI).
    pub fn clear_history(&self) {
        let mut term = self.term.lock();
        term.selection = None;
        term.grid_mut().clear_history();
    }

    /// Selected text (empty = none).
    pub fn selected_text(&self) -> Option<String> {
        self.term.lock().selection_to_string().filter(|s| !s.is_empty())
    }

    /// Copy of the currently visible screen.
    pub fn snapshot(&self) -> Screen {
        let term = self.term.lock();
        let content = term.renderable_content();
        let (cols, rows) = (term.columns(), term.screen_lines());
        let blank = Cell { c: ' ', fg: Color::Foreground, bg: Color::Background, ..Cell::default() };
        let mut lines = vec![vec![blank; cols]; rows];
        let offset = content.display_offset as i32;
        for indexed in content.display_iter {
            let row = indexed.point.line.0 + offset;
            let col = indexed.point.column.0;
            if row < 0 || row as usize >= rows || col >= cols {
                continue;
            }
            let cell = &indexed.cell;
            let flags = cell.flags;
            let mut fg = resolve(cell.fg, content.colors);
            let mut bg = resolve(cell.bg, content.colors);
            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            lines[row as usize][col] = Cell {
                c: if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::HIDDEN) { ' ' } else { cell.c },
                fg,
                bg,
                bold: flags.contains(Flags::BOLD),
                italic: flags.contains(Flags::ITALIC),
                dim: flags.contains(Flags::DIM),
                underline: flags.intersects(Flags::ALL_UNDERLINES),
                strike: flags.contains(Flags::STRIKEOUT),
                wide: flags.contains(Flags::WIDE_CHAR),
                selected: content.selection.is_some_and(|s| s.contains(indexed.point)),
            };
        }
        let cursor_row = content.cursor.point.line.0 + offset;
        let cursor = (content.cursor.shape != CursorShape::Hidden && (0..rows as i32).contains(&cursor_row)).then_some(Cursor {
            row: cursor_row as usize,
            col: content.cursor.point.column.0,
            beam: matches!(content.cursor.shape, CursorShape::Beam | CursorShape::Underline),
            underline: content.cursor.shape == CursorShape::Underline,
        });
        Screen {
            cols,
            rows,
            lines,
            cursor,
            scrolled: content.display_offset,
            history: term.grid().history_size(),
            alt_screen: content.mode.contains(TermMode::ALT_SCREEN),
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // The event loop's pty is closed when the loop stops; the process ends with it.
        let _ = self.sender.send(Msg::Shutdown);
    }
}

fn side(right: bool) -> Side {
    if right { Side::Right } else { Side::Left }
}

/// Screen cell (row from the top of the viewport) → grid point (history has negative numbers).
fn grid_point<T>(term: &Term<T>, row: usize, col: usize) -> Point {
    let offset = term.grid().display_offset() as i32;
    let col = col.min(term.columns().saturating_sub(1));
    Point::new(Line(row as i32 - offset), Column(col))
}

// ---------- screen ----------

/// Cell color before theme translation: default foreground/background, 16 ANSI colors (from the theme),
/// or an exact RGB.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Color {
    #[default]
    Foreground,
    Background,
    Ansi(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cell {
    pub c: char,
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub italic: bool,
    pub dim: bool,
    pub underline: bool,
    pub strike: bool,
    /// Wide character (CJK, emoji): the next cell is empty.
    pub wide: bool,
    pub selected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    /// Thin line (beam/underline) instead of a block.
    pub beam: bool,
    /// Line under the cell (not on the left).
    pub underline: bool,
}

pub struct Screen {
    pub cols: usize,
    pub rows: usize,
    pub lines: Vec<Vec<Cell>>,
    /// `None` if hidden or off screen (scrolling through history).
    pub cursor: Option<Cursor>,
    /// Number of history lines currently scrolled up (0 = bottom).
    pub scrolled: usize,
    /// Number of history lines stored.
    pub history: usize,
    /// A full-screen program (vim, less) is active: there is no history to scroll.
    pub alt_screen: bool,
}

impl Screen {
    /// Screen text: each line without trailing spaces, empty lines at the top and bottom dropped.
    pub fn text(&self) -> String {
        let lines: Vec<String> = self
            .lines
            .iter()
            .map(|line| {
                // The cell after a wide character is only filler.
                let chars = line.iter().enumerate().filter(|(i, _)| *i == 0 || !line[i - 1].wide).map(|(_, c)| c.c);
                chars.collect::<String>().trim_end().to_string()
            })
            .collect();
        lines.join("\n").trim_matches('\n').to_string()
    }
}

fn resolve(color: AnsiColor, overrides: &Colors) -> Color {
    let rgb = |c: alacritty_terminal::vte::ansi::Rgb| Color::Rgb(c.r, c.g, c.b);
    match color {
        AnsiColor::Spec(c) => rgb(c),
        AnsiColor::Indexed(i) => match overrides[i as usize] {
            Some(c) => rgb(c),
            None if i < 16 => Color::Ansi(i),
            None => xterm_256(i),
        },
        AnsiColor::Named(name) => match (overrides[name], name) {
            (Some(c), _) => rgb(c),
            (_, NamedColor::Background) => Color::Background,
            (_, NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground | NamedColor::Cursor) => {
                Color::Foreground
            }
            (_, n) if (n as usize) < 16 => Color::Ansi(n as u8),
            // Dim*: base colors 0..7.
            (_, n) => Color::Ansi((n as usize - NamedColor::DimBlack as usize) as u8 % 8),
        },
    }
}

/// xterm 256 palette: 6×6×6 cube (16..=231) then 24 gray levels.
fn xterm_256(i: u8) -> Color {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match i {
        16..=231 => {
            let n = i - 16;
            Color::Rgb(LEVELS[(n / 36) as usize], LEVELS[(n / 6 % 6) as usize], LEVELS[(n % 6) as usize])
        }
        _ => {
            let v = 8 + 10 * i.saturating_sub(232);
            Color::Rgb(v, v, v)
        }
    }
}

// ---------- input ----------

/// One key from the UI. `key` uses GPUI key names (`enter`, `up`, `f5`, `a`, ...);
/// `text` is the character that key produces (already accounting for Shift/AltGr).
#[derive(Clone, Copy, Debug, Default)]
pub struct Key<'a> {
    pub key: &'a str,
    pub text: Option<&'a str>,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

/// Bytes sent to the pty for `key` (xterm escape sequence). `app_cursor`: "application
/// cursor keys" mode requested by the program (arrows become `ESC O A`).
pub fn key_bytes(key: &Key, app_cursor: bool) -> Option<Vec<u8>> {
    // xterm modifier parameter: 1 + shift + 2·alt + 4·ctrl.
    let m = 1 + key.shift as u8 + 2 * key.alt as u8 + 4 * key.ctrl as u8;
    let csi = |end: char| -> Vec<u8> {
        match (m, app_cursor) {
            (1, true) => format!("\x1bO{end}"),
            (1, false) => format!("\x1b[{end}"),
            _ => format!("\x1b[1;{m}{end}"),
        }
        .into_bytes()
    };
    let tilde = |n: u8| -> Vec<u8> {
        match m {
            1 => format!("\x1b[{n}~"),
            _ => format!("\x1b[{n};{m}~"),
        }
        .into_bytes()
    };
    let bytes = match key.key {
        "enter" => b"\r".to_vec(),
        "tab" if key.shift => b"\x1b[Z".to_vec(),
        "tab" => b"\t".to_vec(),
        "escape" => b"\x1b".to_vec(),
        "backspace" if key.ctrl => b"\x08".to_vec(),
        "backspace" if key.alt => b"\x1b\x7f".to_vec(),
        "backspace" => b"\x7f".to_vec(),
        "up" => csi('A'),
        "down" => csi('B'),
        "right" => csi('C'),
        "left" => csi('D'),
        "home" => csi('H'),
        "end" => csi('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" => csi('P'),
        "f2" => csi('Q'),
        "f3" => csi('R'),
        "f4" => csi('S'),
        f if f.len() > 1 && f.starts_with('f') => {
            let n: u8 = f[1..].parse().ok()?;
            tilde(*[15, 17, 18, 19, 20, 21, 23, 24].get(n.checked_sub(5)? as usize)?)
        }
        "space" if key.ctrl => vec![0],
        k if key.ctrl && !key.alt => {
            // Ctrl+letter → 0x01..0x1a, plus Ctrl+[ \ ] ^ _.
            let c = k.chars().next().filter(|_| k.chars().count() == 1)?.to_ascii_lowercase();
            match c {
                'a'..='z' => vec![c as u8 - b'a' + 1],
                '[' => vec![0x1b],
                '\\' => vec![0x1c],
                ']' => vec![0x1d],
                '6' | '^' => vec![0x1e],
                '-' | '_' => vec![0x1f],
                _ => return None,
            }
        }
        _ => {
            let text = key.text.or((key.key == "space").then_some(" "))?;
            let mut out = if key.alt && !key.ctrl { vec![0x1b] } else { Vec::new() };
            out.extend_from_slice(text.as_bytes());
            out
        }
    };
    Some(bytes)
}

/// Pasted text: newlines become `\r` (Enter), escapes removed so it can't break out of
/// bracketed paste.
fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let body = text.replace("\r\n", "\r").replace('\n', "\r");
    match bracketed {
        true => format!("\x1b[200~{}\x1b[201~", body.replace('\x1b', "")).into_bytes(),
        false => body.into_bytes(),
    }
}

fn selection_kind(clicks: usize) -> SelectionType {
    match clicks {
        0 | 1 => SelectionType::Simple,
        2 => SelectionType::Semantic,
        _ => SelectionType::Lines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_click_selects_word_triple_selects_line() {
        assert_eq!(selection_kind(1), SelectionType::Simple);
        assert_eq!(selection_kind(2), SelectionType::Semantic);
        assert_eq!(selection_kind(3), SelectionType::Lines);
    }

    fn bytes(key: &str, mods: &str, app_cursor: bool) -> Option<Vec<u8>> {
        let text = (key.chars().count() == 1).then_some(key);
        let k = Key { key, text, ctrl: mods.contains('c'), alt: mods.contains('a'), shift: mods.contains('s') };
        key_bytes(&k, app_cursor)
    }

    #[test]
    fn keys_map_to_xterm_sequences() {
        assert_eq!(bytes("enter", "", false).unwrap(), b"\r");
        assert_eq!(bytes("up", "", false).unwrap(), b"\x1b[A");
        assert_eq!(bytes("up", "", true).unwrap(), b"\x1bOA", "application cursor");
        assert_eq!(bytes("right", "c", true).unwrap(), b"\x1b[1;5C", "modifier beats application mode");
        assert_eq!(bytes("delete", "s", false).unwrap(), b"\x1b[3;2~");
        assert_eq!(bytes("f5", "", false).unwrap(), b"\x1b[15~");
        assert_eq!(bytes("f12", "", false).unwrap(), b"\x1b[24~");
        assert_eq!(bytes("f13", "", false), None);
        assert_eq!(bytes("c", "c", false).unwrap(), [3], "Ctrl+C");
        assert_eq!(bytes("[", "c", false).unwrap(), [0x1b]);
        assert_eq!(bytes("x", "a", false).unwrap(), b"\x1bx", "Alt = ESC prefix");
        assert_eq!(bytes("tab", "s", false).unwrap(), b"\x1b[Z");
        assert_eq!(bytes("é", "", false).unwrap(), "é".as_bytes());
        assert_eq!(bytes("shift", "s", false), None, "modifier key only");
    }

    #[test]
    fn paste_converts_newlines_and_brackets() {
        assert_eq!(paste_bytes("a\r\nb\n", false), b"a\rb\r");
        assert_eq!(paste_bytes("x\x1b[201~y", true), b"\x1b[200~x[201~y\x1b[201~");
    }

    #[test]
    fn colors_resolve_to_theme_slots_or_rgb() {
        let none = Colors::default();
        assert_eq!(resolve(AnsiColor::Named(NamedColor::Red), &none), Color::Ansi(1));
        assert_eq!(resolve(AnsiColor::Named(NamedColor::DimBlue), &none), Color::Ansi(4));
        assert_eq!(resolve(AnsiColor::Named(NamedColor::Background), &none), Color::Background);
        assert_eq!(resolve(AnsiColor::Indexed(9), &none), Color::Ansi(9));
        assert_eq!(resolve(AnsiColor::Indexed(196), &none), Color::Rgb(255, 0, 0));
        assert_eq!(resolve(AnsiColor::Indexed(232), &none), Color::Rgb(8, 8, 8));
    }

    #[test]
    fn screen_text_trims_blank_cells_and_lines() {
        let row = |t: &str| t.chars().map(|c| Cell { c, ..Cell::default() }).collect::<Vec<_>>();
        let mut wide = row("漢 x ");
        wide[0].wide = true;
        let screen = Screen { cols: 5, rows: 4, lines: vec![row("     "), row("$ ls "), wide, row("     ")], cursor: None, scrolled: 0, history: 0, alt_screen: false };
        assert_eq!(screen.text(), "$ ls\n漢x");
    }

    #[test]
    fn default_uses_platform_shell() {
        assert_eq!(TerminalConfig::default().shell, platform::default_shell());
    }

    /// A real shell in a pty: the `echo` command appears on screen.
    #[test]
    fn runs_shell_in_pty() {
        let (tx, rx) = std::sync::mpsc::channel();
        let size = Size { cols: 80, rows: 10, cell_width: 8, cell_height: 16 };
        let t = Terminal::spawn(&TerminalConfig::default(), size, move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        t.write(b"echo hello-pty\r".as_slice());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let text = loop {
            let _ = rx.recv_timeout(std::time::Duration::from_millis(200));
            let screen = t.snapshot();
            let text: String = screen.lines.iter().map(|l| l.iter().map(|c| c.c).collect::<String>() + "\n").collect();
            // The typed command + its output = two occurrences.
            if text.matches("hello-pty").count() >= 2 || std::time::Instant::now() > deadline {
                break text;
            }
        };
        assert!(text.matches("hello-pty").count() >= 2, "screen:\n{text}");
        t.resize(Size { cols: 40, ..size });
        assert_eq!(t.snapshot().cols, 40);
        // `exit` ends the shell and is reported as `Event::Exited`.
        t.write(b"exit\r".as_slice());
        let exited = std::iter::from_fn(|| rx.recv_timeout(std::time::Duration::from_secs(20)).ok()).any(|e| matches!(e, Event::Exited));
        assert!(exited, "shell exited but Exited was not sent");
    }
}
