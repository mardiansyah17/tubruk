//! Word wrap: document lines split into several display rows. The break points are measured by the UI
//! (font glyph widths); here there's only the line ↔ row mapping, combined with folds
//! (`DisplayMap`), for cursor movement per display row.

use std::ops::Range;
use std::rc::Rc;

use crate::FoldMap;

/// Start of a continuation row: char column in its line and that row's indentation (display column,
/// `editor.wrappingIndent`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Break {
    pub col: usize,
    pub indent: usize,
}

/// Break points of all wrapped lines. The k-th row of a line is called segment k.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WrapMap {
    /// Wrapped lines (at least one break point), in line order.
    lines: Vec<(usize, Vec<Break>)>,
    /// `before[i]`: number of continuation rows of `lines[..i]`; its length is `lines.len() + 1`.
    before: Vec<usize>,
}

impl WrapMap {
    /// `lines`: (line, break points sorted by column) in line order; lines without break points
    /// are dropped.
    pub fn new(lines: impl IntoIterator<Item = (usize, Vec<Break>)>) -> Self {
        let lines: Vec<_> = lines.into_iter().filter(|(_, b)| !b.is_empty()).collect();
        let mut before = Vec::with_capacity(lines.len() + 1);
        let mut n = 0;
        before.push(0);
        for (_, b) in &lines {
            n += b.len();
            before.push(n);
        }
        Self { lines, before }
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Break points of line `line` (empty = one row).
    pub fn breaks(&self, line: usize) -> &[Break] {
        match self.lines.binary_search_by_key(&line, |(l, _)| *l) {
            Ok(i) => &self.lines[i].1,
            Err(_) => &[],
        }
    }

    /// Number of rows of line `line`.
    pub fn rows(&self, line: usize) -> usize {
        self.breaks(line).len() + 1
    }

    /// Number of continuation rows of all lines in `lines`.
    pub fn extra_in(&self, lines: Range<usize>) -> usize {
        if self.lines.is_empty() {
            return 0;
        }
        let at = |line: usize| self.before[self.lines.partition_point(|(l, _)| *l < line)];
        at(lines.end).saturating_sub(at(lines.start))
    }

    /// Segment containing column `col` of line `line`. A cursor exactly at a break point is at the start of the next
    /// row, unless `upstream` (drawn at the end of the previous row, like after End).
    pub fn segment(&self, line: usize, col: usize, upstream: bool) -> usize {
        let breaks = self.breaks(line);
        let k = breaks.partition_point(|b| b.col <= col);
        if upstream && k > 0 && breaks[k - 1].col == col { k - 1 } else { k }
    }

    /// (start column, end column, indentation) of segment `k` of line `line` that is `len` chars long; end
    /// = start of the next segment, or `len` for the last segment.
    pub fn bounds(&self, line: usize, k: usize, len: usize) -> (usize, usize, usize) {
        let breaks = self.breaks(line);
        let (start, indent) = match k.checked_sub(1).and_then(|i| breaks.get(i)) {
            Some(b) => (b.col, b.indent),
            None => (0, 0),
        };
        (start.min(len), breaks.get(k).map_or(len, |b| b.col.min(len)), indent)
    }
}

/// An editor's display rows: lines not hidden by folds, each one row
/// or more if wrapped.
#[derive(Clone, Debug, Default)]
pub struct DisplayMap {
    pub folds: FoldMap,
    pub wraps: Rc<WrapMap>,
}

impl DisplayMap {
    /// Continuation rows belonging to hidden lines before `line`.
    // ponytail: linear in the number of folds before `line` (only with word wrap); store
    // cumulative counts per fold if Fold All + word wrap on huge files feels slow.
    fn hidden_extra(&self, line: usize) -> usize {
        if self.wraps.is_empty() {
            return 0;
        }
        self.folds.spans().iter().take_while(|&&(h, _)| h < line).map(|&(h, last)| self.wraps.extra_in(h + 1..(last + 1).min(line))).sum()
    }

