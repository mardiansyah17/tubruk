//! Git merge conflict blocks in text (`<<<<<<<`, optional `|||||||` from the diff3 style, `=======`,
//! `>>>>>>>`) and their resolution: take the current side, the incoming side, or both.

use std::ops::Range;

use crate::Buffer;

/// One conflict block; all values are line numbers (0-based).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// The `<<<<<<<` line.
    pub start: usize,
    /// The `|||||||` line (base version content), if present.
    pub base: Option<usize>,
    /// The `=======` line.
    pub separator: usize,
    /// The `>>>>>>>` line.
    pub end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    Current,
    Incoming,
    Both,
}

fn marker(line: &str, c: char) -> bool {
    let mut chars = line.chars();
    (0..7).all(|_| chars.next() == Some(c)) && chars.next().is_none_or(|n| n == ' ' || n == '\r')
}

/// The text contains `<<<<<<<` anywhere (including one split across rope chunk boundaries). Scans raw
/// bytes: ±20x faster than walking lines, and almost all files have no conflicts.
fn has_start_marker(buffer: &Buffer) -> bool {
    const M: &str = "<<<<<<<";
    // Length of the run of `<` at the end of the previous chunk, for markers split across two chunks.
    let mut tail = 0;
    for chunk in buffer.rope().chunks() {
        let lead = chunk.bytes().take_while(|&b| b == b'<').count();
        if tail + lead >= M.len() || chunk.contains(M) {
            return true;
        }
        tail = if lead == chunk.len() { tail + lead } else { chunk.bytes().rev().take_while(|&b| b == b'<').count() };
    }
    false
}

/// All complete conflict blocks, in line order. Unpaired markers are skipped.
// ponytail: scans all lines on every text change (O(n)), preceded by a cheap byte scan.
pub fn conflicts(buffer: &Buffer) -> Vec<Conflict> {
    let mut out = Vec::new();
    if !has_start_marker(buffer) {
        return out;
    }
    let mut open: Option<(usize, Option<usize>, Option<usize>)> = None;
    for (i, line) in buffer.rope().lines().enumerate() {
        // Only lines starting with a marker need to be turned into a String.
        let first = line.chars().next();
        if !matches!(first, Some('<' | '|' | '=' | '>')) {
            continue;
        }
        let text = line.to_string();
        let text = text.trim_end_matches('\n');
        if marker(text, '<') {
            open = Some((i, None, None));
        } else if let Some((start, base, separator)) = &mut open {
            if marker(text, '|') && base.is_none() && separator.is_none() {
                *base = Some(i);
            } else if text == "=======" && separator.is_none() {
                *separator = Some(i);
            } else if marker(text, '>') && let Some(separator) = *separator {
                out.push(Conflict { start: *start, base: *base, separator, end: i });
                open = None;
            }
        }
    }
    out
}

impl Conflict {
    /// The edit that resolves this conflict: the char range of the whole block and its replacement text.
    pub fn resolve(&self, buffer: &Buffer, resolution: Resolution) -> (Range<usize>, String) {
        let lines = |range: Range<usize>| -> String {
            match range.is_empty() {
                true => String::new(),
                false => buffer.slice(buffer.line_start(range.start), line_end(buffer, range.end - 1)),
            }
        };
        let current = lines(self.start + 1..self.base.unwrap_or(self.separator));
        let incoming = lines(self.separator + 1..self.end);
        let text = match resolution {
            Resolution::Current => current,
            Resolution::Incoming => incoming,
            Resolution::Both => current + &incoming,
        };
        (buffer.line_start(self.start)..line_end(buffer, self.end), text)
    }

    /// Content lines of the current side (without markers).
    pub fn current_lines(&self) -> Range<usize> {
        self.start + 1..self.base.unwrap_or(self.separator)
    }

    /// Content lines of the incoming side (without markers).
    pub fn incoming_lines(&self) -> Range<usize> {
        self.separator + 1..self.end
    }
}

/// Char offset after the `\n` of line `line` (or the end of the text).
fn line_end(buffer: &Buffer, line: usize) -> usize {
    match line + 1 < buffer.len_lines() {
        true => buffer.line_start(line + 1),
        false => buffer.len_chars(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\nagain\n>>>>>>> feature\nb\n";

    fn apply(text: &str, r: Resolution) -> String {
        let buffer = Buffer::from_text(text);
        let (range, new) = conflicts(&buffer)[0].resolve(&buffer, r);
        let mut s: Vec<char> = text.chars().collect();
        s.splice(range, new.chars());
        s.into_iter().collect()
    }

    #[test]
    fn finds_conflicts() {
        let b = Buffer::from_text(TEXT);
        assert_eq!(conflicts(&b), vec![Conflict { start: 1, base: None, separator: 3, end: 6 }]);
        let diff3 = "<<<<<<< ours\nx\n||||||| base\no\n=======\ny\n>>>>>>> theirs";
        let c = &conflicts(&Buffer::from_text(diff3))[0];
        assert_eq!((c.base, c.separator, c.end), (Some(2), 4, 6));
        assert_eq!((c.current_lines(), c.incoming_lines()), (1..2, 5..6));
        // No closing marker, or `=======` outside a block: not a conflict.
        assert!(conflicts(&Buffer::from_text("<<<<<<< a\nx\n=======\n")).is_empty());
        assert!(conflicts(&Buffer::from_text("=======\n>>>>>>> x\n")).is_empty());
        assert!(conflicts(&Buffer::from_text("<<<<<<<< not\n=======\n>>>>>>> x\n")).is_empty());
    }

    #[test]
    fn start_marker_across_chunks() {
        // The rope splits long text into many chunks; markers at any position are still found.
        for at in [0, 500, 1000, 1021, 1022, 1023, 1024, 1025, 3000] {
            let mut text = "a".repeat(4000);
            text.insert_str(at, "\n<<<<<<< HEAD\n");
            assert!(has_start_marker(&Buffer::from_text(&text)), "position {at}");
        }
        assert!(!has_start_marker(&Buffer::from_text(&"<<<<<< x\n".repeat(500))));
    }

    #[test]
    fn resolves_conflicts() {
        assert_eq!(apply(TEXT, Resolution::Current), "a\nours\nb\n");
        assert_eq!(apply(TEXT, Resolution::Incoming), "a\ntheirs\nagain\nb\n");
        assert_eq!(apply(TEXT, Resolution::Both), "a\nours\ntheirs\nagain\nb\n");
        let diff3 = "<<<<<<< ours\nx\n||||||| base\no\n=======\ny\n>>>>>>> theirs";
        assert_eq!(apply(diff3, Resolution::Current), "x\n");
        assert_eq!(apply(diff3, Resolution::Incoming), "y\n");
        assert_eq!(apply("<<<<<<< a\n=======\ny\n>>>>>>> b\n", Resolution::Current), "");
    }
}
