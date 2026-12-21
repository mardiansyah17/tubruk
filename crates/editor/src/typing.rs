//! VS Code-style typing: auto-closing brackets and quotes, typing over closers, wrapping selections,
//! deleting empty pairs, and copying/cutting lines when there is no selection.

use std::ops::Range;

use super::{BRACKETS, EditKind, Editor, Selection, apply};

/// When closers are inserted automatically (`editor.autoClosingBrackets` / `editor.autoClosingQuotes`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoClose {
    Always,
    /// Only before VS Code's default `autoCloseBefore` characters or at the end of the text.
    #[default]
    LanguageDefined,
    BeforeWhitespace,
    Never,
}

impl AutoClose {
    /// `before`: the `autoCloseBefore` characters for `LanguageDefined` mode.
    fn allows(self, next: Option<char>, before: &str) -> bool {
        match self {
            AutoClose::Always => true,
            AutoClose::LanguageDefined => next.is_none_or(|c| before.contains(c)),
            AutoClose::BeforeWhitespace => next.is_none_or(char::is_whitespace),
            AutoClose::Never => false,
        }
    }
}

/// Typing options from settings.
// ponytail: "auto" for `autoClosingOvertype`/`autoClosingDelete` is treated like "always"
// (manually typed closers are also skipped/deleted); track auto-inserted closers if
// the difference becomes noticeable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypingOptions {
    pub brackets: AutoClose,
    pub quotes: AutoClose,
    /// Typing a closer right in front of the same closer only moves the cursor.
    pub overtype: bool,
    /// Backspace between an empty pair (`(|)`) deletes both.
    pub delete_pair: bool,
    /// Brackets/quotes typed while there is a selection wrap the selection (`editor.autoSurround`).
    pub surround_brackets: bool,
    pub surround_quotes: bool,
}

impl Default for TypingOptions {
    fn default() -> Self {
        Self {
            brackets: AutoClose::LanguageDefined,
            quotes: AutoClose::LanguageDefined,
            overtype: true,
            delete_pair: true,
            surround_brackets: true,
            surround_quotes: true,
        }
    }
}

const QUOTES: [char; 3] = ['"', '\'', '`'];
/// VS Code's default `autoCloseBefore`: brackets are also closed before quotes (`:class="|"` → `{}`),
/// quotes aren't.
const BRACKETS_CLOSE_BEFORE: &str = "'\"`;:.,=}])> \n\t";
const QUOTES_CLOSE_BEFORE: &str = ";:.,=}])> \n\t";

/// Token at the cursor position, for the `notIn` rules of VS Code quote pairs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    String,
    Comment,
    Other,
}

/// Kind of a single character according to its leaf scope.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Char {
    /// String content.
    Text,
    /// Opening/closing string quote.
    Quote,
    Comment,
    Other,
}

fn char_kind(scope: &str) -> Char {
    let leaf = scope.rsplit(' ').next().unwrap_or(scope);
    match leaf {
        l if l.starts_with("string") => Char::Text,
        l if l.starts_with("punctuation.definition.string") => Char::Quote,
        l if l.starts_with("comment") || l.starts_with("punctuation.definition.comment") => Char::Comment,
        _ => Char::Other,
    }
}

/// Token between characters `prev` and `next` (`None` = end of line/text). A string that isn't
/// closed at the end of a line is still a string.
/// ponytail: an empty string (`"|"`) is treated as not a string, because empty Vue/HTML attribute values
/// (`:class="|"`) are really expressions; VS Code JS doesn't close `'` there.
fn token_between(prev: Option<Char>, next: Option<Char>) -> Token {
    use Char::*;
    match (prev, next) {
        (Some(Text), Some(Text | Quote) | None) | (Some(Quote), Some(Text)) => Token::String,
        (Some(Comment), Some(Comment) | None) => Token::Comment,
        _ => Token::Other,
    }
}

/// Languages where `'` isn't a string quote (Rust lifetimes), like VS Code's language configuration.
const NO_SINGLE_QUOTE_PAIR: &[&str] = &["Rust"];