    /// First row of line `line`; hidden lines use their header's first row.
    pub fn line_to_row(&self, line: usize) -> usize {
        let line = self.folds.header_of(line);
        self.folds.line_to_row(line) + self.wraps.extra_in(0..line) - self.hidden_extra(line)
    }

    /// Number of rows for a document with `lines` lines.
    pub fn row_count(&self, lines: usize) -> usize {
        self.folds.row_count(lines) + self.wraps.extra_in(0..lines) - self.hidden_extra(lines)
    }

    /// (line, segment) at `row`, clamped to the last row of a `lines`-line document.
    pub fn row_to_line(&self, row: usize, lines: usize) -> (usize, usize) {
        if self.wraps.is_empty() {
            let line = self.folds.row_to_line(row).min(lines.saturating_sub(1));
            return (line, row.saturating_sub(self.folds.line_to_row(line)));
        }
        // Last line whose first row <= `row` (hidden lines share the header row).
        let (mut lo, mut hi) = (0, lines);
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.line_to_row(mid) <= row {
                true => lo = mid + 1,
                false => hi = mid,
            }
        }
        let line = self.folds.header_of(lo.saturating_sub(1));
        let seg = (row - self.line_to_row(line).min(row)).min(self.wraps.rows(line) - 1);
        (line, seg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(folds: Vec<(usize, usize)>, wraps: Vec<(usize, Vec<usize>)>) -> DisplayMap {
        let wraps = wraps.into_iter().map(|(l, cols)| (l, cols.into_iter().map(|col| Break { col, indent: 2 }).collect()));
        DisplayMap { folds: FoldMap::new(folds), wraps: Rc::new(WrapMap::new(wraps)) }
    }

    #[test]
    fn segments_and_bounds() {
        let w = WrapMap::new([(3, vec![Break { col: 10, indent: 0 }, Break { col: 20, indent: 4 }]), (5, Vec::new())]);
        assert_eq!(w.rows(3), 3);
        assert_eq!(w.rows(5), 1, "no break points = not wrapped");
        assert_eq!(w.segment(3, 9, false), 0);
        assert_eq!(w.segment(3, 10, false), 1, "break point = start of the next row");
        assert_eq!(w.segment(3, 10, true), 0, "upstream = end of the previous row");
        assert_eq!(w.segment(3, 25, true), 2);
        assert_eq!(w.bounds(3, 0, 30), (0, 10, 0));
        assert_eq!(w.bounds(3, 2, 30), (20, 30, 4));
        assert_eq!(w.extra_in(0..3), 0);
        assert_eq!(w.extra_in(0..4), 2);
    }

    #[test]
    fn rows_combine_folds_and_wraps() {
        // Line 1 has three rows, line 3 (hidden in fold 2..=4) two rows, line 6 two rows.
        let m = map(vec![(2, 4)], vec![(1, vec![5, 10]), (3, vec![5]), (6, vec![4])]);
        assert_eq!(m.row_count(8), 8 - 2 + 2 + 1);
        let rows: Vec<(usize, usize)> = (0..m.row_count(8)).map(|r| m.row_to_line(r, 8)).collect();
        assert_eq!(rows, [(0, 0), (1, 0), (1, 1), (1, 2), (2, 0), (5, 0), (6, 0), (6, 1), (7, 0)]);
        for (row, &(line, seg)) in rows.iter().enumerate() {
            assert_eq!(m.line_to_row(line) + seg, row);
        }
        assert_eq!(m.line_to_row(3), 4, "hidden line → header row");
        assert_eq!(m.row_to_line(99, 8), (7, 0), "past the end is clamped");
    }

    #[test]
    fn rows_without_wraps_match_folds() {
        let m = map(vec![(2, 5)], vec![]);
        for row in 0..m.row_count(10) {
            let (line, seg) = m.row_to_line(row, 10);
            assert_eq!((line, seg), (m.folds.row_to_line(row), 0));
        }
    }
}
