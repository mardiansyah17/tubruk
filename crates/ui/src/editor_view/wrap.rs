//! Word wrap for `EditorView` (`editor.wordWrap`, Alt+Z): each line's break points are measured with
//! GPUI's `LineWrapper` (glyph widths of the editor font, inlay hints included), stored per line, and only
//! remeasured for lines that changed. The result is the `editor` crate's `WrapMap`, used by
//! layout and cursor movement per display row.

use std::rc::Rc;

use editor::{Break, Buffer, WrapMap};
use gpui::{App, Font, IndentAdjustment, LineFragment, LineWrapper, Pixels, px};

use super::{DisplayLine, Inlay};

/// `editor.wrappingIndent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WrapIndent {
    None,
    Same,
    Indent,
    DeepIndent,
}

impl WrapIndent {
    pub(super) fn parse(value: &str) -> Self {
        match value {
            "none" => Self::None,
            "indent" => Self::Indent,
            "deepIndent" => Self::DeepIndent,
            _ => Self::Same,
        }
    }

    /// Indentation of continuation rows for `LineWrapper`, in space columns. `ExtraColumns` (not
    /// `SameIndent`) so indentation too wide for the wrap width is dropped, like
    /// VS Code.
    fn adjustment(self, tab_size: usize) -> IndentAdjustment {
        match self {
            Self::None => IndentAdjustment::NoIndent,
            Self::Same => IndentAdjustment::ExtraColumns(0),
            Self::Indent => IndentAdjustment::ExtraColumns(tab_size as u32),
            Self::DeepIndent => IndentAdjustment::ExtraColumns(2 * tab_size as u32),
        }
    }
}

/// Wrap width (px) for `editor.wordWrap` = `mode` in a text area `viewport` wide with
/// `char_width` per column; `None` = not wrapped. Like VS Code, 2 px at the right edge of the
/// viewport are left free.
pub(super) fn wrap_width(mode: &str, column: usize, viewport: Pixels, char_width: Pixels) -> Option<Pixels> {
    let column = char_width * column.max(1) as f32;
    let viewport = (viewport - px(2.)).max(char_width);
    match mode {
        "on" => Some(viewport),
        "wordWrapColumn" => Some(column),
        "bounded" => Some(viewport.min(column)),
        _ => None,
    }
}

/// Everything besides text and inlay hints that determines break points; changes = everything remeasured.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct WrapKey {
    pub(super) width: Pixels,
    pub(super) font: Font,
    pub(super) font_size: Pixels,
    pub(super) tab_size: usize,
    pub(super) indent: WrapIndent,
    pub(super) inlay_font: Font,
    pub(super) inlay_size: Pixels,
}

/// Break points per line for one `WrapKey`, aligned with the text of version `base`.
#[derive(Default)]
pub(super) struct WrapCache {
    key: Option<WrapKey>,
    base: Option<(Buffer, u64)>,
    /// Per document line; `None` = not measured yet.
    lines: Vec<Option<Vec<Break>>>,
    /// Map built from a complete `lines`; dropped whenever a line is remeasured.
    map: Option<Rc<WrapMap>>,
}

impl WrapCache {
    /// Break points of text `buffer` (version `version`) with inlay hints `inlays` (sorted by offset, in
    /// the same text). `key` = `None`: wrap off, cache cleared.
    pub(super) fn map(&mut self, key: Option<&WrapKey>, buffer: &Buffer, version: u64, inlays: &[Inlay], cx: &App) -> Rc<WrapMap> {
        let Some(key) = key else {
            if self.key.is_some() {
                *self = Self::default();
            }
            return Rc::default();
        };
        if self.key.as_ref() != Some(key) {
            *self = Self { key: Some(key.clone()), ..Self::default() };
        }
        self.sync(buffer, version);
        if let Some(map) = &self.map {
            return map.clone();
        }
        let text_system = cx.text_system();
        let mut wrapper = text_system.line_wrapper(key.font.clone(), key.font_size);
        let font = text_system.resolve_font(&key.font);
        // Upper bound of ASCII character width: ASCII lines that surely fit don't need measuring.
        let max_ascii = (' '..='~').filter_map(|c| text_system.advance(font, key.font_size, c).ok()).map(|s| s.width).fold(px(0.), Pixels::max);
        let inlay_font = text_system.resolve_font(&key.inlay_font);
        let hint_width = |text: &str| text.chars().filter_map(|c| text_system.advance(inlay_font, key.inlay_size, c).ok()).map(|s| s.width).sum::<Pixels>();
        for (line, entry) in self.lines.iter_mut().enumerate().filter(|(_, e)| e.is_none()) {
            let (start, end) = (buffer.line_start(line), buffer.line_start(line) + buffer.line_len(line));
            let first = inlays.partition_point(|i| i.offset < start);
            let hints: Vec<(usize, &str, bool)> =
                inlays[first..].iter().take_while(|i| i.offset <= end).map(|i| (i.offset - start, i.text.as_str(), i.attach_left)).collect();
            *entry = Some(measure(buffer, line, key, &hints, &mut wrapper, max_ascii, &hint_width));
        }
        let lines = self.lines.iter().enumerate().filter_map(|(line, b)| b.as_ref().filter(|b| !b.is_empty()).map(|b| (line, b.clone())));
        let map = Rc::new(WrapMap::new(lines));
        self.map = Some(map.clone());
        map
    }

