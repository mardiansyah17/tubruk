//! Column (box) selection: Shift+Alt+drag and Ctrl+Shift+Alt+arrow. One selection per line
//! from display column `from` to `to` (tabs count up to the next multiple of `tab`), same rules
//! as VS Code's `columnSelect`: lines that are too short are skipped, unless all lines are
//! too short (cursor at the end of each line).

// ponytail: computed per document line, not per display row; folded or wrapped lines
// count as one whole line. Every character is treated as one column wide (CJK and
// wide emoji not yet).

use crate::{Buffer, Editor, Selection, normalize};

/// Column selection point: line and display column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColumnPoint {
    pub line: usize,
    pub visible: usize,
}

/// Display column after the first `col` chars of line `line`.
fn visible_of(buf: &Buffer, line: usize, col: usize, tab: usize) -> usize {
    buf.rope().line(line).chars().take(col).fold(0, |v, c| if c == '\t' { v + tab - v % tab } else { v + 1 })
}

/// Char column on line `line` closest to display column `visible` (clamped to the end of the line).
fn col_of(buf: &Buffer, line: usize, visible: usize, tab: usize) -> usize {
    let mut v = 0;
    for (col, c) in buf.rope().line(line).chars().enumerate() {
        if c == '\n' || c == '\r' {
            return col;
        }
        let next = if c == '\t' { v + tab - v % tab } else { v + 1 };
        // Inside a tab: go to the nearer side.
        if next > visible {
            return if visible - v <= next - visible { col } else { col + 1 };
        }
        v = next;
    }
    buf.line_len(line)
}

/// Column selection from `from` to `to`, ordered starting from line `from`.
pub(crate) fn column_selections(buf: &Buffer, from: ColumnPoint, to: ColumnPoint, tab: usize) -> Vec<Selection> {
    let tab = tab.max(1);
    let lines: Vec<usize> = match from.line <= to.line {
        true => (from.line..=to.line).collect(),
        false => (to.line..=from.line).rev().collect(),
    };
    let (ltr, rtl) = (from.visible < to.visible, from.visible > to.visible);
    let mut out = Vec::new();
    for &line in &lines {
        let start = col_of(buf, line, from.visible, tab);
        let end = col_of(buf, line, to.visible, tab);
        let (vs, ve) = (visible_of(buf, line, start, tab), visible_of(buf, line, end, tab));
        if (ltr && (vs > to.visible || ve < from.visible)) || (rtl && (ve > from.visible || vs < to.visible)) {
            continue;
        }
        let at = buf.line_start(line);
        out.push(Selection { anchor: at + start, head: at + end, goal: None, upstream: false });
    }
    if out.is_empty() {
        out = lines.iter().map(|&l| Selection::cursor(buf.line_start(l) + buf.line_len(l))).collect();
    }
    out
}

impl Editor {
    /// Replace the selections with a column selection from `from` to `to`.
    pub fn column_select(&mut self, from: ColumnPoint, to: ColumnPoint, tab: usize) {
        let last = self.buffer().len_lines() - 1;
        let (from, to) = (ColumnPoint { line: from.line.min(last), ..from }, ColumnPoint { line: to.line.min(last), ..to });
        let selections = column_selections(&self.buffer(), from, to, tab);
        self.with(|_, current| {
            *current = selections;
            normalize(current);
        });
        let produced = self.selections();
        self.column = Some((from, to, produced));
    }

    /// Ctrl+Shift+Alt+arrow/PageUp/PageDown: move the end of the column selection by `lines` lines and
    /// `cols` columns. Starts from the primary cursor if the current selection is not a column selection.
    pub fn column_select_move(&mut self, lines: isize, cols: isize, tab: usize) {
        let (from, to) = match &self.column {
            Some((from, to, produced)) if *produced == self.selections() => (*from, *to),
            _ => {
                let buf = self.buffer();
                let head = self.primary().head;
                let (line, col) = buf.offset_to_point(head);
                let p = ColumnPoint { line, visible: visible_of(&buf, line, col, tab.max(1)) };
                (p, p)
            }
        };
        let last = self.buffer().len_lines() as isize - 1;
        let to = ColumnPoint {
            line: (to.line as isize + lines).clamp(0, last) as usize,
            visible: (to.visible as isize + cols).max(0) as usize,
        };
        self.column_select(from, to, tab);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(e: &Editor) -> Vec<String> {
        let buf = e.buffer();
        e.selections().iter().map(|s| buf.slice(s.range().start, s.range().end)).collect()
    }

    #[test]
    fn box_selection_skips_short_lines() {
        let mut e = Editor::from_text("abcdef\nab\n\nabcdef\n\tx");
        e.column_select(ColumnPoint { line: 0, visible: 1 }, ColumnPoint { line: 4, visible: 4 }, 4);
        // `ab` cut off, empty line skipped; the tab on the last line widens up to column 4.
        assert_eq!(texts(&e), vec!["bcd", "b", "bcd", "\t"]);
        e.column_select(ColumnPoint { line: 2, visible: 5 }, ColumnPoint { line: 1, visible: 9 }, 4);
        assert_eq!(e.selections().iter().map(|s| s.head).collect::<Vec<_>>(), vec![9, 10], "all too short: end of line");
    }

    #[test]
    fn keyboard_column_select_extends() {
        let mut e = Editor::from_text("abc\nabc\nabc");
        e.set_cursor(1);
        e.column_select_move(1, 0, 4);
        e.column_select_move(1, 0, 4);
        e.column_select_move(0, 1, 4);
        assert_eq!(texts(&e), vec!["b", "b", "b"]);
        e.set_cursor(0);
        e.column_select_move(0, 1, 4);
        assert_eq!(texts(&e), vec!["a"], "other selection: restart from the cursor");
    }
}
