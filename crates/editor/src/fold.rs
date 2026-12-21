//! Code folding. Foldable ranges (`FoldRegion`) come from the language server
//! (`textDocument/foldingRange`, set by the UI via `Editor::set_fold_regions`) or, if none exist
//! yet for this text version, from indentation plus `#region` markers, like VS Code's `auto` strategy.
//! Indentation strategy: a line is foldable if the next non-empty line is indented
//! deeper, and the fold ends at the last non-empty line that is still deeper.
//!
//! Active folds are stored per editor as char ranges from the end of the header line to the
//! end of the last hidden line, so they shift via `map_offset` when the text is edited.

// ponytail: active folds don't nest (inner folds aren't remembered when the outer one is folded), so
// Fold Recursively = Fold and Unfold Recursively opens all folds within the region. Store
// nested folds + per-region state if exact VS Code behavior is needed.

use std::ops::Range;
use std::sync::LazyLock;

use crate::{Buffer, Selection};

/// Folding range kind (LSP `FoldingRangeKind`), for Fold All Block Comments / Regions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FoldKind {
    #[default]
    Other,
    Comment,
    Imports,
    Region,
}

/// Foldable range: header line (stays visible) through the last hidden line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FoldRegion {
    pub start: usize,
    pub end: usize,
    pub kind: FoldKind,
}

/// Indentation width (number of spaces/tabs in front) and the first character after it; `None` for
/// empty lines.
fn indent(line: ropey::RopeSlice) -> Option<(usize, char)> {
    let mut n = 0;
    for c in line.chars() {
        match c {
            ' ' | '\t' => n += 1,
            '\n' | '\r' => return None,
            c => return Some((n, c)),
        }
    }
    None
}

