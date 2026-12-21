use std::ops::Range;

use ropey::Rope;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
}

impl LineEnding {
    pub fn label(self) -> &'static str {
        match self {
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CRLF",
        }
    }
}

/// Document text. Inside the rope lines are always separated by `\n`; the original line ending and BOM
/// are remembered and restored in `to_text`, so CRLF files stay CRLF after saving.
#[derive(Clone)]
pub struct Buffer {
    pub(crate) rope: Rope,
    pub line_ending: LineEnding,
    pub(crate) bom: bool,
}

impl Buffer {
    pub fn from_text(text: &str) -> Self {
        let (text, bom) = match text.strip_prefix('\u{feff}') {
            Some(rest) => (rest, true),
            None => (text, false),
        };
        // ponytail: the line ending is determined by its first occurrence; mixed files become all CRLF.
        let line_ending = if text.contains("\r\n") { LineEnding::CrLf } else { LineEnding::Lf };
        let rope = match line_ending {
            LineEnding::CrLf => Rope::from_str(&text.replace("\r\n", "\n")),
            LineEnding::Lf => Rope::from_str(text),
        };
        Self { rope, line_ending, bom }
    }

    pub fn to_text(&self) -> String {
        let mut out = String::with_capacity(self.rope.len_bytes() + 3);
        if self.bom {
            out.push('\u{feff}');
        }
        for chunk in self.rope.chunks() {
            match self.line_ending {
                LineEnding::Lf => out.push_str(chunk),
                LineEnding::CrLf => out.push_str(&chunk.replace('\n', "\r\n")),
            }
        }
        out
    }

    /// `text` (lines separated by `\n`) in this buffer's file format: the same line ending and BOM.
    pub fn format_like(&self, text: &str) -> String {
        let mut out = if self.bom { String::from('\u{feff}') } else { String::new() };
        match self.line_ending {
            LineEnding::Lf => out.push_str(text),
            LineEnding::CrLf => out.push_str(&text.replace('\n', "\r\n")),
        }
        out
    }

    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }

    /// Line content without the trailing `\n`.
    pub fn line(&self, line: usize) -> String {
        let mut s = self.rope.line(line).to_string();
        if s.ends_with('\n') {
            s.pop();
        }
        s
    }

    pub fn line_len(&self, line: usize) -> usize {
        let slice = self.rope.line(line);
        let len = slice.len_chars();
        if len > 0 && slice.char(len - 1) == '\n' { len - 1 } else { len }
    }

    /// Length (chars, without `\n`) of the longest line; used for the horizontal scrollbar width.
    /// Scans raw bytes (char = a byte that isn't a UTF-8 continuation): recomputed on every text
    /// change, ±5x faster than the rope's line iterator on large files.
    pub fn longest_line(&self) -> usize {
        let (mut longest, mut n) = (0, 0);
        for chunk in self.rope.chunks() {
            for &b in chunk.as_bytes() {
                if b == b'\n' {
                    longest = longest.max(n);
                    n = 0;
                } else if b & 0xC0 != 0x80 {
                    n += 1;
                }
            }
        }
        longest.max(n)
    }

    pub fn line_start(&self, line: usize) -> usize {
        self.rope.line_to_char(line)
    }

    pub fn char_to_line(&self, offset: usize) -> usize {
        self.rope.char_to_line(offset)
    }

    /// (line, column) in chars.
    pub fn offset_to_point(&self, offset: usize) -> (usize, usize) {
        let line = self.rope.char_to_line(offset);
        (line, offset - self.rope.line_to_char(line))
    }

    pub fn point_to_offset(&self, line: usize, col: usize) -> usize {
        let line = line.min(self.len_lines() - 1);
        self.line_start(line) + col.min(self.line_len(line))
    }

    pub fn slice(&self, start: usize, end: usize) -> String {
        self.rope.slice(start..end).to_string()
    }

    /// LSP position (line, column in UTF-16 code units) → char offset. Lines/columns past the
    /// end are clamped, columns in the middle of a surrogate pair are rounded up to the next char.
    /// Uses ropey's UTF-16 index (O(log n)), not walking lines: LSP results for a single-line
    /// 100 KB JSON contain thousands of positions, walking per position freezes the UI.
    pub fn offset_from_utf16(&self, line: usize, col16: usize) -> usize {
        let line = line.min(self.len_lines() - 1);
        let start = self.line_start(line);
        let line_end16 = self.rope.char_to_utf16_cu(start + self.line_len(line));
        let target = (self.rope.char_to_utf16_cu(start) + col16).min(line_end16);
        let c = self.rope.utf16_cu_to_char(target);
        // `utf16_cu_to_char` rounds down in the middle of a surrogate pair; we round up.
        if self.rope.char_to_utf16_cu(c) < target { c + 1 } else { c }
    }

    /// Char offset → LSP position (line, UTF-16 column).
    pub fn offset_to_utf16(&self, offset: usize) -> (usize, usize) {
        let offset = offset.min(self.len_chars());
        let line = self.rope.char_to_line(offset);
        (line, self.rope.char_to_utf16_cu(offset) - self.rope.char_to_utf16_cu(self.line_start(line)))
    }

    /// The single range that changed from `old` to `self` (common prefix and suffix trimmed):
    /// the char range in `old` and its replacement range in `self`. `None` if the texts are equal.
    // ponytail: compares chunks from both ends, O(n) memcmp per call (~1 ms for
    // 10 MB); keep a list of edits in `Document` if this shows up on huge files.
    pub fn changed_range(&self, old: &Buffer) -> Option<(Range<usize>, Range<usize>)> {
        let (a, b) = (&old.rope, &self.rope);
        let prefix = common_bytes(a.chunks(), b.chunks(), false);
        if prefix == a.len_bytes() && prefix == b.len_bytes() {
            return None;
        }
        fn back(r: &Rope) -> ropey::iter::Chunks<'_> {
            r.chunks_at_byte(r.len_bytes()).0.reversed()
        }
        let suffix = common_bytes(back(a), back(b), true).min(a.len_bytes().min(b.len_bytes()) - prefix);
        // Char boundaries in the identical part always line up in both texts.
        let start = a.byte_to_char(prefix);
        let ceil = |r: &Rope, byte: usize| {
            let c = r.byte_to_char(byte);
            if r.char_to_byte(c) < byte { c + 1 } else { c }
        };
        Some((start..ceil(a, a.len_bytes() - suffix), start..ceil(b, b.len_bytes() - suffix)))
    }
}

