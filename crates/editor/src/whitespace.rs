//! Indentation and whitespace: detecting a file's indentation (`editor.detectIndentation`) and edits on
//! save (`files.trimTrailingWhitespace`, `files.insertFinalNewline`, `files.trimFinalNewlines`).

use std::ops::Range;

use ropey::Rope;

use super::Editor;

/// Indentation guessed from the file contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indentation {
    pub insert_spaces: bool,
    /// Width of one level; `None` for tab-indented files (tab width stays from settings).
    pub size: Option<usize>,
}

/// Edit-on-save options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SaveOptions {
    pub trim_trailing_whitespace: bool,
    pub insert_final_newline: bool,
    pub trim_final_newlines: bool,
    /// Auto save: trailing whitespace on lines holding a cursor is left alone (being typed).
    pub keep_cursor_lines: bool,
}

/// Lines examined to guess the indentation.
const DETECT_LINES: usize = 10_000;

/// Guess indentation from indented lines: tabs vs spaces by majority, space width by the
/// most frequent indentation difference between non-empty lines (tie → the smaller one).
/// `None` if there are no indented lines.
pub fn detect_indentation(rope: &Rope) -> Option<Indentation> {
    let (mut tabs, mut spaces) = (0usize, 0usize);
    let mut deltas = [0usize; 9];
    let mut prev = 0usize;
    for line in rope.lines().take(DETECT_LINES) {
        if line.chars().all(char::is_whitespace) {
            continue;
        }
        if line.char(0) == '\t' {
            tabs += 1;
            continue;
        }
        let width = line.chars().take_while(|&c| c == ' ').count();
        if width > 0 {
            spaces += 1;
        }
        let delta = width.abs_diff(prev);
        if (1..deltas.len()).contains(&delta) {
            deltas[delta] += 1;
        }
        prev = width;
    }
    if tabs == 0 && spaces == 0 {
        return None;
    }
    if tabs > spaces {
        return Some(Indentation { insert_spaces: false, size: None });
    }
    // A difference of 1 is usually alignment (block comment ` * `), only used if it is the only one.
    let best = (2..deltas.len()).filter(|&d| deltas[d] > 0).max_by_key(|&d| (deltas[d], std::cmp::Reverse(d)));
    let size = best.or((deltas[1] > 0).then_some(1));
    Some(Indentation { insert_spaces: true, size })
}

/// Edits made on save, as sorted, non-overlapping char ranges. Trailing whitespace on
/// `keep` lines is not removed.
pub fn save_edits(rope: &Rope, opts: &SaveOptions, keep: &[usize]) -> Vec<(Range<usize>, String)> {
    let len = rope.len_chars();
    let mut edits = Vec::new();
    // End of content: position after the last character that is not `\n`.
    let content_end = (0..len).rev().find(|&i| rope.char(i) != '\n').map_or(0, |i| i + 1);
    let trim_final = opts.trim_final_newlines && len > content_end + 1;
    if opts.trim_trailing_whitespace {
        for (n, line) in rope.lines().enumerate().filter(|(n, _)| !keep.contains(n)) {
            let start = rope.line_to_char(n);
            let text_len = line.len_chars() - usize::from(line.chars().last() == Some('\n'));
            let kept = (0..text_len).rev().find(|&i| !matches!(line.char(i), ' ' | '\t')).map_or(0, |i| i + 1);
            if kept < text_len {
                edits.push((start + kept..start + text_len, String::new()));
            }
        }
    }
    if trim_final {
        edits.push((content_end + 1..len, String::new()));
    }
    if opts.insert_final_newline && len > 0 && rope.char(len - 1) != '\n' {
        edits.push((len..len, "\n".into()));
    }
    edits
}

impl Editor {
    /// Guessed indentation from the document contents.
    pub fn detect_indentation(&self) -> Option<Indentation> {
        detect_indentation(self.buffer().rope())
    }

    /// Apply the save edits (one undo step, selections shift along). `true` if anything
    /// changed.
    pub fn apply_save_edits(&mut self, opts: &SaveOptions) -> bool {
        let keep = match opts.keep_cursor_lines {
            true => self.cursor_lines(),
            false => Vec::new(),
        };
        let edits = save_edits(self.buffer().rope(), opts, &keep);
        let changed = !edits.is_empty();
        if changed {
            self.apply_edits(edits);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detect(text: &str) -> Option<Indentation> {
        detect_indentation(&Rope::from_str(text))
    }

    #[test]
    fn detects_tabs_and_space_width() {
        assert_eq!(detect("a\nb\n"), None);
        assert_eq!(detect("f {\n\tx\n\t\ty\n}\n"), Some(Indentation { insert_spaces: false, size: None }));
        let two = "a:\n  b:\n    c\n  d\ne\n";
        assert_eq!(detect(two), Some(Indentation { insert_spaces: true, size: Some(2) }));
        let four = "fn x() {\n    if y {\n        z();\n    }\n}\n/**\n * doc\n */\n";
        assert_eq!(detect(four), Some(Indentation { insert_spaces: true, size: Some(4) }));
    }

    #[test]
    fn save_edits_trim_and_final_newline() {
        let mut e = Editor::from_text("a  \nb\t\n\n\n");
        let all = SaveOptions { trim_trailing_whitespace: true, insert_final_newline: true, trim_final_newlines: true, keep_cursor_lines: false };
        assert!(e.apply_save_edits(&all));
        assert_eq!(e.text(), "a\nb\n");
        assert!(!e.apply_save_edits(&all), "already clean");

        let mut e = Editor::from_text("x ");
        e.apply_save_edits(&all);
        assert_eq!(e.text(), "x\n", "trailing whitespace removed, then a newline added");

        let mut e = Editor::from_text("x\n\n");
        assert!(!e.apply_save_edits(&SaveOptions::default()));
        e.apply_save_edits(&SaveOptions { trim_final_newlines: true, ..Default::default() });
        assert_eq!(e.text(), "x\n");
        assert!(!Editor::from_text("").apply_save_edits(&all), "empty file gets no newline");

        let mut e = Editor::from_text("a  \nb  ");
        e.move_doc_end(false);
        e.apply_save_edits(&SaveOptions { keep_cursor_lines: true, ..all });
        assert_eq!(e.text(), "a\nb  \n", "cursor line not trimmed on auto save");
    }
}