    /// Remeasure lines `lines` (in text `buffer`) on next use: their inlay hints or
    /// color boxes changed.
    pub(super) fn invalidate(&mut self, buffer: &Buffer, version: u64, lines: impl IntoIterator<Item = usize>) {
        if self.key.is_none() {
            return;
        }
        self.sync(buffer, version);
        for line in lines {
            if let Some(entry) = self.lines.get_mut(line) {
                *entry = None;
                self.map = None;
            }
        }
    }

    /// Align `lines` with text `buffer`: lines changed since `base` are remeasured,
    /// other lines shift along.
    fn sync(&mut self, buffer: &Buffer, version: u64) {
        match &self.base {
            Some((_, v)) if *v == version => return,
            Some((base, _)) if self.lines.len() == base.len_lines() => {
                if let Some((old, new)) = buffer.changed_range(base) {
                    let (a, b) = (base.char_to_line(old.start), base.char_to_line(old.end));
                    let d = buffer.char_to_line(new.end);
                    self.lines.splice(a..=b, std::iter::repeat_n(None, d + 1 - a));
                    self.map = None;
                }
            }
            _ => {}
        }
        if self.lines.len() != buffer.len_lines() {
            self.lines = vec![None; buffer.len_lines()];
            self.map = None;
        }
        self.base = Some((buffer.clone(), version));
    }
}

/// Break points of line `line`; `hints` = that line's inlay hints (column, text, attach_left).
fn measure(
    buffer: &Buffer,
    line: usize,
    key: &WrapKey,
    hints: &[(usize, &str, bool)],
    wrapper: &mut LineWrapper,
    max_ascii: Pixels,
    hint_width: &dyn Fn(&str) -> Pixels,
) -> Vec<Break> {
    let tab = key.tab_size.max(1);
    if hints.is_empty() {
        let mut cols = 0;
        let fits = buffer.rope().line(line).chars().take_while(|c| *c != '\n').all(|c| {
            cols += if c == '\t' { tab - cols % tab } else { 1 };
            c.is_ascii()
        });
        if fits && max_ascii * cols as f32 <= key.width {
            return Vec::new();
        }
    }
    let (display, hint_ranges) = DisplayLine::with_inlays(&buffer.line(line), tab, hints);
    let mut fragments = Vec::with_capacity(hint_ranges.len() * 2 + 1);
    let mut pos = 0;
    for h in &hint_ranges {
        if h.start > pos {
            fragments.push(LineFragment::text(&display.text[pos..h.start]));
        }
        fragments.push(LineFragment::element(hint_width(&display.text[h.clone()]), h.len()));
        pos = h.end;
    }
    if pos < display.text.len() {
        fragments.push(LineFragment::text(&display.text[pos..]));
    }
    let boundaries = wrapper.wrap_line(&fragments, key.width, key.indent.adjustment(tab)).map(|b| (b.ix, b.next_indent as usize));
    breaks_from(&display, boundaries, buffer.line_len(line))
}

/// Break points (byte in display text, indentation of the next row) → char columns of a line of length
/// `len`. Breaks in the middle of a tab or inlay hint move to the column after it; breaks at the start
/// or end of the line are dropped.
fn breaks_from(display: &DisplayLine, boundaries: impl Iterator<Item = (usize, usize)>, len: usize) -> Vec<Break> {
    let mut out: Vec<Break> = Vec::new();
    for (byte, indent) in boundaries {
        let col = display.col_at_or_after(byte);
        if col == 0 || col >= len || out.last().is_some_and(|b| b.col >= col) {
            continue;
        }
        out.push(Break { col, indent });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_width_per_mode() {
        let (viewport, ch) = (px(502.), px(10.));
        assert_eq!(wrap_width("off", 80, viewport, ch), None);
        assert_eq!(wrap_width("on", 80, viewport, ch), Some(px(500.)));
        assert_eq!(wrap_width("wordWrapColumn", 80, viewport, ch), Some(px(800.)));
        assert_eq!(wrap_width("bounded", 80, viewport, ch), Some(px(500.)));
        assert_eq!(wrap_width("bounded", 20, viewport, ch), Some(px(200.)));
        assert_eq!(wrap_width("on", 80, px(1.), ch), Some(ch), "narrow viewport: at least one column");
    }

    #[test]
    fn breaks_snap_to_columns() {
        // Tab (width 4) becomes bytes 2..6 in the display text, hint `: i32` after column 3.
        let (display, _) = DisplayLine::with_inlays("ab\tcd ef", 4, &[(3, ": i32", true)]);
        assert_eq!(display.text(), "ab  : i32cd ef");
        let breaks = breaks_from(&display, [(0, 0), (3, 2), (6, 2), (7, 2), (11, 0), (14, 0)].into_iter(), 8);
        assert_eq!(
            breaks,
            [Break { col: 3, indent: 2 }, Break { col: 4, indent: 2 }, Break { col: 5, indent: 0 }],
            "line start dropped, middle of tab → column after it, double breaks merged, line end dropped"
        );
    }

    #[test]
    fn indent_modes() {
        assert_eq!(WrapIndent::parse("deepIndent").adjustment(4), IndentAdjustment::ExtraColumns(8));
        assert_eq!(WrapIndent::parse("none").adjustment(4), IndentAdjustment::NoIndent);
        assert_eq!(WrapIndent::parse("???"), WrapIndent::Same);
    }
}