/// Length (bytes) of the common prefix of two chunk sequences; `rev`: chunks come from the back
/// and are compared from their ends.
fn common_bytes<'a>(mut a: impl Iterator<Item = &'a str>, mut b: impl Iterator<Item = &'a str>, rev: bool) -> usize {
    let (mut x, mut y): (&[u8], &[u8]) = (&[], &[]);
    let mut n = 0;
    loop {
        if x.is_empty() {
            match a.next() {
                Some(c) => x = c.as_bytes(),
                None => return n,
            }
            continue;
        }
        if y.is_empty() {
            match b.next() {
                Some(c) => y = c.as_bytes(),
                None => return n,
            }
            continue;
        }
        let k = x.len().min(y.len());
        let (xs, ys) = if rev { (&x[x.len() - k..], &y[y.len() - k..]) } else { (&x[..k], &y[..k]) };
        if xs != ys {
            let same = if rev {
                xs.iter().rev().zip(ys.iter().rev()).take_while(|(p, q)| p == q).count()
            } else {
                xs.iter().zip(ys).take_while(|(p, q)| p == q).count()
            };
            return n + same;
        }
        n += k;
        if rev {
            (x, y) = (&x[..x.len() - k], &y[..y.len() - k]);
        } else {
            (x, y) = (&x[k..], &y[k..]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_line_ignores_newline() {
        assert_eq!(Buffer::from_text("ab\nabcde\nabc\n").longest_line(), 5);
        assert_eq!(Buffer::from_text("").longest_line(), 0);
        assert_eq!(Buffer::from_text("é😀x\nab").longest_line(), 3, "counted per char, not per byte");
    }

    #[test]
    fn roundtrip_crlf_and_bom() {
        let src = "\u{feff}a\r\nb\r\n";
        let buf = Buffer::from_text(src);
        assert_eq!(buf.line_ending, LineEnding::CrLf);
        assert_eq!(buf.line(0), "a");
        assert_eq!(buf.len_lines(), 3);
        assert_eq!(buf.to_text(), src);
        assert_eq!(buf.format_like("x\ny\n"), "\u{feff}x\r\ny\r\n");
        assert_eq!(Buffer::from_text("a\n").format_like("x\ny"), "x\ny");
    }

    #[test]
    fn lone_cr_is_not_a_line_break() {
        let buf = Buffer::from_text("a\rb\nc");
        assert_eq!(buf.len_lines(), 2);
        assert_eq!(buf.line(0), "a\rb");
    }

    #[test]
    fn points() {
        let buf = Buffer::from_text("ab\ncde");
        assert_eq!(buf.offset_to_point(4), (1, 1));
        assert_eq!(buf.point_to_offset(0, 99), 2);
        assert_eq!(buf.point_to_offset(9, 0), 3);
    }

    #[test]
    fn utf16_positions() {
        // 😀 = 2 code unit UTF-16, 1 char.
        let buf = Buffer::from_text("a😀b
xy");
        assert_eq!(buf.offset_to_utf16(2), (0, 3));
        assert_eq!(buf.offset_from_utf16(0, 3), 2);
        assert_eq!(buf.offset_from_utf16(0, 2), 2, "middle of a surrogate → next char");
        assert_eq!(buf.offset_from_utf16(0, 99), 3, "clamped to the end of the line, not to the next line");
        assert_eq!(buf.offset_from_utf16(1, 1), 5);
        assert_eq!(buf.offset_from_utf16(9, 0), 4);
        assert_eq!(buf.offset_to_utf16(99), (1, 2));
    }

    #[test]
    fn changed_range_trims_common_ends() {
        let diff = |a: &str, b: &str| Buffer::from_text(b).changed_range(&Buffer::from_text(a));
        assert_eq!(diff("abc", "abc"), None);
        assert_eq!(diff("abc", "abXc"), Some((2..2, 2..3)));
        assert_eq!(diff("abc", "ac"), Some((1..2, 1..1)));
        assert_eq!(diff("aaa", "aaaa"), Some((3..3, 3..4)), "prefix and suffix don't overlap");
        assert_eq!(diff("", "x"), Some((0..0, 0..1)));
        // é = C3 A9, © = C2 A9: the last byte is the same, but the range must cover a whole char.
        assert_eq!(diff("aé!", "a©!"), Some((1..2, 1..2)));
        assert_eq!(diff("ü", "ä"), Some((0..1, 0..1)), "same first byte (C3)");

        // Large rope with many chunks: an edit in the middle.
        let big: String = (0..5000).map(|i| format!("line {i}\n")).collect();
        let mut edited = big.clone();
        edited.insert(20_000, '😀');
        assert_eq!(diff(&big, &edited), Some((20_000..20_000, 20_000..20_001)));
    }
}
