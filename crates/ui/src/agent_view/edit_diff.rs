//! Diff of Edit/Write cards in the agent chat, like the VS Code extension: only changed lines and
//! one line of context around them, grouped per hunk. Hunks that only add or only
//! delete are shown in one column; hunks that replace lines are shown side by side.

use std::ops::Range;

/// Unchanged context lines above and below each change.
const CONTEXT: usize = 1;

/// One side of a diff row: line number (0-based) in the file, text, and the changed byte ranges.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Cell {
    pub line: usize,
    pub text: String,
    pub marks: Vec<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Row {
    pub old: Option<Cell>,
    pub new: Option<Cell>,
    pub changed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Hunk {
    pub rows: Vec<Row>,
    /// Has both deleted and added lines: shown side by side.
    pub split: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct EditDiff {
    pub hunks: Vec<Hunk>,
    pub added: usize,
    pub removed: usize,
    /// Line numbers are meaningful (diff against file contents); `false` = only edit text snippets.
    pub numbered: bool,
    /// Lines not shown because they exceed `max_rows`.
    pub hidden: usize,
}

impl EditDiff {
    /// Diff `before` → `after`, showing at most `max_rows` rows.
    pub fn new(before: &str, after: &str, numbered: bool, max_rows: usize) -> Self {
        let rows = git::side_by_side(before, after);
        let (old_lines, new_lines): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
        let cell = |lines: &[&str], i: Option<usize>, marks: &[Range<usize>]| {
            i.map(|line| Cell { line, text: lines.get(line).copied().unwrap_or_default().to_string(), marks: marks.to_vec() })
        };
        let mut diff = EditDiff { numbered, ..Default::default() };
        // Visible line ranges: each changed line ± context, touching ones merged.
        let mut spans: Vec<Range<usize>> = Vec::new();
        for (i, r) in rows.iter().enumerate().filter(|(_, r)| r.changed) {
            diff.added += r.new.is_some() as usize;
            diff.removed += r.old.is_some() as usize;
            let span = i.saturating_sub(CONTEXT)..(i + 1 + CONTEXT).min(rows.len());
            match spans.last_mut() {
                Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
                _ => spans.push(span),
            }
        }
        let mut budget = max_rows;
        for span in spans {
            let take = span.len().min(budget);
            diff.hidden += span.len() - take;
            budget -= take;
            if take == 0 {
                continue;
            }
            let rows: Vec<Row> = rows[span.start..span.start + take]
                .iter()
                .map(|r| Row { old: cell(&old_lines, r.old, &r.old_marks), new: cell(&new_lines, r.new, &r.new_marks), changed: r.changed })
                .collect();
            let split = rows.iter().any(|r| r.changed && r.old.is_some()) && rows.iter().any(|r| r.changed && r.new.is_some());
            diff.hunks.push(Hunk { rows, split });
        }
        diff
    }

    /// Concatenation of several snippet diffs (MultiEdit without file contents): hunks in order.
    pub fn concat(parts: impl IntoIterator<Item = EditDiff>, max_rows: usize) -> Self {
        let mut out = EditDiff::default();
        for part in parts {
            out.added += part.added;
            out.removed += part.removed;
            out.hidden += part.hidden;
            for hunk in part.hunks {
                let shown: usize = out.hunks.iter().map(|h| h.rows.len()).sum();
                match shown + hunk.rows.len() <= max_rows {
                    true => out.hunks.push(hunk),
                    false => out.hidden += hunk.rows.len(),
                }
            }
        }
        out
    }
}

/// Split ranges `highlights` (bytes in `lines` joined with `\n`) into per-line ranges.
pub(super) fn split_by_line<T: Clone>(lines: &[String], highlights: Vec<(Range<usize>, T)>) -> Vec<Vec<(Range<usize>, T)>> {
    let mut start = 0;
    lines
        .iter()
        .map(|line| {
            let span = start..start + line.len();
            start = span.end + 1;
            highlights
                .iter()
                .filter(|(r, _)| r.start < span.end && r.end > span.start)
                .map(|(r, style)| (r.start.max(span.start) - span.start..r.end.min(span.end) - span.start, style.clone()))
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_are_split_per_line() {
        let lines = ["let a".to_string(), String::new(), "/* x".to_string()];
        // "let" on line 0, a comment from line 2 running past the end.
        let split = split_by_line(&lines, vec![(0..3, 'k'), (7..20, 'c')]);
        assert_eq!(split, vec![vec![(0..3, 'k')], vec![], vec![(0..4, 'c')]]);
    }

    fn shape(d: &EditDiff) -> Vec<(bool, Vec<(Option<usize>, Option<usize>, bool)>)> {
        d.hunks
            .iter()
            .map(|h| (h.split, h.rows.iter().map(|r| (r.old.as_ref().map(|c| c.line), r.new.as_ref().map(|c| c.line), r.changed)).collect()))
            .collect()
    }

    #[test]
    fn pure_insert_is_one_column_with_one_line_of_context() {
        let d = EditDiff::new("a\nb\nc\nd\n", "a\nb\nX\nY\nc\nd\n", true, 40);
        assert_eq!((d.added, d.removed), (2, 0));
        assert_eq!(shape(&d), vec![(false, vec![(Some(1), Some(1), false), (None, Some(2), true), (None, Some(3), true), (Some(2), Some(4), false)])]);
    }

    #[test]
    fn replaced_lines_split_and_far_changes_become_separate_hunks() {
        let before = "1\n2\n3\n4\n5\n6\n7\n8\n";
        let after = "1\nTWO\n3\n4\n5\n6\n7\nEIGHT\n";
        let d = EditDiff::new(before, after, true, 40);
        assert_eq!(d.hunks.len(), 2, "far-apart changes = two hunks");
        assert!(d.hunks.iter().all(|h| h.split));
        assert_eq!(d.hunks[0].rows.len(), 3, "one line of context above and below");
        let changed = d.hunks[0].rows.iter().find(|r| r.changed).unwrap();
        assert_eq!(changed.new.as_ref().map(|c| c.text.as_str()), Some("TWO"));
        // Touching hunks are merged.
        assert_eq!(EditDiff::new("1\n2\n3\n4\n", "X\n2\nY\n4\n", true, 40).hunks.len(), 1);
    }

    #[test]
    fn rows_beyond_the_limit_are_counted_as_hidden() {
        let after: String = (0..10).map(|i| format!("{i}\n")).collect();
        let d = EditDiff::new("", &after, true, 4);
        assert_eq!((d.hunks[0].rows.len(), d.hidden, d.added), (4, 6, 10));
        let both = EditDiff::concat([EditDiff::new("a\n", "b\n", false, 40), EditDiff::new("c\n", "d\n", false, 40)], 1);
        assert_eq!((both.hunks.len(), both.hidden, both.added, both.removed), (1, 1, 2, 2));
    }
}