/// One typing edit: range, text, and final selection (anchor, head) relative to the start of the
/// inserted text (`None` = cursor at the end of the text).
type Typed = (Range<usize>, String, Option<(usize, usize)>);

/// Closer for opener `c` (bracket or quote).
fn closing(c: char) -> Option<char> {
    BRACKETS.iter().find(|(o, _)| *o == c).map(|&(_, close)| close).or(QUOTES.contains(&c).then_some(c))
}

impl Editor {
    /// Type one character at all cursors with auto-closing rules. If no rule
    /// applies, same as `insert` (including closing bracket alignment).
    pub fn type_char(&mut self, c: char, opts: &TypingOptions) {
        let quote = QUOTES.contains(&c);
        let opener = BRACKETS.iter().any(|(o, _)| *o == c);
        let closer = quote || BRACKETS.iter().any(|(_, close)| *close == c);
        let plan: Vec<Typed> = {
            let doc = self.doc.borrow();
            let rope = doc.buffer.rope();
            doc.selections(self.id)
                .iter()
                .map(|s| {
                    let typed = (s.range(), c.to_string(), None);
                    let next = rope.get_char(s.head);
                    if s.is_empty() && closer && opts.overtype && next == Some(c) {
                        return (s.head..s.head + 1, c.to_string(), None);
                    }
                    let Some(close) = closing(c) else { return typed };
                    if !s.is_empty() {
                        let surround = if quote { opts.surround_quotes } else { opts.surround_brackets };
                        if !surround {
                            return typed;
                        }
                        let inner = rope.slice(s.range()).to_string();
                        let n = inner.chars().count();
                        let (anchor, head) = if s.anchor <= s.head { (1, 1 + n) } else { (1 + n, 1) };
                        return (s.range(), format!("{c}{inner}{close}"), Some((anchor, head)));
                    }
                    let prev = s.head.checked_sub(1).map(|i| rope.char(i));
                    let auto = if quote {
                        opts.quotes.allows(next, QUOTES_CLOSE_BEFORE)
                            && !prev.is_some_and(|p| p.is_alphanumeric() || p == '_' || p == c)
                            && !(c == '\'' && self.language().is_some_and(|l| NO_SINGLE_QUOTE_PAIR.contains(&l.name)))
                            // VS Code `notIn`: `"` isn't closed in strings, `'` and `` ` `` aren't in comments either.
                            && match self.token_at(s.head) {
                                Token::String => false,
                                Token::Comment => c == '"',
                                Token::Other => true,
                            }
                    } else {
                        opener && opts.brackets.allows(next, BRACKETS_CLOSE_BEFORE)
                    };
                    match auto {
                        true => (s.range(), format!("{c}{close}"), Some((1, 1))),
                        false => typed,
                    }
                })
                .collect()
        };
        if plan.iter().all(|(r, t, sel)| sel.is_none() && t.chars().count() == 1 && r.is_empty()) {
            return self.insert(&c.to_string());
        }
        let id = self.id;
        self.with(|doc, selections| {
            let marks: Vec<_> = plan.iter().map(|(_, text, sel)| (text.chars().count(), *sel)).collect();
            apply(doc, selections, id, EditKind::Typing, plan.into_iter().map(|(r, t, _)| (r, t)).collect());
            // `apply` puts the cursor at the end of each inserted text; move it inside the pair.
            if selections.len() == marks.len() {
                for (s, (n, sel)) in selections.iter_mut().zip(marks) {
                    if let Some((anchor, head)) = sel {
                        let start = s.head - n;
                        *s = Selection { anchor: start + anchor, head: start + head, goal: None, upstream: false };
                    }
                }
            }
        });
    }

