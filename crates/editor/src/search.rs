//! VS Code-style search query: plain text or regex, case and whole-word options.
//! Used for find in file (editor) and find in the whole project (crate `project`).

use std::ops::Range;

use regex::{Regex, RegexBuilder};

#[derive(Clone, Debug)]
pub struct Query {
    regex: Regex,
    is_regex: bool,
}

impl Query {
    /// `Err` holds a message for the user if the regex is invalid.
    pub fn new(pattern: &str, case_sensitive: bool, whole_word: bool, is_regex: bool) -> Result<Self, String> {
        let mut source = if is_regex { pattern.to_string() } else { regex::escape(pattern) };
        if whole_word {
            source = format!(r"\b(?:{source})\b");
        }
        let regex = RegexBuilder::new(&source)
            .case_insensitive(!case_sensitive)
            .multi_line(true)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { regex, is_regex })
    }

    /// Byte ranges of all non-empty matches.
    pub fn find<'a>(&'a self, text: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
        self.regex.find_iter(text).map(|m| m.range()).filter(|r| !r.is_empty())
    }

    /// Char ranges of all non-empty matches. Chars are counted along the way (a single pass over the
    /// text), not `byte_to_char` per match: a common query in a 50k-line file yields
    /// hundreds of thousands of matches, and this is recomputed on every keystroke while the find bar is open.
    pub fn find_chars<'a>(&'a self, text: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
        let (mut byte, mut chars) = (0, 0);
        self.find(text).map(move |r| {
            chars += text[byte..r.start].chars().count();
            let start = chars;
            chars += text[r.clone()].chars().count();
            byte = r.end;
            start..chars
        })
    }

    /// Replacement text for one match. Regex mode supports `$1`, `${name}`.
    pub fn replacement(&self, matched: &str, replace: &str) -> String {
        if self.is_regex { self.regex.replace(matched, replace).into_owned() } else { replace.to_string() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(q: &Query, text: &str) -> Vec<Range<usize>> {
        q.find(text).collect()
    }

    #[test]
    fn literal_case_and_whole_word() {
        let text = "Foo foo food a.b";
        assert_eq!(found(&Query::new("foo", false, false, false).unwrap(), text), vec![0..3, 4..7, 8..11]);
        assert_eq!(found(&Query::new("foo", true, false, false).unwrap(), text), vec![4..7, 8..11]);
        assert_eq!(found(&Query::new("foo", false, true, false).unwrap(), text), vec![0..3, 4..7]);
        assert_eq!(found(&Query::new("a.b", false, false, false).unwrap(), "axb a.b"), vec![4..7], "literal dot");
    }

    #[test]
    fn char_ranges_across_multibyte() {
        let q = Query::new("b", true, false, false).unwrap();
        let text = "éb😀bxb";
        assert_eq!(q.find_chars(text).collect::<Vec<_>>(), vec![1..2, 3..4, 5..6]);
        let q = Query::new("😀b", true, false, false).unwrap();
        assert_eq!(q.find_chars(text).collect::<Vec<_>>(), vec![2..4]);
    }

    #[test]
    fn regex_with_captures() {
        let q = Query::new(r"(\w+)=(\d+)", true, false, true).unwrap();
        let text = "x=1 y=22";
        assert_eq!(found(&q, text), vec![0..3, 4..8]);
        assert_eq!(q.replacement("y=22", "$2:$1"), "22:y");
        assert_eq!(Query::new("a", true, false, false).unwrap().replacement("a", "$1"), "$1", "literal is not expanded");
        assert!(Query::new("(", true, false, true).is_err());
    }
}