/// `#region`/`#endregion` markers in comments of any language (`// #region`, `# region`,
/// `<!-- #region -->`, `/* #region */`, C# `#region`), like VS Code's `folding.markers`.
// ponytail: one pattern for all languages; VS Code has per-language patterns. Split them if something
// gets matched wrongly (e.g. `#region` inside a string).
static REGION_START: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^\s*(?:(?://|#|/\*|<!--|--|;|')\s*#?|#)region\b").unwrap());
static REGION_END: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^\s*(?:(?://|#|/\*|<!--|--|;|')\s*#?|#)endregion\b").unwrap());

/// Folding ranges from indentation plus region markers, sorted by header (outer first).
pub(crate) fn indent_regions(buf: &Buffer) -> Vec<FoldRegion> {
    let mut out = Vec::new();
    // (indentation, header) of blocks still open, and the open region markers.
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut markers: Vec<usize> = Vec::new();
    let mut prev = None;
    let lines = buf.len_lines();
    // One line iterator, not `rope.line(n)` per line; a String is only built for lines that
    // could be region markers (starting with a comment character): ±5x faster on large files,
    // and this is recomputed on every text change (sticky scroll, fold gutter).
    let mut iter = buf.rope().lines();
    for line in 0..=lines {
        let slice = iter.next();
        let current = match slice {
            Some(slice) if line < lines => indent(slice),
            _ => Some((0, ' ')),
        };
        let Some((i, first)) = current else { continue };
        let last_line = line == lines;
        while let Some(&(top, header)) = stack.last() {
            if !last_line && top < i {
                break;
            }
            stack.pop();
            if let Some(last) = prev.filter(|&p| p > header) {
                out.push(FoldRegion { start: header, end: last, kind: FoldKind::Other });
            }
        }
        if last_line {
            break;
        }
        if matches!(first, '/' | '#' | '<' | '-' | ';' | '\'')
            && let Some(slice) = slice
        {
            let text = slice.to_string();
            if REGION_END.is_match(&text) {
                if let Some(start) = markers.pop() {
                    out.push(FoldRegion { start, end: line, kind: FoldKind::Region });
                }
            } else if REGION_START.is_match(&text) {
                markers.push(line);
            }
        }
        stack.push((i, line));
        prev = Some(line);
    }
    sort_regions(&mut out);
    out
}

/// Sort by header, larger first; drop duplicate headers (VS Code uses the
/// first) and empty ranges.
pub(crate) fn sort_regions(regions: &mut Vec<FoldRegion>) {
    regions.retain(|r| r.end > r.start);
    regions.sort_by_key(|r| (r.start, std::cmp::Reverse(r.end)));
    regions.dedup_by_key(|r| r.start);
}

/// Innermost region containing `line` (the header counts).
pub(crate) fn innermost(regions: &[FoldRegion], line: usize) -> Option<FoldRegion> {
    regions.iter().filter(|r| r.start <= line && line <= r.end).min_by_key(|r| r.end - r.start).copied()
}

/// Regions not contained in another region in `regions` (sorted by header, outer first).
pub(crate) fn outermost(regions: impl IntoIterator<Item = FoldRegion>) -> Vec<FoldRegion> {
    let mut out: Vec<FoldRegion> = Vec::new();
    for r in regions {
        if out.last().is_none_or(|p| r.start > p.end) {
            out.push(r);
        }
    }
    out
}

/// Regions at depth `level` (1 = outermost).
pub(crate) fn at_level(regions: &[FoldRegion], level: usize) -> Vec<FoldRegion> {
    let mut open: Vec<usize> = Vec::new();
    let mut out = Vec::new();
    for r in regions {
        while open.last().is_some_and(|&end| end < r.start) {
            open.pop();
        }
        if open.len() + 1 == level {
            out.push(*r);
        }
        open.push(r.end);
    }
    out
}

/// Char range of a fold: end of line `header` to end of line `last`.
pub(crate) fn char_range(buf: &Buffer, header: usize, last: usize) -> Range<usize> {
    buf.line_start(header) + buf.line_len(header)..buf.line_start(last) + buf.line_len(last)
}

/// Tidy up folds after the text or selection changes: clamp to whole lines, then drop
/// empty ones, ones overlapping a previous fold, or ones hiding a cursor.
pub(crate) fn fix(buf: &Buffer, folds: &mut Vec<Range<usize>>, selections: &[Selection]) {
    if folds.is_empty() {
        return;
    }
    let len = buf.len_chars();
    folds.sort_by_key(|f| f.start);
    let mut out: Vec<Range<usize>> = Vec::with_capacity(folds.len());
    for f in folds.drain(..) {
        let header = buf.char_to_line(f.start.min(len));
        let last = buf.char_to_line(f.end.min(len));
        if last <= header {
            continue;
        }
        let f = char_range(buf, header, last);
        if selections.iter().any(|s| f.start < s.head && s.head <= f.end) || out.last().is_some_and(|p| f.start <= p.end) {
            continue;
        }
        out.push(f);
    }
    *folds = out;
}

/// A cursor landing inside a fold (left/right/word movement) is moved to its edge:
/// to the header when moving back, to the line after the fold when moving forward.
pub(crate) fn snap(folds: &[Range<usize>], old: usize, head: usize, len: usize) -> usize {
    match folds.iter().find(|f| f.start < head && head <= f.end) {
        Some(f) if head < old => f.start,
        Some(f) if f.end < len => f.end + 1,
        _ => head,
    }
}

/// Lines hidden by an editor's folds: (header, last line), sorted and
/// non-overlapping. A "row" is a display line number after hidden lines are skipped.
/// All mappings use binary search: called per visible row every frame, and Fold All on
/// a large file creates thousands of folds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldMap {
    spans: Vec<(usize, usize)>,
    /// `hidden[i]`: number of lines hidden by `spans[..i]`; its length is `spans.len() + 1`.
    hidden: Vec<usize>,
}

impl Default for FoldMap {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl FoldMap {
    pub fn new(spans: Vec<(usize, usize)>) -> Self {
        let mut hidden = Vec::with_capacity(spans.len() + 1);
        hidden.push(0);
        for &(header, last) in &spans {
            hidden.push(hidden[hidden.len() - 1] + (last - header));
        }
        Self { spans, hidden }
    }

    pub fn spans(&self) -> &[(usize, usize)] {
        &self.spans
    }

    /// Number of lines hidden by folds `spans[..i]`.
    fn hidden_before(&self, i: usize) -> usize {
        self.hidden[i]
    }

    /// Index of the fold hiding `line` (the header excluded).
    fn hiding(&self, line: usize) -> Option<usize> {
        let i = self.spans.partition_point(|&(h, _)| h < line).checked_sub(1)?;
        (line <= self.spans[i].1).then_some(i)
    }

    /// Row for line `line`; hidden lines use their header's row.
    pub fn line_to_row(&self, line: usize) -> usize {
        match self.hiding(line) {
            Some(i) => self.spans[i].0 - self.hidden_before(i),
            None => line - self.hidden_before(self.spans.partition_point(|&(h, _)| h < line)),
        }
    }

    pub fn row_to_line(&self, row: usize) -> usize {
        // The header row of fold k (`header - hidden[k]`) is strictly increasing, so it can be binary searched:
        // folds whose header is above `row` add their hidden lines.
        let (mut lo, mut hi) = (0, self.spans.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.spans[mid].0 - self.hidden_before(mid) < row {
                true => lo = mid + 1,
                false => hi = mid,
            }
        }
        row + self.hidden_before(lo)
    }

    /// Number of rows for a document with `lines` lines.
    pub fn row_count(&self, lines: usize) -> usize {
        lines - self.hidden_before(self.spans.len())
    }

    /// The line shown for `line`: its fold header if hidden, otherwise itself.
    pub fn header_of(&self, line: usize) -> usize {
        self.hiding(line).map_or(line, |i| self.spans[i].0)
    }

    /// `line` is a fold header.
    pub fn is_folded(&self, line: usize) -> bool {
        self.spans.binary_search_by_key(&line, |&(h, _)| h).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(regions: &[FoldRegion]) -> Vec<(usize, usize)> {
        regions.iter().map(|r| (r.start, r.end)).collect()
    }

    #[test]
    fn regions_follow_indentation() {
        let buf = Buffer::from_text("a {\n  b\n\n  c\n\nd\n  e");
        let regions = indent_regions(&buf);
        assert_eq!(spans(&regions), vec![(0, 3), (5, 6)], "trailing empty lines not included");
        assert_eq!(innermost(&regions, 2).map(|r| r.start), Some(0), "empty line inside a block");
        assert_eq!(innermost(&regions, 4), None);
    }

    #[test]
    fn nested_regions_and_levels() {
        let buf = Buffer::from_text("a\n  b\n    c\n  d\n    e\nf\n  g");
        let regions = indent_regions(&buf);
        assert_eq!(spans(&regions), vec![(0, 4), (1, 2), (3, 4), (5, 6)]);
        assert_eq!(spans(&outermost(regions.clone())), vec![(0, 4), (5, 6)]);
        assert_eq!(spans(&at_level(&regions, 2)), vec![(1, 2), (3, 4)]);
        assert_eq!(innermost(&regions, 2).map(|r| r.start), Some(1));
    }

    #[test]
    fn region_markers() {
        let buf = Buffer::from_text("// #region setup\nlet a;\nlet b;\n// #endregion\n# region py\nx\n#endregion");
        let regions = indent_regions(&buf);
        assert_eq!(spans(&regions), vec![(0, 3), (4, 6)]);
        assert!(regions.iter().all(|r| r.kind == FoldKind::Region));
    }

    #[test]
    fn fold_map_rows() {
        let map = FoldMap::new(vec![(2, 5), (7, 8)]);
        assert_eq!(map.row_count(10), 6);
        let rows: Vec<usize> = (0..6).map(|r| map.row_to_line(r)).collect();
        assert_eq!(rows, vec![0, 1, 2, 6, 7, 9]);
        for (row, line) in rows.iter().enumerate() {
            assert_eq!(map.line_to_row(*line), row);
        }
        assert_eq!(map.line_to_row(4), 2, "hidden line → header");
        assert_eq!((map.header_of(4), map.header_of(2), map.header_of(6)), (2, 2, 6));
    }

    #[test]
    fn fold_map_binary_search_matches_linear_scan() {
        // Old linear version as a baseline, for many pseudo-random fold layouts.
        let linear_line_to_row = |spans: &[(usize, usize)], line: usize| {
            let mut hidden = 0;
            for &(h, last) in spans {
                if line <= h {
                    break;
                }
                if line <= last {
                    return h - hidden;
                }
                hidden += last - h;
            }
            line - hidden
        };
        let linear_row_to_line = |spans: &[(usize, usize)], row: usize| {
            let mut line = row;
            for &(h, last) in spans {
                if h >= line {
                    break;
                }
                line += last - h;
            }
            line
        };
        let mut seed = 7u64;
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for _ in 0..200 {
            let (mut spans, mut line) = (Vec::new(), next(3) as usize);
            while line < 60 {
                let last = line + 1 + next(5) as usize;
                spans.push((line, last));
                line = last + 1 + next(4) as usize;
            }
            let map = FoldMap::new(spans.clone());
            for l in 0..80 {
                assert_eq!(map.line_to_row(l), linear_line_to_row(&spans, l), "{spans:?} line {l}");
                assert_eq!(map.header_of(l), spans.iter().find(|&&(h, e)| h < l && l <= e).map_or(l, |s| s.0));
                assert_eq!(map.is_folded(l), spans.iter().any(|s| s.0 == l));
            }
            for r in 0..map.row_count(80) {
                assert_eq!(map.row_to_line(r), linear_row_to_line(&spans, r), "{spans:?} row {r}");
            }
        }
        assert_eq!((FoldMap::default().line_to_row(5), FoldMap::default().row_to_line(5), FoldMap::default().row_count(5)), (5, 5, 5));
    }
}