    /// Token at position `at` according to grammar scopes; `Other` without a grammar.
    fn token_at(&self, at: usize) -> Token {
        let len = self.buffer().len_chars();
        let line_end = |i: usize| i >= len || self.buffer().rope().char(i) == '\n';
        let spans = self.highlights(at.saturating_sub(1)..(at + 1).min(len));
        let kind = |i: usize| spans.iter().find(|(r, _)| r.contains(&i)).map_or(Char::Other, |(_, scope)| char_kind(scope));
        let prev = at.checked_sub(1).map(kind);
        let next = (!line_end(at)).then(|| kind(at));
        token_between(prev, next)
    }

    /// Backspace; with `delete_pair`, a cursor between an empty pair deletes both.
    pub fn backspace_with(&mut self, opts: &TypingOptions) {
        if !opts.delete_pair {
            return self.backspace();
        }
        self.edit(EditKind::Other, |buf, s| {
            let rope = buf.rope();
            if !s.is_empty() {
                return (s.range(), String::new());
            }
            let Some(prev) = s.head.checked_sub(1) else { return (0..0, String::new()) };
            let pair = closing(rope.char(prev)).is_some_and(|close| rope.get_char(s.head) == Some(close));
            (prev..if pair { s.head + 1 } else { s.head }, String::new())
        });
    }

    /// Text to copy. If all selections are empty and `whole_lines`
    /// (`editor.emptySelectionClipboard`), each cursor's line along with its `\n`.
    pub fn copy_text(&self, whole_lines: bool) -> String {
        let text = self.selected_text();
        if !text.is_empty() || !whole_lines {
            return text;
        }
        let buf = self.buffer();
        self.cursor_lines()
            .into_iter()
            .map(|line| {
                let mut s = buf.line(line);
                s.push('\n');
                s
            })
            .collect()
    }

    /// Cut: the selection, or (all selections empty and `whole_lines`) each cursor's whole line.
    /// Returns the cut text.
    pub fn cut_text(&mut self, whole_lines: bool) -> String {
        let text = self.copy_text(whole_lines);
        if !self.selected_text().is_empty() || !whole_lines {
            self.cut();
            return text;
        }
        let edits: Vec<(Range<usize>, String)> = {
            let buf = self.buffer();
            let total = buf.len_lines();
            self.cursor_lines()
                .into_iter()
                .map(|line| {
                    let start = buf.line_start(line);
                    let range = match line + 1 < total {
                        true => start..buf.line_start(line + 1),
                        // Last line: also delete the preceding `\n`.
                        false => start.saturating_sub(1)..buf.len_chars(),
                    };
                    (range, String::new())
                })
                .collect()
        };
        let id = self.id;
        self.with(|doc, selections| apply(doc, selections, id, EditKind::Other, edits));
        text
    }

    /// Unique line numbers of each cursor, sorted.
    pub(crate) fn cursor_lines(&self) -> Vec<usize> {
        let buf = self.buffer();
        let mut lines: Vec<usize> = self.selections().iter().map(|s| buf.char_to_line(s.head)).collect();
        lines.dedup();
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str, at: usize, keys: &str, opts: &TypingOptions) -> (String, usize) {
        let mut e = Editor::from_text(text);
        e.set_cursor(at);
        for c in keys.chars() {
            e.type_char(c, opts);
        }
        (e.text(), e.primary().head)
    }

    #[test]
    fn auto_closes_and_overtypes() {
        let o = TypingOptions::default();
        assert_eq!(typed("", 0, "(", &o), ("()".into(), 1));
        assert_eq!(typed("", 0, "()", &o), ("()".into(), 2), "closer is typed over");
        assert_eq!(typed("f;", 1, "[", &o), ("f[];".into(), 2), "allowed before `;`");
        assert_eq!(typed("ab", 1, "(", &o), ("a(b".into(), 2), "not before a letter");
        assert_eq!(typed("", 0, "\"x\"", &o), ("\"x\"".into(), 3));
        assert_eq!(typed("don", 3, "'", &o), ("don'".into(), 4), "quote after a letter isn't closed");
        let never = TypingOptions { brackets: AutoClose::Never, overtype: false, ..o };
        assert_eq!(typed("", 0, "()", &never), ("()".into(), 2));
        assert_eq!(typed(")", 0, ")", &never), ("))".into(), 1));
        let always = TypingOptions { brackets: AutoClose::Always, ..o };
        assert_eq!(typed("ab", 1, "{", &always), ("a{}b".into(), 2));
        let ws = TypingOptions { brackets: AutoClose::BeforeWhitespace, ..o };
        assert_eq!(typed("a;", 1, "(", &ws), ("a(;".into(), 2));
        assert_eq!(typed("a b", 1, "(", &ws), ("a() b".into(), 2));
    }

    #[test]
    fn auto_close_depends_on_language_and_token() {
        let o = TypingOptions::default();
        let typed_in = |file: &str, text: &str, at: usize, c: char| {
            let mut e = Editor::new(crate::Buffer::from_text(text), Some(file.into()));
            e.set_cursor(at);
            e.type_char(c, &o);
            e.text()
        };
        assert_eq!(typed("\"\"", 1, "{", &o).0, "\"{}\"", "brackets are closed before quotes");
        assert_eq!(typed("\"\"", 1, "'", &o).0, "\"'\"", "quotes don't");
        assert_eq!(typed_in("a.js", "f(\"a b\");", 5, '\''), "f(\"a 'b\");", "not inside a string");
        assert_eq!(typed_in("a.js", "f(\"a \");", 5, '\''), "f(\"a '\");", "end of string content");
        assert_eq!(typed_in("a.js", "x; // a ", 8, '\''), "x; // a '", "' not in comments");
        assert_eq!(typed_in("a.js", "x; // a ", 8, '"'), "x; // a \"\"", "\" still in comments");
        assert_eq!(typed_in("a.js", "f(\"a\", );", 7, '\''), "f(\"a\", '');", "after a string: ordinary code");
        assert_eq!(typed_in("a.js", "f( );", 3, '`'), "f( ``);");
        assert_eq!(typed_in("a.rs", "fn f(x: & ) {}", 9, '\''), "fn f(x: &' ) {}", "Rust lifetime");
        assert_eq!(typed_in("a.rs", "f( );", 3, '"'), "f( \"\");");
    }

    #[test]
    fn surrounds_selection_and_deletes_pairs() {
        let o = TypingOptions::default();
        let mut e = Editor::from_text("ab");
        e.select(0, 2);
        e.type_char('(', &o);
        assert_eq!(e.text(), "(ab)");
        assert_eq!(e.primary().range(), 1..3, "content stays selected");
        e.type_char('x', &o);
        assert_eq!(e.text(), "(x)");

        let mut e = Editor::from_text("");
        e.type_char('{', &o);
        e.backspace_with(&o);
        assert_eq!(e.text(), "", "the empty pair is deleted too");
        e.type_char('{', &o);
        e.backspace_with(&TypingOptions { delete_pair: false, ..o });
        assert_eq!(e.text(), "}");
    }

    #[test]
    fn multi_cursor_auto_close() {
        let mut e = Editor::from_text("a\nb");
        e.set_cursor(1);
        e.add_cursor(3);
        e.type_char('(', &TypingOptions::default());
        assert_eq!(e.text(), "a()\nb()");
        assert_eq!(e.selections().iter().map(|s| s.head).collect::<Vec<_>>(), [2, 6]);
    }

    #[test]
    fn copy_and_cut_whole_lines_without_selection() {
        let mut e = Editor::from_text("one\ntwo\nthree");
        e.set_cursor(5);
        assert_eq!(e.copy_text(true), "two\n");
        assert_eq!(e.copy_text(false), "");
        assert_eq!(e.cut_text(true), "two\n");
        assert_eq!(e.text(), "one\nthree");
        e.move_doc_end(false);
        assert_eq!(e.cut_text(true), "three\n");
        assert_eq!(e.text(), "one");
        e.select(0, 2);
        assert_eq!(e.cut_text(true), "on");
        assert_eq!(e.text(), "e");
    }
}
