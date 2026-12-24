//! The editor's text core: buffer, selections/multi-cursor, undo/redo. Does not depend on the UI.
//! All positions are character offsets (char index) into the rope.
//!
//! One document can be shown by several `Editor`s at once (split pane). Text, undo,
//! path, and saved state are shared; selections belong to each editor and shift
//! when another editor edits. Folds also belong to each editor.

mod buffer;
mod column;
pub mod conflict;
mod fold;
pub mod search;
mod typing;
mod whitespace;
mod wrap;

use std::cell::{Ref, RefCell};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;

pub use buffer::{Buffer, LineEnding};
pub use column::ColumnPoint;
pub use fold::{FoldKind, FoldMap, FoldRegion};
pub use search::Query;
pub use typing::{AutoClose, TypingOptions};
pub use whitespace::{Indentation, SaveOptions, detect_indentation, save_edits};
pub use wrap::{Break, DisplayMap, WrapMap};
use ropey::Rope;
use syntax::Syntax;

/// Files larger than this are not highlighted.
// ponytail: a rough limit because incremental parsing after edits is still synchronous (the first parse goes through
// `parse_job`); raise it if incremental parsing moves to the background too.
const SYNTAX_LIMIT: usize = 8 << 20;
/// Documents this large or larger get their first parse on another thread (`Editor::parse_job`):
/// parsing 256 KB takes ±30 ms, below that it stays synchronous so colors show right away.
pub const BACKGROUND_PARSE_BYTES: usize = 256 << 10;
/// Character limit scanned when looking for a bracket pair without a syntax tree.
const BRACKET_SCAN_LIMIT: usize = 100_000;
const BRACKETS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];
/// Number of old selections remembered for Ctrl+U.
const CURSOR_HISTORY: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
    /// Display column remembered while moving up/down past short lines.
    goal: Option<usize>,
    /// A head exactly at a word wrap break point is drawn at the end of the previous row (after End or
    /// a click to the right of that row's text), not at the start of the next row.
    upstream: bool,
}

impl Selection {
    pub fn cursor(offset: usize) -> Self {
        Self { anchor: offset, head: offset, goal: None, upstream: false }
    }

    pub fn upstream(&self) -> bool {
        self.upstream
    }

    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditKind {
    Typing,
    Other,
}

struct Snapshot {
    rope: Rope,
    selections: Vec<Selection>,
    version: u64,
}

/// State owned by one editor over a document.
struct View {
    id: usize,
    /// Always sorted, non-overlapping, and at least one.
    selections: Vec<Selection>,
    /// Folded char ranges (see `fold`), sorted and non-overlapping.
    folds: Vec<Range<usize>>,
    /// Expand Selection: (selection before, selection after) for each step, so Shrink can
    /// go back. Dropped as soon as the selection changes some other way.
    expand_history: Vec<(Vec<Selection>, Vec<Selection>)>,
    /// Snippet being filled in: Tab/Shift+Tab move between tabstops.
    snippet: Option<Snippet>,
    /// Selections after a Ctrl+D that started from the word at the cursor. While the selection stays the same,
    /// subsequent Ctrl+D/Ctrl+Shift+L search for whole words.
    word_match: Option<Vec<Selection>>,
    /// Selections before each selection change (Ctrl+U), cleared when the text changes.
    cursor_history: Vec<Vec<Selection>>,
    /// Linked editing ranges (opening/closing HTML tags): edits in one range are mirrored to
    /// the others (`mirror_linked`). They shift as the text is edited and are dropped on edits outside them.
    linked: Vec<Range<usize>>,
}

/// Snippet tabstops (in jump order; each tabstop may have several ranges) and the active one.
/// Their ranges shift as the document is edited.
#[derive(Clone, Debug)]
struct Snippet {
    stops: Vec<Vec<Range<usize>>>,
    current: usize,
}

/// Selections for all ranges of one tabstop (several cursors if the tabstop appears repeatedly).
fn stop_selections(stop: &[Range<usize>], len: usize) -> Vec<Selection> {
    let mut out: Vec<Selection> = stop.iter().map(|r| Selection { anchor: r.start.min(len), head: r.end.min(len), goal: None, upstream: false }).collect();
    normalize(&mut out);
    out
}

/// The part shared by all editors over the same file.
struct Document {
    buffer: Buffer,
    path: Option<PathBuf>,
    /// In its own `RefCell` so highlighting (which triggers parsing) can run while
    /// `Editor::buffer()` is borrowed.
    syntax: RefCell<Option<Syntax>>,
    views: Vec<View>,
    next_view: usize,
    undo_stack: Vec<Snapshot>,
    redo_stack: Vec<Snapshot>,
    /// Editor and kind of the last edit, for merging consecutive typing into one undo step.
    last_edit: Option<(usize, EditKind)>,
    version: u64,
    next_version: u64,
    saved_version: u64,
    /// View: Toggle Word Wrap (Alt+Z): overrides `editor.wordWrap` for this document while
    /// it is open, in all its editors (like VS Code, not saved to settings).
    word_wrap: Option<bool>,
    /// Number of a new file without a path ("Untitled-N"), 0 = not numbered yet.
    untitled: usize,
    /// Fold ranges from the language server for a specific text version.
    fold_regions: Option<(u64, Rc<Vec<FoldRegion>>)>,
    /// Indentation fold ranges last computed (per version), the fallback without a server.
    fold_cache: RefCell<Option<(u64, Rc<Vec<FoldRegion>>)>>,
}

impl Document {
    fn view(&self, id: usize) -> &View {
        self.views.iter().find(|v| v.id == id).expect("editor is registered in its document")
    }

    fn view_mut(&mut self, id: usize) -> &mut View {
        self.views.iter_mut().find(|v| v.id == id).expect("editor is registered in its document")
    }

    fn selections(&self, id: usize) -> &[Selection] {
        &self.view(id).selections
    }
}

fn detect_syntax(path: Option<&Path>, buffer: &Buffer) -> Option<Syntax> {
    if buffer.rope.len_bytes() > SYNTAX_LIMIT {
        return None;
    }
    syntax::language_for(path?).map(Syntax::new)
}

/// One view of a document: its own selections, shared text.
pub struct Editor {
    doc: Rc<RefCell<Document>>,
    id: usize,
    /// This editor's word wrap (measured by the UI) and the text version its break points apply to.
    wraps: Option<(u64, Rc<WrapMap>)>,
    /// The last column selection (start, end) and its resulting selections; continued by
    /// Ctrl+Shift+Alt+arrows as long as its selections haven't changed.
    column: Option<(ColumnPoint, ColumnPoint, Vec<Selection>)>,
}

impl Drop for Editor {
    fn drop(&mut self) {
        if let Ok(mut doc) = self.doc.try_borrow_mut() {
            doc.views.retain(|v| v.id != self.id);
        }
    }
}

impl Editor {
    pub fn new(buffer: Buffer, path: Option<PathBuf>) -> Self {
        let doc = Document {
            syntax: RefCell::new(detect_syntax(path.as_deref(), &buffer)),
            buffer,
            path,
            views: vec![View { id: 0, selections: vec![Selection::cursor(0)], folds: Vec::new(), expand_history: Vec::new(), snippet: None, word_match: None, cursor_history: Vec::new(), linked: Vec::new() }],
            next_view: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            last_edit: None,
            version: 0,
            next_version: 1,
            saved_version: 0,
            word_wrap: None,
            untitled: 0,
            fold_regions: None,
            fold_cache: RefCell::new(None),
        };
        Self { doc: Rc::new(RefCell::new(doc)), id: 0, wraps: None, column: None }
    }

    pub fn from_text(text: &str) -> Self {
        Self::new(Buffer::from_text(text), None)
    }

    /// A new editor over the same document (for split), starting from this editor's selections and
    /// folds.
    pub fn new_view(&self) -> Self {
        let mut doc = self.doc.borrow_mut();
        let view = doc.view(self.id);
        let (selections, folds) = (view.selections.clone(), view.folds.clone());
        let id = doc.next_view;
        doc.next_view += 1;
        doc.views.push(View { id, selections, folds, expand_history: Vec::new(), snippet: None, word_match: None, cursor_history: Vec::new(), linked: Vec::new() });
        Self { doc: self.doc.clone(), id, wraps: None, column: None }
    }

    /// Number of editors currently showing this document.
    pub fn view_count(&self) -> usize {
        Rc::strong_count(&self.doc)
    }

    pub fn same_document(&self, other: &Editor) -> bool {
        Rc::ptr_eq(&self.doc, &other.doc)
    }

    pub fn buffer(&self) -> Ref<'_, Buffer> {
        Ref::map(self.doc.borrow(), |d| &d.buffer)
    }

    pub fn text(&self) -> String {
        self.doc.borrow().buffer.rope.to_string()
    }

    pub fn path(&self) -> Option<PathBuf> {
        self.doc.borrow().path.clone()
    }

    /// "Untitled-N" number of a document without a path (0 = no number), the same in all its editors.
    pub fn untitled_number(&self) -> usize {
        self.doc.borrow().untitled
    }

    pub fn set_untitled_number(&mut self, n: usize) {
        self.doc.borrow_mut().untitled = n;
    }

    pub fn selections(&self) -> Vec<Selection> {
        self.doc.borrow().selections(self.id).to_vec()
    }

    /// The selection added/moved last; used for scrolling & the status bar.
    pub fn primary(&self) -> Selection {
        *self.doc.borrow().selections(self.id).last().unwrap()
    }

    pub fn is_dirty(&self) -> bool {
        let doc = self.doc.borrow();
        doc.version != doc.saved_version
    }

    /// The document was just written to `path`. The language is re-detected if the extension changed.
    pub fn mark_saved(&mut self, path: PathBuf) {
        let version = self.doc.borrow().version;
        self.doc.borrow_mut().saved_version = version;
        self.set_path(path);
    }

    /// The document's file was moved (renamed) to `path`; the saved state doesn't change. The language is
    /// re-detected if the extension changed.
    pub fn set_path(&mut self, path: PathBuf) {
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        let language = syntax::language_for(&path).map(|l| l.name);
        if language != doc.syntax.get_mut().as_ref().map(|s| s.language().name) {
            *doc.syntax.get_mut() = detect_syntax(Some(&path), &doc.buffer);
        }
        doc.path = Some(path);
    }

    /// This document's grammar language (`None`: plain text).
    pub fn language(&self) -> Option<&'static syntax::Language> {
        self.doc.borrow().syntax.borrow().as_ref().map(|s| s.language())
    }

    /// TextMate scopes for char range `range` (sorted pieces, char offsets).
    pub fn highlights(&self, range: Range<usize>) -> Vec<(Range<usize>, &'static str)> {
        let doc = self.doc.borrow();
        let mut syntax = doc.syntax.borrow_mut();
        let Some(syntax) = syntax.as_mut() else { return Vec::new() };
        let rope = &doc.buffer.rope;
        let bytes = rope.char_to_byte(range.start)..rope.char_to_byte(range.end);
        syntax
            .highlights(rope, bytes)
            .into_iter()
            .map(|(r, scope)| (rope.byte_to_char(r.start)..rope.byte_to_char(r.end), scope))
            .collect()
    }

    /// Brackets starting in `range` (char offsets) and their level for bracket pair
    /// colorization (`None`: unpaired). Empty without a grammar.
    pub fn bracket_levels(&self, range: Range<usize>) -> Vec<(usize, Option<u32>)> {
        let doc = self.doc.borrow();
        let mut syntax = doc.syntax.borrow_mut();
        let Some(syntax) = syntax.as_mut() else { return Vec::new() };
        let rope = &doc.buffer.rope;
        let bytes = rope.char_to_byte(range.start)..rope.char_to_byte(range.end);
        syntax.bracket_levels(rope, bytes).iter().map(|&(b, level)| (rope.byte_to_char(b), level)).collect()
    }

    /// Symbol definitions from tree-sitter (`tags.scm`), in position order; ranges are char offsets.
    pub fn symbols(&self) -> Vec<syntax::Symbol> {
        self.symbols_job().map_or_else(Vec::new, |job| job())
    }

    /// The first parse of a large document (above `BACKGROUND_PARSE_BYTES`) as a job for
    /// another thread: (text version, job). Until `finish_parse`, highlights/brackets/symbols are empty
    /// without a synchronous parse. `None` for small documents, without a grammar, or already parsed.
    pub fn parse_job(&self) -> Option<(u64, impl FnOnce() -> Option<syntax::Parsed> + Send + use<>)> {
        let doc = self.doc.borrow();
        if doc.buffer.rope.len_bytes() < BACKGROUND_PARSE_BYTES {
            return None;
        }
        let job = doc.syntax.borrow_mut().as_mut()?.parse_job(&doc.buffer.rope)?;
        Some((doc.version, job))
    }

    /// Install the result of `parse_job` for text version `version`; discarded if the text has changed.
    /// `true` if installed (the view needs redrawing).
    pub fn finish_parse(&self, version: u64, parsed: Option<syntax::Parsed>) -> bool {
        let doc = self.doc.borrow();
        let mut syntax = doc.syntax.borrow_mut();
        let Some(syntax) = syntax.as_mut() else { return false };
        match parsed {
            // The text has changed: that edit already cancelled the job (the tree now belongs to the synchronous parse).
            _ if doc.version != version => false,
            Some(parsed) => syntax.finish_parse(parsed),
            // Parse failed: clear the pending state, the next parse is synchronous.
            None => {
                if syntax.is_pending() {
                    syntax.reset();
                }
                false
            }
        }
    }

    /// The document's grammar is being parsed on another thread: highlights and symbols aren't there yet. Caches
    /// keyed by text version include this in their key.
    pub fn parse_pending(&self) -> bool {
        self.doc.borrow().syntax.borrow().as_ref().is_some_and(|s| s.is_pending())
    }

    /// `symbols` as a job for another thread (the `tags.scm` query is expensive on large files);
    /// the result is for the text version at the time the job was created. `None` without a grammar or `tags.scm`.
    pub fn symbols_job(&self) -> Option<impl FnOnce() -> Vec<syntax::Symbol> + Send + use<>> {
        let doc = self.doc.borrow();
        let mut syntax = doc.syntax.borrow_mut();
        let rope = doc.buffer.rope.clone();
        let job = syntax.as_mut()?.symbols_job(&rope)?;
        Some(move || {
            let chars = |r: &Range<usize>| rope.byte_to_char(r.start)..rope.byte_to_char(r.end);
            let mut symbols = job();
            for s in &mut symbols {
                s.range = chars(&s.range);
                s.name_range = chars(&s.name_range);
            }
            symbols
        })
    }

    /// Run `f` with the document and this editor's selections. While `f` runs,
    /// this editor's selection entry in `doc.views` is empty, so loops over "other editors" are safe.
    /// Afterwards folds are tidied (folds that now contain a cursor are opened).
    fn with<R>(&self, f: impl FnOnce(&mut Document, &mut Vec<Selection>) -> R) -> R {
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        let i = doc.views.iter().position(|v| v.id == self.id).expect("editor is registered in its document");
        let mut selections = std::mem::take(&mut doc.views[i].selections);
        let (before, version) = (selections.clone(), doc.version);
        let out = f(doc, &mut selections);
        let view = &mut doc.views[i];
        fold::fix(&doc.buffer, &mut view.folds, &selections);
        // Ctrl+U history: only selection range changes while the text stays the same.
        if doc.version != version {
            view.cursor_history.clear();
        } else if !before.iter().map(Selection::range).eq(selections.iter().map(Selection::range)) {
            if view.cursor_history.len() == CURSOR_HISTORY {
                view.cursor_history.remove(0);
            }
            view.cursor_history.push(before);
        }
        view.selections = selections;
        out
    }

    // ---------- edit ----------

    /// Type `text` at every cursor. A closing bracket typed on a line containing only
    /// whitespace is aligned with its opening line.
    pub fn insert(&mut self, text: &str) {
        let kind = if text.chars().count() == 1 && text != "\n" { EditKind::Typing } else { EditKind::Other };
        let pair = BRACKETS.iter().find(|(_, close)| text.len() == 1 && text.starts_with(*close)).copied();
        self.edit(kind, |buf, s| {
            if let Some((open, close)) = pair
                && s.is_empty()
            {
                let line = buf.char_to_line(s.head);
                let start = buf.line_start(line);
                let blank = s.head > start && buf.rope().slice(start..s.head).chars().all(|c| c == ' ' || c == '\t');
                if let Some(o) = find_open(buf.rope(), s.head, open, close).filter(|_| blank) {
                    let indent = leading_whitespace(buf, buf.char_to_line(o));
                    return (start..s.head, format!("{indent}{text}"));
                }
            }
            (s.range(), text.to_string())
        });
    }

    /// Enter: a new line with the current line's indentation, plus one `unit` after an
    /// opening bracket (or `:` in Python). Between a bracket pair (`{|}`), the closing one
    /// moves down to its own line and the cursor sits on the middle line.
    /// In Markdown, lists and quotes continue (`- `, `2. `, `- [ ] `, `> `); Enter on an empty
    /// item removes its marker.
    pub fn newline(&mut self, unit: &str) {
        let id = self.id;
        let colon = self.language().is_some_and(|l| l.indent_after_colon);
        let markdown = self.language().is_some_and(|l| l.name == "Markdown");
        self.with(|doc, selections| {
            let buf = &doc.buffer;
            let mut back = Vec::with_capacity(selections.len());
            let edits = selections
                .iter()
                .map(|s| {
                    let range = s.range();
                    let (line, col) = buf.offset_to_point(range.start);
                    let before: String = buf.rope().line(line).chars().take(col).collect();
                    match markdown.then(|| markdown_continuation(&before)).flatten() {
                        Some(Some(prefix)) => {
                            back.push(0);
                            return (range, format!("\n{prefix}"));
                        }
                        // Empty item at the end of the line: the list ends, its marker is removed.
                        Some(None) if buf.rope().slice(range.end..).chars().take_while(|c| *c != '\n').all(char::is_whitespace) => {
                            back.push(0);
                            return (buf.line_start(line)..range.end, String::new());
                        }
                        _ => {}
                    }
                    let indent: String = before.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
                    let last = before.trim_end().chars().last();
                    let next = buf.rope().get_char(range.end);
                    let between = BRACKETS.iter().any(|&(o, c)| last == Some(o) && next == Some(c));
                    let opens = BRACKETS.iter().any(|&(o, _)| last == Some(o)) || (colon && last == Some(':'));
                    let (text, b) = if between {
                        (format!("\n{indent}{unit}\n{indent}"), indent.chars().count() + 1)
                    } else if opens {
                        (format!("\n{indent}{unit}"), 0)
                    } else {
                        (format!("\n{indent}"), 0)
                    };
                    back.push(b);
                    (range, text)
                })
                .collect();
            apply(doc, selections, id, EditKind::Other, edits);
            // `apply` puts the cursor at the end of the inserted text; move it back to the middle line.
            if selections.len() == back.len() {
                for (s, b) in selections.iter_mut().zip(back) {
                    *s = Selection::cursor(s.head - b);
                }
            }
        });
    }

    /// Wrap or unwrap Markdown markers (`**` bold, `*` italic, `~~` strikethrough) in each selection.
    /// Text that is already wrapped (markers inside the selection or right outside it) is unwrapped, otherwise
    /// it is wrapped. A cursor without a selection inside a word uses that word; outside a word it inserts
    /// an empty pair, or removes it if the cursor is right in the middle of an empty pair.
    pub fn toggle_markdown(&mut self, marker: &str) {
        let id = self.id;
        let m = marker.chars().count();
        self.with(|doc, selections| {
            let buf = &doc.buffer;
            let text = |r: Range<usize>| buf.slice(r.start, r.end);
            let around = |r: &Range<usize>| r.start >= m && r.end + m <= buf.len_chars() && text(r.start - m..r.start) == marker && text(r.end..r.end + m) == marker;
            // (edit range, replacement, new selection relative to the edit start)
            let plans: Vec<(Range<usize>, String, Range<usize>)> = selections
                .iter()
                .map(|s| {
                    let head = s.head;
                    let word = word_at(buf.rope(), head).filter(|w| s.is_empty() && w.start < head && head < w.end);
                    let Some(r) = (if s.is_empty() { word } else { Some(s.range()) }) else {
                        let empty = head..head;
                        return match around(&empty) {
                            true => (head - m..head + m, String::new(), 0..0),
                            false => (empty, format!("{marker}{marker}"), m..m),
                        };
                    };
                    // A cursor inside a word stays in place; a selection still selects its text.
                    let keep = |start: usize, shift: usize| match s.is_empty() {
                        true => head - start + shift..head - start + shift,
                        false => shift..shift + r.len(),
                    };
                    let inner = text(r.clone());
                    let len = inner.chars().count();
                    if len >= 2 * m && inner.starts_with(marker) && inner.ends_with(marker) {
                        let unwrapped: String = inner.chars().skip(m).take(len - 2 * m).collect();
                        (r.clone(), unwrapped, 0..len - 2 * m)
                    } else if around(&r) {
                        (r.start - m..r.end + m, inner, keep(r.start, 0))
                    } else {
                        (r.clone(), format!("{marker}{inner}{marker}"), keep(r.start, m))
                    }
                })
                .collect();
            let edits = plans.iter().map(|(r, t, _)| (r.clone(), t.clone())).collect();
            apply(doc, selections, id, EditKind::Other, edits);
            // `apply` puts the cursor at the end of each replacement.
            if selections.len() == plans.len() {
                for (s, (_, t, sel)) in selections.iter_mut().zip(&plans) {
                    let start = s.head - t.chars().count();
                    *s = Selection { anchor: start + sel.start, head: start + sel.end, goal: None, upstream: false };
                }
            }
        });
    }

    /// Comment markers at `offset`: the embedded language there if any, otherwise the file language
    /// (also for files whose grammar isn't loaded, by its name).
    /// Name of the innermost language (including embedded languages, e.g. CSS in `<style>`) at `offset`.
    pub fn language_at(&self, offset: usize) -> &'static str {
        let doc = self.doc.borrow();
        let rope = &doc.buffer.rope;
        match doc.syntax.borrow_mut().as_mut() {
            Some(syntax) => syntax.language_at(rope, rope.char_to_byte(offset.min(rope.len_chars()))),
            None => doc.path.as_deref().map_or("Plain Text", syntax::language_name),
        }
    }

    fn comments_at(&self, offset: usize) -> Option<syntax::Comments> {
        let doc = self.doc.borrow();
        let rope = &doc.buffer.rope;
        match doc.syntax.borrow_mut().as_mut() {
            Some(syntax) => syntax.comments_at(rope, rope.char_to_byte(offset)),
            None => syntax::comments(syntax::language_name(doc.path.as_deref()?)),
        }
    }

    /// Toggle Line Comment (Ctrl+/) on the lines touched by each selection, with the comment marker of
    /// the language at the start of the line (including embedded languages). If all non-empty lines are already
    /// commented, the markers are removed; otherwise they are inserted at the smallest indentation. Languages without
    /// line comments (CSS, HTML) wrap those lines in a block comment.
    pub fn toggle_line_comment(&mut self) {
        let buf = self.buffer().clone();
        // Line groups per selection (inclusive); selections whose lines overlap are merged.
        let mut groups: Vec<(usize, usize)> = Vec::new();
        for s in self.selections() {
            let r = s.range();
            let (first, mut last) = (buf.char_to_line(r.start), buf.char_to_line(r.end));
            // A selection ending at column 0 doesn't touch that line.
            if last > first && buf.line_start(last) == r.end {
                last -= 1;
            }
            match groups.last_mut() {
                Some(g) if first <= g.1 => g.1 = g.1.max(last),
                _ => groups.push((first, last)),
            }
        }
        let indent = |l: usize| buf.line(l).chars().take_while(|c| *c == ' ' || *c == '\t').count();
        let blank = |l: usize| buf.line(l).trim().is_empty();
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        for (first, last) in groups {
            let filled: Vec<usize> = (first..=last).filter(|&l| !blank(l)).collect();
            let at = filled.first().map_or(buf.line_start(first), |&l| buf.line_start(l) + indent(l));
            let Some(comments) = self.comments_at(at) else { continue };
            match (comments.line, comments.block) {
                (Some(token), _) => {
                    // All lines empty (cursor on an empty line): the marker is still inserted.
                    let lines = if filled.is_empty() { (first..=last).collect() } else { filled };
                    let commented = lines.iter().all(|&l| buf.line(l).trim_start().starts_with(token));
                    let column = lines.iter().map(|&l| indent(l)).min().unwrap_or(0);
                    for l in lines {
                        let start = buf.line_start(l) + indent(l);
                        if commented {
                            let n = token.chars().count();
                            let space = buf.rope().get_char(start + n) == Some(' ');
                            edits.push((start..start + n + space as usize, String::new()));
                        } else {
                            let at = buf.line_start(l) + column;
                            edits.push((at..at, format!("{token} ")));
                        }
                    }
                }
                (None, Some((open, close))) => {
                    let (Some(&top), Some(&bottom)) = (filled.first(), filled.last()) else { continue };
                    let start = buf.line_start(top) + indent(top);
                    let end = buf.line_start(bottom) + buf.line(bottom).trim_end().chars().count();
                    let text = buf.slice(start, end);
                    let (o, c) = (open.chars().count(), close.chars().count());
                    if text.chars().count() >= o + c && text.starts_with(open) && text.ends_with(close) {
                        // Spaces inside the markers are removed too (`<!-- a -->` → `a`).
                        let inner = start + o..end - c;
                        let space_after = !inner.is_empty() && buf.rope().char(inner.start) == ' ';
                        let space_before = inner.len() > space_after as usize && buf.rope().char(inner.end - 1) == ' ';
                        edits.push((start..inner.start + space_after as usize, String::new()));
                        edits.push((inner.end - space_before as usize..end, String::new()));
                    } else {
                        edits.push((start..start, format!("{open} ")));
                        edits.push((end..end, format!(" {close}")));
                    }
                }
                (None, None) => {}
            }
        }
        if !edits.is_empty() {
            self.apply_edits(edits);
        }
    }

    pub fn backspace(&mut self) {
        self.edit(EditKind::Other, |_, s| {
            if s.is_empty() { (s.head.saturating_sub(1)..s.head, String::new()) } else { (s.range(), String::new()) }
        });
    }

    pub fn delete(&mut self) {
        self.edit(EditKind::Other, |buf, s| {
            if s.is_empty() {
                (s.head..(s.head + 1).min(buf.len_chars()), String::new())
            } else {
                (s.range(), String::new())
            }
        });
    }

    pub fn delete_word_left(&mut self) {
        self.edit(EditKind::Other, |buf, s| {
            if s.is_empty() { (word_left(buf, s.head)..s.head, String::new()) } else { (s.range(), String::new()) }
        });
    }

    /// Ctrl+Delete: delete to the end of the word right of the cursor.
    pub fn delete_word_right(&mut self) {
        self.edit(EditKind::Other, |buf, s| {
            if s.is_empty() { (s.head..word_right(buf, s.head), String::new()) } else { (s.range(), String::new()) }
        });
    }

    /// Cmd+Backspace: delete to the start of the line; at the start, the line break before it.
    pub fn delete_all_left(&mut self) {
        self.edit(EditKind::Other, |buf, s| {
            let start = buf.line_start(buf.offset_to_point(s.head).0);
            let from = if s.head == start { start.saturating_sub(1) } else { start };
            if s.is_empty() { (from..s.head, String::new()) } else { (s.range(), String::new()) }
        });
    }

    /// Ctrl+K on macOS: delete to the end of the line; at the end, the line break after it.
    pub fn delete_all_right(&mut self) {
        self.edit(EditKind::Other, |buf, s| {
            let line = buf.offset_to_point(s.head).0;
            let end = buf.line_start(line) + buf.line_len(line);
            let to = if s.head == end { (end + 1).min(buf.len_chars()) } else { end };
            if s.is_empty() { (s.head..to, String::new()) } else { (s.range(), String::new()) }
        });
    }

    /// Text of all non-empty selections, joined per line (for copy).
    pub fn selected_text(&self) -> String {
        let doc = self.doc.borrow();
        doc.selections(self.id)
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| doc.buffer.slice(s.range().start, s.range().end))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn cut(&mut self) -> String {
        let text = self.selected_text();
        self.edit(EditKind::Other, |_, s| (s.range(), String::new()));
        text
    }

    /// Replace `range` with `text` for every selection.
    fn edit(&mut self, kind: EditKind, f: impl Fn(&Buffer, &Selection) -> (Range<usize>, String)) {
        let id = self.id;
        self.with(|doc, selections| {
            let edits = selections.iter().map(|s| f(&doc.buffer, s)).collect();
            apply(doc, selections, id, kind, edits);
        });
    }

    /// Apply several replacements (sorted, non-overlapping ranges) as one
    /// undo step. Cursors end at the end of each replacement text.
    pub fn replace_ranges(&mut self, edits: Vec<(Range<usize>, String)>) {
        let id = self.id;
        self.with(|doc, selections| apply(doc, selections, id, EditKind::Other, edits));
    }

    /// Apply external edits (format, rename, auto-import) as one undo step; selections
    /// stay in place (shifting along). Ranges are in the old text, may be unsorted; overlapping
    /// ones are trimmed. Returns the new range of each edit, in input order.
    pub fn apply_edits(&mut self, edits: Vec<(Range<usize>, String)>) -> Vec<Range<usize>> {
        let mut order: Vec<usize> = (0..edits.len()).collect();
        order.sort_by_key(|&i| (edits[i].0.start, edits[i].0.end));
        let len = self.buffer().len_chars();
        let sorted: Vec<_> = order.iter().map(|&i| (edits[i].0.start.min(len)..edits[i].0.end.min(len), edits[i].1.clone())).collect();
        let id = self.id;
        let mut out = vec![0..0; edits.len()];
        self.with(|doc, selections| {
            // Cloned, not taken: `apply` stores these selections in the undo snapshot.
            let before = selections.clone();
            let mut applied = Vec::with_capacity(sorted.len());
            let (mut delta, mut prev_end) = (0isize, 0);
            for (&i, (range, text)) in order.iter().zip(&sorted) {
                // Same as the trimming in `apply`.
                let range = range.start.max(prev_end)..range.end.max(prev_end);
                prev_end = range.end;
                let n = text.chars().count();
                let start = (range.start as isize + delta) as usize;
                out[i] = start..start + n;
                delta += n as isize - range.len() as isize;
                applied.push((range, n));
            }
            apply(doc, selections, id, EditKind::Other, sorted);
            *selections = before
                .iter()
                .map(|s| Selection { anchor: map_offset(s.anchor, &applied), head: map_offset(s.head, &applied), goal: None, upstream: false })
                .collect();
            normalize(selections);
        });
        out
    }

    /// Alt+↑/↓: move the lines touched by the selections one line up (`up`) or down;
    /// selections follow. A block already at the document edge doesn't move.
    // ponytail: indentation isn't adjusted to the new place and folds aren't skipped as
    // one unit (VS Code does both); add if it gets annoying.
    pub fn move_lines(&mut self, up: bool) {
        let buf = self.buffer().clone();
        let current = self.selections();
        let last_line = buf.len_lines() - 1;
        let end_of = |l: usize| buf.line_start(l) + buf.line_len(l);
        let (mut edits, mut shifts) = (Vec::new(), Vec::new());
        for (first, last) in line_blocks(&buf, &current) {
            let block = buf.slice(buf.line_start(first), end_of(last));
            // The replaced range length stays the same: selections outside the block don't shift.
            let (range, text, shift) = match up {
                true if first > 0 => {
                    let other = buf.line(first - 1);
                    (buf.line_start(first - 1)..end_of(last), format!("{block}\n{other}"), -(other.chars().count() as isize + 1))
                }
                false if last < last_line => {
                    let other = buf.line(last + 1);
                    (buf.line_start(first)..end_of(last + 1), format!("{other}\n{block}"), other.chars().count() as isize + 1)
                }
                _ => continue,
            };
            edits.push((range, text));
            shifts.push((buf.line_start(first)..end_of(last), shift));
        }
        let selections = current
            .iter()
            .map(|s| {
                let start = s.range().start;
                let shift = shifts.iter().find(|(r, _)| r.start <= start && start <= r.end).map_or(0, |(_, d)| *d);
                let at = |o: usize| (o as isize + shift) as usize;
                Selection { anchor: at(s.anchor), head: at(s.head), goal: None, upstream: false }
            })
            .collect();
        self.edit_and_select(edits, selections);
    }

    /// Shift+Alt+↑/↓: copy the lines touched by the selections above (`up`) or below them. Selections
    /// stay on the upper copy (↑) or move to the lower copy (↓), like VS Code.
    pub fn copy_lines(&mut self, up: bool) {
        let buf = self.buffer().clone();
        let current = self.selections();
        let (mut edits, mut shifts) = (Vec::new(), Vec::new());
        let mut inserted = 0isize;
        for (first, last) in line_blocks(&buf, &current) {
            let (start, end) = (buf.line_start(first), buf.line_start(last) + buf.line_len(last));
            let block = buf.slice(start, end);
            let n = block.chars().count() as isize + 1;
            edits.push(match up {
                true => (start..start, format!("{block}\n")),
                false => (end..end, format!("\n{block}")),
            });
            shifts.push((start..end, inserted + if up { 0 } else { n }));
            inserted += n;
        }
        let selections = current
            .iter()
            .map(|s| {
                let shift = shifts.iter().rev().find(|(r, _)| r.start <= s.range().start).map_or(0, |(_, d)| *d);
                let at = |o: usize| (o as isize + shift) as usize;
                Selection { anchor: at(s.anchor), head: at(s.head), goal: None, upstream: false }
            })
            .collect();
        self.edit_and_select(edits, selections);
    }

    /// Ctrl+Shift+K: delete the lines touched by the selections. The cursor moves to the replacing line
    /// (the next line, or the previous one at the end of the document) at the same column, clamped.
    pub fn delete_lines(&mut self) {
        let buf = self.buffer().clone();
        let current = self.selections();
        let blocks = line_blocks(&buf, &current);
        let last_line = buf.len_lines() - 1;
        let end_of = |l: usize| buf.line_start(l) + buf.line_len(l);
        let (mut edits, mut landing) = (Vec::new(), Vec::new());
        // Number of chars already deleted by earlier blocks (all of them before this block).
        let mut removed = 0;
        for &(first, last) in &blocks {
            // (deleted range, start of the replacing line in the new text, its length)
            let (range, start, len) = if last < last_line {
                let range = buf.line_start(first)..buf.line_start(last + 1);
                (range.clone(), range.start - removed, buf.line_len(last + 1))
            } else if first > 0 {
                (end_of(first - 1)..end_of(last), buf.line_start(first - 1) - removed, buf.line_len(first - 1))
            } else {
                (0..buf.len_chars(), 0, 0)
            };
            removed += range.len();
            edits.push((range, String::new()));
            landing.push((start, len));
        }
        let selections = current
            .iter()
            .map(|s| {
                let line = buf.char_to_line(s.range().start);
                let i = blocks.iter().position(|b| b.0 <= line && line <= b.1).unwrap_or(0);
                let (start, len) = landing[i];
                Selection::cursor(start + buf.offset_to_point(s.head).1.min(len))
            })
            .collect();
        self.edit_and_select(edits, selections);
    }

    /// Ctrl+Enter: a new line below each cursor's line, like End then Enter (indentation follows
    /// the Enter rules).
    pub fn insert_line_after(&mut self, unit: &str) {
        self.with(|doc, selections| {
            let buf = &doc.buffer;
            for s in selections.iter_mut() {
                let line = buf.char_to_line(s.range().end);
                *s = Selection::cursor(buf.line_start(line) + buf.line_len(line));
            }
            normalize(selections);
        });
        self.newline(unit);
    }

    /// Ctrl+Shift+Enter: a new line above each cursor's line, with that line's indentation.
    pub fn insert_line_before(&mut self) {
        let buf = self.buffer().clone();
        let mut lines: Vec<usize> = self.selections().iter().map(|s| buf.char_to_line(s.range().start)).collect();
        lines.dedup();
        let (mut edits, mut selections, mut inserted) = (Vec::new(), Vec::new(), 0);
        for l in lines {
            let indent = leading_whitespace(&buf, l);
            let (start, n) = (buf.line_start(l), indent.chars().count());
            selections.push(Selection::cursor(start + inserted + n));
            inserted += n + 1;
            edits.push((start..start, format!("{indent}\n")));
        }
        self.edit_and_select(edits, selections);
    }

    /// Ctrl+] (and Tab with a multi-line selection): insert `unit` at the start of every line touched by
    /// the selections. Empty lines in a multi-line block are skipped, like VS Code.
    pub fn indent_lines(&mut self, unit: &str) {
        let buf = self.buffer().clone();
        let current = self.selections();
        let mut starts = Vec::new();
        for (first, last) in line_blocks(&buf, &current) {
            starts.extend((first..=last).filter(|&l| first == last || buf.line_len(l) > 0).map(|l| buf.line_start(l)));
        }
        let n = unit.chars().count();
        // Positions exactly at the line start shift too, except a non-empty selection start (whole lines stay
        // selected together with their new indentation).
        let at = |o: usize, keep: bool| o + n * starts.iter().filter(|&&p| p < o || (p == o && !keep)).count();
        let selections = current
            .iter()
            .map(|s| {
                let r = s.range();
                with_direction(s, at(r.start, !s.is_empty()), at(r.end, false))
            })
            .collect();
        let edits = starts.into_iter().map(|p| (p..p, unit.to_string())).collect();
        self.edit_and_select(edits, selections);
    }

    /// Shift+Alt+A: wrap each selection in the block comment of the language at its position (`/* */`,
    /// `<!-- -->`), or unwrap if the markers are at the selection ends or right outside them.
    /// A cursor without a selection inserts an empty comment with the cursor in the middle.
    pub fn toggle_block_comment(&mut self) {
        let buf = self.buffer().clone();
        let len = buf.len_chars();
        let (mut edits, mut selections) = (Vec::new(), Vec::new());
        let mut delta = 0isize;
        for s in self.selections() {
            let r = s.range();
            let shift = |o: usize| (o as isize + delta) as usize;
            let Some((open, close)) = self.comments_at(r.start).and_then(|c| c.block) else {
                selections.push(with_direction(&s, shift(r.start), shift(r.end)));
                continue;
            };
            let text = buf.slice(r.start, r.end);
            let (o, c, n) = (open.chars().count(), close.chars().count(), r.len());
            // Markers outside the selection, with their spaces if any.
            let before = [format!("{open} "), open.to_string()].into_iter().find(|p| p.chars().count() <= r.start && buf.slice(r.start - p.chars().count(), r.start) == *p).map(|p| p.chars().count());
            let after = [format!(" {close}"), close.to_string()].into_iter().find(|p| r.end + p.chars().count() <= len && buf.slice(r.end, r.end + p.chars().count()) == *p).map(|p| p.chars().count());
            if n >= o + c && text.starts_with(open) && text.ends_with(close) {
                let rope = buf.rope();
                let space_after = n > o + c && rope.char(r.start + o) == ' ';
                let space_before = n > o + c + space_after as usize && rope.char(r.end - c - 1) == ' ';
                let (front, back) = (o + space_after as usize, c + space_before as usize);
                edits.push((r.start..r.start + front, String::new()));
                edits.push((r.end - back..r.end, String::new()));
                selections.push(with_direction(&s, shift(r.start), shift(r.end) - front - back));
                delta -= (front + back) as isize;
            } else if let (Some(front), Some(back)) = (before, after) {
                edits.push((r.start - front..r.start, String::new()));
                edits.push((r.end..r.end + back, String::new()));
                selections.push(with_direction(&s, shift(r.start) - front, shift(r.end) - front));
                delta -= (front + back) as isize;
            } else {
                edits.push((r.start..r.start, format!("{open} ")));
                edits.push((r.end..r.end, format!(" {close}")));
                selections.push(with_direction(&s, shift(r.start) + o + 1, shift(r.end) + o + 1));
                delta += (o + c + 2) as isize;
            }
        }
        self.edit_and_select(edits, selections);
    }

    /// Transform to Uppercase/Lowercase/Title Case: replace each selection's text (the word at the cursor if
    /// the selection is empty) with `f(text)`. Selections still select the result, cursors stay in their column.
    pub fn transform(&mut self, f: impl Fn(&str) -> String) {
        let buf = self.buffer().clone();
        let current = self.selections();
        let mut ranges: Vec<Range<usize>> = current.iter().filter_map(|s| if s.is_empty() { word_at(buf.rope(), s.head) } else { Some(s.range()) }).collect();
        // Two cursors in the same word, or a cursor in a word that is also selected.
        ranges.dedup_by(|a, b| a.start < b.end || a == b);
        let edits: Vec<_> = ranges.into_iter().map(|r| (r.clone(), f(&buf.slice(r.start, r.end)))).collect();
        let applied: Vec<_> = edits.iter().map(|(r, t)| (r.clone(), t.chars().count())).collect();
        let selections = current.iter().map(|s| Selection { anchor: map_inside(s.anchor, &applied), head: map_inside(s.head, &applied), goal: None, upstream: false }).collect();
        self.edit_and_select(edits, selections);
    }

    /// Sort Lines Ascending/Descending: sort the lines of each selection block (the whole document if
    /// there is only one cursor without a selection; the last empty line is excluded).
    // ponytail: raw char order; VS Code uses Intl.Collator (locale-aware, numbers inside
    // text sorted as numbers). Use a collator if someone needs it.
    pub fn sort_lines(&mut self, descending: bool) {
        let buf = self.buffer().clone();
        let current = self.selections();
        let blocks = match current.as_slice() {
            [s] if s.is_empty() => {
                let last = buf.len_lines() - 1;
                vec![(0, if last > 0 && buf.line_len(last) == 0 { last - 1 } else { last })]
            }
            _ => line_blocks(&buf, &current),
        };
        let edits = blocks
            .into_iter()
            .filter(|(first, last)| first < last)
            .map(|(first, last)| {
                let mut lines: Vec<String> = (first..=last).map(|l| buf.line(l)).collect();
                lines.sort();
                if descending {
                    lines.reverse();
                }
                (buf.line_start(first)..buf.line_start(last) + buf.line_len(last), lines.join("\n"))
            })
            .collect();
        // Each block's length stays the same, so the selection offsets still apply.
        self.edit_and_select(edits, current);
    }

    /// Line blocks for Reverse Lines / Delete Duplicate Lines: the whole document (without the last empty
    /// line) if there is only one selection on one line, otherwise the lines touched by the selections.
    fn line_op_blocks(buf: &Buffer, current: &[Selection]) -> (bool, Vec<(usize, usize)>) {
        match current {
            [s] if buf.char_to_line(s.anchor) == buf.char_to_line(s.head) => {
                let last = buf.len_lines() - 1;
                (true, vec![(0, if last > 0 && buf.line_len(last) == 0 { last - 1 } else { last })])
            }
            _ => (false, line_blocks(buf, current)),
        }
    }

    /// Reverse Lines: reverse the line order of each block (see `line_op_blocks`).
    pub fn reverse_lines(&mut self) {
        let buf = self.buffer().clone();
        let current = self.selections();
        let edits = Self::line_op_blocks(&buf, &current)
            .1
            .into_iter()
            .filter(|(first, last)| first < last)
            .map(|(first, last)| {
                let lines: Vec<String> = (first..=last).rev().map(|l| buf.line(l)).collect();
                (buf.line_start(first)..buf.line_start(last) + buf.line_len(last), lines.join("\n"))
            })
            .collect();
        // Each block's length stays the same, so the selection offsets still apply.
        self.edit_and_select(edits, current);
    }

    /// Delete Duplicate Lines: remove lines identical to an earlier line in the same
    /// block (the first occurrence is kept). Selection blocks are selected whole afterwards, like VS Code.
    pub fn delete_duplicate_lines(&mut self) {
        let buf = self.buffer().clone();
        let current = self.selections();
        let (whole, blocks) = Self::line_op_blocks(&buf, &current);
        let (mut edits, mut selections, mut removed) = (Vec::new(), Vec::new(), 0);
        for (first, last) in blocks {
            let range = buf.line_start(first)..buf.line_start(last) + buf.line_len(last);
            let mut seen = std::collections::HashSet::new();
            let lines: Vec<String> = (first..=last).map(|l| buf.line(l)).filter(|l| seen.insert(l.clone())).collect();
            let text = lines.join("\n");
            let n = text.chars().count();
            let start = range.start - removed;
            selections.push(Selection { anchor: start, head: start + n, goal: None, upstream: false });
            if n != range.len() {
                removed += range.len() - n;
                edits.push((range, text));
            }
        }
        if whole {
            selections = vec![Selection::cursor(current[0].head.min(buf.len_chars() - removed))];
        }
        self.edit_and_select(edits, selections);
    }

    /// Duplicate Selection: each selection's text is copied right after it and the copy is selected.
    /// No selection at all = Copy Line Down.
    // ponytail: empty cursors among non-empty selections don't copy their line (VS Code does);
    // add if someone uses that mix.
    pub fn duplicate_selection(&mut self) {
        let current = self.selections();
        if current.iter().all(Selection::is_empty) {
            return self.copy_lines(false);
        }
        let buf = self.buffer().clone();
        let (mut edits, mut selections, mut delta) = (Vec::new(), Vec::new(), 0);
        for s in &current {
            let r = s.range();
            if s.is_empty() {
                selections.push(Selection::cursor(s.head + delta));
                continue;
            }
            let text = buf.slice(r.start, r.end);
            let n = text.chars().count();
            selections.push(Selection { anchor: r.end + delta, head: r.end + delta + n, goal: None, upstream: false });
            edits.push((r.end..r.end, text));
            delta += n;
        }
        self.edit_and_select(edits, selections);
    }

    /// Join Lines: join the lines touched by each selection (a single-line selection: with the next
    /// line) with one space; trailing whitespace and the joined lines' indentation are removed.
    pub fn join_lines(&mut self) {
        let buf = self.buffer().clone();
        let last_line = buf.len_lines() - 1;
        let mut edits = Vec::new();
        for (first, last) in line_blocks(&buf, &self.selections()) {
            let last = if first == last { last + 1 } else { last };
            for l in first + 1..=last.min(last_line) {
                let prev = buf.line(l - 1);
                let kept = prev.trim_end().chars().count();
                let next = buf.line(l);
                let indent = next.chars().count() - next.trim_start().chars().count();
                let space = if kept == 0 || next.trim().is_empty() { "" } else { " " };
                edits.push((buf.line_start(l - 1) + kept..buf.line_start(l) + indent, space.to_string()));
            }
        }
        if !edits.is_empty() {
            self.apply_edits(edits);
        }
    }

    /// Apply `edits` (sorted, non-overlapping) as one undo step, then use
    /// `selections` (positions in the new text).
    fn edit_and_select(&mut self, edits: Vec<(Range<usize>, String)>, selections: Vec<Selection>) {
        if edits.is_empty() {
            return;
        }
        let id = self.id;
        self.with(|doc, current| {
            apply(doc, current, id, EditKind::Other, edits);
            *current = selections;
            normalize(current);
        });
    }

    // ---------- find & replace ----------

    /// Char ranges of all matches of `query` in the document.
    // ponytail: copies the whole rope into a String per search (O(n), ±1 ms per 2.5 MB); search per
    // chunk if very large files feel slow.
    pub fn find_all(&self, query: &Query) -> Vec<Range<usize>> {
        let text = self.doc.borrow().buffer.rope.to_string();
        query.find_chars(&text).collect()
    }

    /// Replace all matches in one undo step; returns their count.
    pub fn replace_all(&mut self, query: &Query, replace: &str) -> usize {
        let edits: Vec<_> = {
            let doc = self.doc.borrow();
            self.find_all(query)
                .into_iter()
                .map(|r| {
                    let matched = doc.buffer.slice(r.start, r.end);
                    (r, query.replacement(&matched, replace))
                })
                .collect()
        };
        let n = edits.len();
        if n > 0 {
            self.replace_ranges(edits);
        }
        n
    }

    /// File contents changed on disk: replace the whole text (undoable) and mark it saved.
    pub fn reload(&mut self, text: &str) {
        let id = self.id;
        self.with(|doc, selections| {
            let buffer = Buffer::from_text(text);
            if buffer.rope != doc.buffer.rope {
                // The cursor stays at its position (clamped), not moved to the end of the replacement text.
                let before: Vec<usize> = selections.iter().map(|s| s.head).collect();
                let len = doc.buffer.len_chars();
                // Only the changed range: incremental parsing and other editors' selections shift
                // along, instead of the whole file being replaced.
                let (old, new) = buffer.changed_range(&doc.buffer).unwrap_or((0..len, 0..buffer.len_chars()));
                apply(doc, selections, id, EditKind::Other, vec![(old, buffer.slice(new.start, new.end))]);
                let len = buffer.len_chars();
                *selections = before.into_iter().map(|head| Selection::cursor(head.min(len))).collect();
                normalize(selections);
            }
            // The file format follows the new disk contents, so the next save doesn't revert it.
            doc.buffer.line_ending = buffer.line_ending;
            doc.buffer.bom = buffer.bom;
            doc.saved_version = doc.version;
        });
    }

    /// Change the line ending used by `Buffer::to_text` (when saving).
    pub fn set_line_ending(&self, ending: LineEnding) {
        self.doc.borrow_mut().buffer.line_ending = ending;
    }

    /// Changes every time the document contents change (including undo/redo); same text for the
    /// same version, so it is safe to use as a cache key.
    pub fn version(&self) -> u64 {
        self.doc.borrow().version
    }

    // ---------- undo ----------

    // ponytail: undo stores whole rope snapshots without a count limit; cheap thanks to
    // structural sharing, switch to an operation log if memory becomes a problem.
    pub fn undo(&mut self) {
        self.with(|doc, selections| {
            if let Some(s) = doc.undo_stack.pop() {
                let current = snapshot(doc, selections);
                doc.redo_stack.push(current);
                restore(doc, selections, s);
            }
        });
    }

    pub fn redo(&mut self) {
        self.with(|doc, selections| {
            if let Some(s) = doc.redo_stack.pop() {
                let current = snapshot(doc, selections);
                doc.undo_stack.push(current);
                restore(doc, selections, s);
            }
        });
    }

    // ---------- bracket ----------

    /// The bracket pair next to the primary cursor (left first, then right): char offsets of
    /// the opening and closing bracket. With a grammar, brackets inside strings/comments are ignored.
    pub fn bracket_pair(&self) -> Option<(usize, usize)> {
        let doc = self.doc.borrow();
        let head = doc.selections(self.id).last()?.head;
        let rope = &doc.buffer.rope;
        let mut syntax = doc.syntax.borrow_mut();
        [head.checked_sub(1), Some(head)].into_iter().flatten().find_map(|pos| {
            let c = rope.get_char(pos)?;
            if !BRACKETS.iter().any(|&(o, cl)| c == o || c == cl) {
                return None;
            }
            match syntax.as_mut() {
                Some(s) => {
                    let (open, close) = s.bracket_pair(rope, rope.char_to_byte(pos))?;
                    Some((rope.byte_to_char(open), rope.byte_to_char(close)))
                }
                None => scan_bracket(rope, pos),
            }
        })
    }

    /// Ctrl+Shift+\: jump to the bracket pair near the cursor.
    pub fn jump_to_bracket(&mut self) {
        let Some((open, close)) = self.bracket_pair() else { return };
        let head = self.primary().head;
        self.set_cursor(if head == open || head == open + 1 { close } else { open });
    }

    // ---------- folding ----------

    pub fn fold_map(&self) -> FoldMap {
        let doc = self.doc.borrow();
        let buf = &doc.buffer;
        FoldMap::new(doc.view(self.id).folds.iter().map(|f| (buf.char_to_line(f.start), buf.char_to_line(f.end))).collect())
    }

    // ---------- word wrap ----------

    /// This editor's word wrap break points for the current text (from the UI, which measures fonts).
    /// Used for cursor movement per display row until the text changes.
    pub fn set_wrap_map(&mut self, map: Rc<WrapMap>) {
        self.wraps = Some((self.version(), map));
    }

    /// This editor's display rows: folds plus word wrap. Break points computed for another text
    /// version are ignored (lines treated as unwrapped until the UI measures again).
    pub fn display_map(&self) -> DisplayMap {
        let version = self.version();
        let wraps = self.wraps.as_ref().filter(|(v, _)| *v == version).map(|(_, m)| m.clone()).unwrap_or_default();
        DisplayMap { folds: self.fold_map(), wraps }
    }

    /// Word wrap forced by View: Toggle Word Wrap for this document (`None` = follow settings).
    pub fn word_wrap_override(&self) -> Option<bool> {
        self.doc.borrow().word_wrap
    }

    pub fn set_word_wrap_override(&mut self, wrap: Option<bool>) {
        self.doc.borrow_mut().word_wrap = wrap;
    }

    /// A primary selection head exactly at a wrap break point is drawn at the end of the previous row
    /// (a click right of that row's text). Ignored if the head isn't a break point.
    pub fn set_upstream(&mut self, upstream: bool) {
        self.with(|_, selections| selections.last_mut().unwrap().upstream = upstream);
    }

    /// Linked editing ranges from the language server for text version `version`; used if
    /// the version is still the same and the primary cursor is in one of them, otherwise the old ranges are dropped.
    pub fn set_linked_ranges(&mut self, version: u64, ranges: Vec<Range<usize>>) {
        let head = self.primary().head;
        let id = self.id;
        let mut doc = self.doc.borrow_mut();
        let valid = doc.version == version && ranges.len() > 1 && ranges.iter().any(|r| r.start <= head && head <= r.end);
        doc.view_mut(id).linked = if valid { ranges } else { Vec::new() };
    }

    /// Active linked editing ranges (empty if none).
    pub fn linked_ranges(&self) -> Vec<Range<usize>> {
        self.doc.borrow().view(self.id).linked.clone()
    }

    /// Fold ranges from the language server for text version `version` (empty ranges and
    /// duplicate headers dropped). Other versions use the indentation fallback until a new list arrives.
    pub fn set_fold_regions(&mut self, version: u64, mut regions: Vec<FoldRegion>) {
        fold::sort_regions(&mut regions);
        self.doc.borrow_mut().fold_regions = Some((version, Rc::new(regions)));
    }

    /// Foldable ranges for the current text, sorted by header (outer first).
    pub fn fold_regions(&self) -> Rc<Vec<FoldRegion>> {
        let doc = self.doc.borrow();
        if let Some((v, regions)) = &doc.fold_regions
            && *v == doc.version
        {
            return regions.clone();
        }
        let mut cache = doc.fold_cache.borrow_mut();
        match &*cache {
            Some((v, regions)) if *v == doc.version => regions.clone(),
            _ => {
                let regions = Rc::new(fold::indent_regions(&doc.buffer));
                *cache = Some((doc.version, regions.clone()));
                regions
            }
        }
    }

    /// Line `line` is the header of a foldable range.
    pub fn is_foldable(&self, line: usize) -> bool {
        let regions = self.fold_regions();
        regions.binary_search_by_key(&line, |r| r.start).is_ok()
    }

    fn cursor_line(&self) -> usize {
        self.buffer().char_to_line(self.primary().head)
    }

    /// Lines of each selection (start and end).
    fn selection_lines(&self) -> Vec<(usize, usize)> {
        let buf = self.buffer();
        self.selections().iter().map(|s| (buf.char_to_line(s.range().start), buf.char_to_line(s.range().end))).collect()
    }

    /// Fold the innermost region containing the primary cursor's line. Also Fold Recursively (active
    /// folds don't nest, see `fold.rs`).
    pub fn fold(&mut self) {
        let region = fold::innermost(&self.fold_regions(), self.cursor_line());
        self.add_folds(region.map(|r| (r.start, r.end)).into_iter().collect());
    }

    /// Unfold at the primary cursor's line.
    pub fn unfold(&mut self) {
        let line = self.cursor_line();
        let header = self.fold_map().header_of(line);
        self.remove_folds(|h| h == header);
    }

    /// Toggle Fold (Ctrl+K Ctrl+L): unfold if the cursor line is folded, otherwise fold.
    pub fn toggle_fold_at_cursor(&mut self) {
        match self.fold_map().is_folded(self.cursor_line()) {
            true => self.unfold(),
            false => self.fold(),
        }
    }

    /// Unfold Recursively: open all folds inside the innermost region containing the cursor.
    pub fn unfold_recursively(&mut self) {
        let line = self.cursor_line();
        let Some(region) = fold::innermost(&self.fold_regions(), line) else { return self.unfold() };
        self.remove_folds(|h| region.start <= h && h <= region.end);
    }

    /// Chevron click in the gutter.
    pub fn toggle_fold(&mut self, line: usize) {
        if self.fold_map().is_folded(line) {
            self.remove_folds(|header| header == line);
        } else {
            let regions = self.fold_regions();
            let region = regions.iter().find(|r| r.start == line).map(|r| (r.start, r.end));
            self.add_folds(region.into_iter().collect());
        }
    }

    pub fn fold_all(&mut self) {
        let regions = fold::outermost(self.fold_regions().iter().copied());
        self.add_folds(regions.iter().map(|r| (r.start, r.end)).collect());
    }

    pub fn unfold_all(&mut self) {
        self.remove_folds(|_| true);
    }

    /// Fold Level N (Ctrl+K Ctrl+N): fold all regions at depth `level`, except those
    /// containing a selection.
    pub fn fold_level(&mut self, level: usize) {
        let lines = self.selection_lines();
        let regions: Vec<_> = fold::at_level(&self.fold_regions(), level)
            .into_iter()
            .filter(|r| !lines.iter().any(|&(a, b)| r.start <= b && a <= r.end))
            .map(|r| (r.start, r.end))
            .collect();
        self.add_folds(regions);
    }

    /// Fold All Block Comments / Fold All Regions: fold all regions of kind `kind`.
    pub fn fold_kind(&mut self, kind: FoldKind) {
        let regions = fold::outermost(self.fold_regions().iter().copied().filter(|r| r.kind == kind));
        self.add_folds(regions.iter().map(|r| (r.start, r.end)).collect());
    }

    /// Unfold All Regions: open folds whose header is a region of kind `kind`.
    pub fn unfold_kind(&mut self, kind: FoldKind) {
        let regions = self.fold_regions();
        self.remove_folds(|h| regions.iter().any(|r| r.start == h && r.kind == kind));
    }

    /// Fold All Except Selected: fold the outermost regions that contain no selection (regions
    /// containing a selection are left open, their other contents are folded).
    pub fn fold_all_except_selected(&mut self) {
        let lines = self.selection_lines();
        let free = self.fold_regions().iter().copied().filter(|r| !lines.iter().any(|&(a, b)| r.start <= b && a <= r.end)).collect::<Vec<_>>();
        self.add_folds(fold::outermost(free).iter().map(|r| (r.start, r.end)).collect());
    }

    /// Unfold All Except Selected: open all folds except those containing a selection.
    pub fn unfold_all_except_selected(&mut self) {
        let lines = self.selection_lines();
        let map = self.fold_map();
        let keep: Vec<usize> = map.spans().iter().filter(|(h, l)| lines.iter().any(|&(a, b)| *h <= b && a <= *l)).map(|(h, _)| *h).collect();
        self.remove_folds(|h| !keep.contains(&h));
    }

    /// Add a fold (header, last line). Cursors inside it move to the header, and
    /// old folds it covers are replaced.
    fn add_folds(&mut self, regions: Vec<(usize, usize)>) {
        let id = self.id;
        self.with(|doc, selections| {
            let ranges: Vec<Range<usize>> =
                regions.iter().map(|&(header, last)| fold::char_range(&doc.buffer, header, last)).collect();
            for s in selections.iter_mut() {
                if let Some(f) = ranges.iter().find(|f| f.start < s.head && s.head <= f.end) {
                    *s = Selection::cursor(f.start);
                }
            }
            normalize(selections);
            let folds = &mut doc.view_mut(id).folds;
            folds.retain(|f| !ranges.iter().any(|r| r.start <= f.start && f.end <= r.end));
            folds.extend(ranges);
        });
    }

    fn remove_folds(&mut self, header: impl Fn(usize) -> bool) {
        let id = self.id;
        self.with(|doc, _| {
            let buf = &doc.buffer;
            doc.views.iter_mut().find(|v| v.id == id).unwrap().folds.retain(|f| !header(buf.char_to_line(f.start)));
        });
    }

    // ---------- cursor & selection ----------

    pub fn set_cursor(&mut self, offset: usize) {
        self.select(offset, offset);
    }

    /// Replace all selections with a single selection `anchor..head`.
    pub fn select(&mut self, anchor: usize, head: usize) {
        let id = self.id;
        self.with(|doc, selections| {
            let len = doc.buffer.len_chars();
            *selections = vec![Selection { anchor: anchor.min(len), head: head.min(len), goal: None, upstream: false }];
            doc.last_edit = None;
            doc.view_mut(id).word_match = None;
        });
    }

    /// Start filling in a snippet: `stops` are tabstop ranges in the current text, in Tab jump order (the
    /// last one is the final destination, `$0`). The first tabstop is selected right away.
    pub fn start_snippet(&mut self, stops: Vec<Vec<Range<usize>>>) {
        let stops: Vec<_> = stops.into_iter().filter(|s| !s.is_empty()).collect();
        let Some(first) = stops.first().cloned() else { return };
        let id = self.id;
        self.with(|doc, selections| {
            *selections = stop_selections(&first, doc.buffer.len_chars());
            doc.last_edit = None;
            doc.view_mut(id).snippet = (stops.len() > 1).then_some(Snippet { stops, current: 0 });
        });
    }

    /// Tab/Shift+Tab while filling a snippet: select the next/previous tabstop. `false` (and
    /// the session ends) if there is no snippet or the cursor has left the snippet area;
    /// reaching the last tabstop also ends the session.
    pub fn next_tabstop(&mut self, forward: bool) -> bool {
        let id = self.id;
        self.with(|doc, selections| {
            let len = doc.buffer.len_chars();
            let view = doc.view_mut(id);
            let Some(snippet) = &mut view.snippet else { return false };
            let lo = snippet.stops.iter().flatten().map(|r| r.start).min().unwrap_or(0);
            let hi = snippet.stops.iter().flatten().map(|r| r.end).max().unwrap_or(0);
            if !selections.iter().all(|s| lo <= s.range().start && s.range().end <= hi) {
                view.snippet = None;
                return false;
            }
            snippet.current = match forward {
                true => snippet.current + 1,
                false => snippet.current.saturating_sub(1),
            };
            *selections = stop_selections(&snippet.stops[snippet.current], len);
            if snippet.current + 1 == snippet.stops.len() {
                view.snippet = None;
            }
            true
        })
    }

    /// Esc: stop filling in the snippet.
    pub fn end_snippet(&mut self) {
        let id = self.id;
        self.doc.borrow_mut().view_mut(id).snippet = None;
    }

    /// Shift+Tab outside a snippet: remove one level of indentation (one tab, or up to `tab_size`
    /// spaces) at the start of every line touched by the selections.
    pub fn outdent(&mut self, tab_size: usize) {
        let buf = self.buffer().clone();
        let mut lines: Vec<usize> = Vec::new();
        for s in self.selections() {
            let r = s.range();
            let (first, mut last) = (buf.char_to_line(r.start), buf.char_to_line(r.end));
            // A selection ending at column 0 doesn't touch that line.
            if last > first && buf.line_start(last) == r.end {
                last -= 1;
            }
            lines.extend(first..=last);
        }
        lines.sort_unstable();
        lines.dedup();
        let edits: Vec<(Range<usize>, String)> = lines
            .into_iter()
            .filter_map(|l| {
                let text = buf.line(l);
                let n = if text.starts_with('\t') { 1 } else { text.chars().take(tab_size.max(1)).take_while(|c| *c == ' ').count() };
                (n > 0).then(|| (buf.line_start(l)..buf.line_start(l) + n, String::new()))
            })
            .collect();
        if !edits.is_empty() {
            self.apply_edits(edits);
        }
    }

    /// Alt+click: add a new cursor.
    pub fn add_cursor(&mut self, offset: usize) {
        self.with(|doc, selections| {
            selections.push(Selection::cursor(offset.min(doc.buffer.len_chars())));
            normalize(selections);
            doc.last_edit = None;
        });
    }

    /// Shift+click / drag: move the primary selection's head.
    pub fn extend_to(&mut self, offset: usize) {
        self.with(|doc, selections| {
            let s = selections.last_mut().unwrap();
            s.head = offset.min(doc.buffer.len_chars());
            s.goal = None;
            normalize(selections);
            doc.last_edit = None;
        });
    }

    /// Double click: select the word (or run of punctuation/whitespace) at `offset`. Doesn't cross line boundaries.
    pub fn select_word_at(&mut self, offset: usize) {
        let rope = self.buffer().rope().clone();
        let len = rope.len_chars();
        let offset = offset.min(len);
        let class_at = |i: usize| (i < len && rope.char(i) != '\n').then(|| char_class(rope.char(i)));
        // Click exactly at the right end of a word: use the previous character.
        let class = match (class_at(offset), offset.checked_sub(1).and_then(class_at)) {
            (Some(c), Some(p)) if c != 2 && p == 2 => p,
            (Some(c), _) => c,
            (None, Some(p)) => p,
            (None, None) => return self.set_cursor(offset),
        };
        let (mut start, mut end) = (offset, offset);
        while start > 0 && class_at(start - 1) == Some(class) {
            start -= 1;
        }
        while class_at(end) == Some(class) {
            end += 1;
        }
        self.select(start, end);
    }

    /// Triple click: select the whole line at `offset`, including its `\n`.
    pub fn select_line_at(&mut self, offset: usize) {
        let rope = self.buffer().rope().clone();
        let line = rope.char_to_line(offset.min(rope.len_chars()));
        let start = rope.line_to_char(line);
        let end = if line + 1 < rope.len_lines() { rope.line_to_char(line + 1) } else { rope.len_chars() };
        self.select(start, end);
    }

    /// Ctrl+L: select the whole lines (including `\n`) touched by each selection; repeated, the selection
    /// grows by one line downward.
    pub fn expand_line_selection(&mut self) {
        self.with(|doc, selections| {
            let buf = &doc.buffer;
            for s in selections.iter_mut() {
                let r = s.range();
                let next = buf.char_to_line(r.end) + 1;
                let end = if next < buf.len_lines() { buf.line_start(next) } else { buf.len_chars() };
                *s = Selection { anchor: buf.line_start(buf.char_to_line(r.start)), head: end, goal: None, upstream: false };
            }
            normalize(selections);
            doc.last_edit = None;
        });
    }

    /// Ctrl+U: go back to the selections before the last selection change. The history is dropped as soon as
    /// the text changes.
    pub fn cursor_undo(&mut self) {
        let doc = &mut *self.doc.borrow_mut();
        let Some(view) = doc.views.iter_mut().find(|v| v.id == self.id) else { return };
        if let Some(previous) = view.cursor_history.pop() {
            view.selections = previous;
            fold::fix(&doc.buffer, &mut view.folds, &view.selections);
            doc.last_edit = None;
        }
    }

    /// Shift+Alt+→: expand each selection to the next enclosing unit: word, then syntax node
    /// (bracket contents, expression, statement, block, function, ...), then the whole document. Without
    /// a grammar: word, line, whole document.
    pub fn expand_selection(&mut self) {
        let before = self.selections();
        let next: Vec<Selection> = {
            let doc = self.doc.borrow();
            let rope = &doc.buffer.rope;
            let mut syntax = doc.syntax.borrow_mut();
            let mut wider = |r: Range<usize>| -> Range<usize> {
                if r.is_empty()
                    && let Some(word) = word_at(rope, r.start)
                {
                    return word;
                }
                let found = match syntax.as_mut() {
                    Some(syntax) => {
                        let bytes = rope.char_to_byte(r.start)..rope.char_to_byte(r.end);
                        syntax.enclosing_ranges(rope, bytes).first().map(|b| rope.byte_to_char(b.start)..rope.byte_to_char(b.end))
                    }
                    None => {
                        let line = rope.char_to_line(r.start);
                        let start = rope.line_to_char(line);
                        let line = start..start + doc.buffer.line_len(line);
                        (line.start <= r.start && r.end <= line.end && line != r).then_some(line)
                    }
                };
                found.unwrap_or(0..rope.len_chars())
            };
            before.iter().map(|s| wider(s.range())).map(|r| Selection { anchor: r.start, head: r.end, goal: None, upstream: false }).collect()
        };
        if next == before {
            return;
        }
        let id = self.id;
        self.with(|doc, selections| {
            let view = doc.view_mut(id);
            if view.expand_history.last().is_none_or(|(_, after)| *after != before) {
                view.expand_history.clear();
            }
            *selections = next;
            normalize(selections);
            view.expand_history.push((before, selections.clone()));
            doc.last_edit = None;
        });
    }

    /// Shift+Alt+←: go back to the selections before the last Expand Selection.
    pub fn shrink_selection(&mut self) {
        let current = self.selections();
        let id = self.id;
        self.with(|doc, selections| {
            let view = doc.view_mut(id);
            match view.expand_history.pop() {
                Some((before, after)) if after == current => *selections = before,
                _ => view.expand_history.clear(),
            }
        });
    }

    pub fn select_all(&mut self) {
        let len = self.buffer().len_chars();
        self.select(0, len);
    }

    pub fn move_left(&mut self, extend: bool) {
        self.move_heads(extend, |_, s| {
            if !extend && !s.is_empty() { (s.range().start, None) } else { (s.head.saturating_sub(1), None) }
        });
    }

    pub fn move_right(&mut self, extend: bool) {
        self.move_heads(extend, |buf, s| {
            if !extend && !s.is_empty() { (s.range().end, None) } else { ((s.head + 1).min(buf.len_chars()), None) }
        });
    }

    pub fn move_word_left(&mut self, extend: bool) {
        self.move_heads(extend, |buf, s| (word_left(buf, s.head), None));
    }

    pub fn move_word_right(&mut self, extend: bool) {
        self.move_heads(extend, |buf, s| (word_right(buf, s.head), None));
    }

    pub fn move_up(&mut self, extend: bool) {
        let map = self.display_map();
        self.move_heads_to(extend, |buf, s| vertical(buf, s, -1, &map));
    }

    pub fn move_down(&mut self, extend: bool) {
        let map = self.display_map();
        self.move_heads_to(extend, |buf, s| vertical(buf, s, 1, &map));
    }

    /// Home: to the first non-whitespace character, then to column 0 if already there. On a continuation row
    /// of a wrapped line: to the start of that row first (like VS Code).
    pub fn move_line_start(&mut self, extend: bool) {
        let wraps = self.display_map().wraps;
        self.move_heads(extend, |buf, s| {
            let (line, col) = buf.offset_to_point(s.head);
            let (start, ..) = wraps.bounds(line, wraps.segment(line, col, s.upstream), buf.line_len(line));
            if start > 0 && col != start {
                return (buf.line_start(line) + start, None);
            }
            let indent = buf.line(line).chars().take_while(|c| c.is_whitespace()).count();
            let col = if col == indent { 0 } else { indent };
            (buf.line_start(line) + col, None)
        });
    }

    /// End: to the end of the cursor's display row, then to the end of the line if already there.
    pub fn move_line_end(&mut self, extend: bool) {
        let wraps = self.display_map().wraps;
        self.move_heads_to(extend, |buf, s| {
            let (line, col) = buf.offset_to_point(s.head);
            let len = buf.line_len(line);
            let (_, end, _) = wraps.bounds(line, wraps.segment(line, col, s.upstream), len);
            match end < len && !(col == end && s.upstream) {
                true => (buf.line_start(line) + end, None, true),
                false => (buf.line_start(line) + len, None, false),
            }
        });
    }

    pub fn move_doc_start(&mut self, extend: bool) {
        self.move_heads(extend, |_, _| (0, None));
    }

    pub fn move_doc_end(&mut self, extend: bool) {
        self.move_heads(extend, |buf, _| (buf.len_chars(), None));
    }

    pub fn add_cursor_above(&mut self) {
        self.add_cursor_vertical(-1);
    }

    pub fn add_cursor_below(&mut self) {
        self.add_cursor_vertical(1);
    }

    fn add_cursor_vertical(&mut self, dir: isize) {
        let map = self.display_map();
        self.with(|doc, selections| {
            // Always grow from the outermost cursor in the direction of movement.
            let p = if dir < 0 { selections[0] } else { *selections.last().unwrap() };
            let Some((offset, goal, upstream)) = vertical_target(&doc.buffer, &p, dir, &map) else { return };
            selections.push(Selection { anchor: offset, head: offset, goal: Some(goal), upstream });
            normalize(selections);
            doc.last_edit = None;
        });
    }

    /// Ctrl+D: if there are cursors without a selection, select the word at each of those cursors. If all selections
    /// are non-empty, add a selection at the next occurrence of the primary selection's text, after the primary
    /// selection and then wrapping to the start of the document, skipping those already selected.
    // ponytail: always case-sensitive (VS Code follows the Aa option of the find widget), and
    // scrolling follows `primary` (the bottom-most selection), not the one just added when wrapping.
    pub fn add_selection_to_next_match(&mut self) {
        let current = self.selections();
        if current.iter().any(Selection::is_empty) {
            return self.select_words_at_cursors();
        }
        let Some(query) = self.selection_query(&current) else { return };
        let after = current.last().unwrap().range().end;
        let matches = self.find_all(&query);
        let free = |r: &&Range<usize>| !current.iter().any(|s| s.range().start < r.end && r.start < s.range().end);
        let Some(next) = matches.iter().filter(|r| r.start >= after).chain(&matches).find(free).cloned() else { return };
        let id = self.id;
        self.with(|doc, selections| {
            selections.push(Selection { anchor: next.start, head: next.end, goal: None, upstream: false });
            normalize(selections);
            doc.last_edit = None;
            let view = doc.view_mut(id);
            if view.word_match.as_ref() == Some(&current) {
                view.word_match = Some(selections.clone());
            }
        });
    }

    /// Ctrl+Shift+L: select all occurrences of the primary selection's text (the whole word at the cursor if
    /// the selection is empty).
    pub fn select_all_matches(&mut self) {
        if self.primary().is_empty() {
            self.select_words_at_cursors();
        }
        let current = self.selections();
        let Some(query) = self.selection_query(&current) else { return };
        let matches = self.find_all(&query);
        if matches.is_empty() {
            return;
        }
        self.with(|doc, selections| {
            *selections = matches.into_iter().map(|r| Selection { anchor: r.start, head: r.end, goal: None, upstream: false }).collect();
            normalize(selections);
            doc.last_edit = None;
        });
    }

    /// Cursors without a selection select the word at their position; the Ctrl+D session afterwards searches whole words.
    fn select_words_at_cursors(&mut self) {
        let rope = self.buffer().rope().clone();
        let id = self.id;
        self.with(|doc, selections| {
            for s in selections.iter_mut().filter(|s| s.is_empty()) {
                if let Some(w) = word_at(&rope, s.head) {
                    *s = Selection { anchor: w.start, head: w.end, goal: None, upstream: false };
                }
            }
            normalize(selections);
            doc.last_edit = None;
            doc.view_mut(id).word_match = Some(selections.clone());
        });
    }

    /// Ctrl+D/Ctrl+Shift+L query: the primary selection's text (must be non-empty), case-sensitive;
    /// whole words if the selection came from `select_words_at_cursors`.
    fn selection_query(&self, current: &[Selection]) -> Option<Query> {
        let primary = current.last()?.range();
        if primary.is_empty() {
            return None;
        }
        let doc = self.doc.borrow();
        let whole_word = doc.view(self.id).word_match.as_deref() == Some(current);
        Query::new(&doc.buffer.slice(primary.start, primary.end), true, whole_word, false).ok()
    }

    fn move_heads(&mut self, extend: bool, f: impl Fn(&Buffer, &Selection) -> (usize, Option<usize>)) {
        self.move_heads_to(extend, |buf, s| {
            let (head, goal) = f(buf, s);
            (head, goal, false)
        });
    }

    /// Like `move_heads`, plus `upstream` of the new head (see [`Selection::upstream`]).
    fn move_heads_to(&mut self, extend: bool, f: impl Fn(&Buffer, &Selection) -> (usize, Option<usize>, bool)) {
        let id = self.id;
        self.with(|doc, selections| {
            let folds = &doc.view(id).folds;
            let len = doc.buffer.len_chars();
            for s in selections.iter_mut() {
                let (head, goal, upstream) = f(&doc.buffer, s);
                let snapped = fold::snap(folds, s.head, head, len);
                let upstream = upstream && snapped == head;
                *s = Selection { anchor: if extend { s.anchor } else { snapped }, head: snapped, goal, upstream };
            }
            normalize(selections);
            doc.last_edit = None;
        });
    }
}

/// Number of edits in one step above which the syntax caches are dropped instead of shifted per edit.
const BULK_EDITS: usize = 32;

/// Apply `edits` (ranges in the old text) in order from the front while shifting the following
/// offsets by `delta`. Selections of other editors over the same document are remapped
/// through `map_offset`.
fn apply(doc: &mut Document, selections: &mut Vec<Selection>, id: usize, kind: EditKind, edits: Vec<(Range<usize>, String)>) {
    if edits.iter().all(|(r, t)| r.is_empty() && t.is_empty()) {
        return;
    }
    if kind == EditKind::Other || doc.last_edit != Some((id, kind)) {
        let snapshot = snapshot(doc, selections);
        doc.undo_stack.push(snapshot);
    }
    doc.redo_stack.clear();
    doc.last_edit = Some((id, kind));

    let view = doc.views.iter_mut().find(|v| v.id == id).expect("editor is registered in its document");
    let (edits, keep_linked) = mirror_linked(&view.linked, edits);
    if !keep_linked {
        view.linked.clear();
    }
    let syntax = doc.syntax.get_mut();
    // Each edit shifts every cached bracket token and injection of the document: with many edits
    // (Replace All, formatting) collecting them again once is far cheaper.
    if edits.len() > BULK_EDITS && let Some(syntax) = syntax.as_mut() {
        syntax.forget_caches();
    }
    let mut delta = 0isize;
    let mut prev_end = 0;
    // (range in the old text, replacement text length)
    let mut applied = Vec::with_capacity(edits.len());
    selections.clear();
    for (range, text, own) in edits {
        let range = range.start.max(prev_end)..range.end.max(prev_end);
        prev_end = range.end;
        let start = (range.start as isize + delta) as usize;
        let end = (range.end as isize + delta) as usize;
        if let Some(syntax) = syntax.as_mut() {
            syntax.edit(&doc.buffer.rope, start..end, &text);
        }
        doc.buffer.rope.remove(start..end);
        doc.buffer.rope.insert(start, &text);
        let n = text.chars().count();
        delta += n as isize - range.len() as isize;
        if own {
            selections.push(Selection::cursor(start + n));
        }
        applied.push((range, n));
    }
    normalize(selections);
    // This editor's selections are borrowed by `with` (empty here); its folds are still mapped.
    for view in &mut doc.views {
        for s in &mut view.selections {
            s.anchor = map_offset(s.anchor, &applied);
            s.head = map_offset(s.head, &applied);
        }
        for f in &mut view.folds {
            *f = map_offset(f.start, &applied)..map_offset(f.end, &applied);
        }
        // Typing at the end of a tabstop or linked range extends it (unlike normal selections).
        for r in view.snippet.iter_mut().flat_map(|s| s.stops.iter_mut().flatten()).chain(&mut view.linked) {
            let start = map_offset(r.start, &applied);
            *r = start..map_end(r.end, &applied).max(start);
        }
        normalize(&mut view.selections);
        fold::fix(&doc.buffer, &mut view.folds, &view.selections);
    }
    doc.version = doc.next_version;
    doc.next_version += 1;
}

fn snapshot(doc: &Document, selections: &[Selection]) -> Snapshot {
    // Cloning a rope is cheap: nodes are shared (copy-on-write).
    Snapshot { rope: doc.buffer.rope.clone(), selections: selections.to_vec(), version: doc.version }
}

fn restore(doc: &mut Document, selections: &mut Vec<Selection>, s: Snapshot) {
    let before = doc.buffer.clone();
    doc.buffer.rope = s.rope;
    *selections = s.selections;
    doc.version = s.version;
    doc.last_edit = None;
    // The changed part is recorded as one edit, so parsing is incremental: undo in a
    // 56 thousand line file used to reparse fully (±340 ms), now a few ms (`changed_range` ±1 ms).
    if let Some(syntax) = doc.syntax.get_mut()
        && let Some((old, new)) = doc.buffer.changed_range(&before)
    {
        syntax.edit(&before.rope, old, &doc.buffer.slice(new.start, new.end));
    }
    // ponytail: other editors' selections and folds are only clamped to the new text length, not
    // mapped through the undone edit; store the edit list in Snapshot if precision is needed.
    let len = doc.buffer.len_chars();
    for view in &mut doc.views {
        // Tabstop ranges can't be mapped back: the snippet session ends.
        view.snippet = None;
        for s in &mut view.selections {
            s.anchor = s.anchor.min(len);
            s.head = s.head.min(len);
        }
        normalize(&mut view.selections);
        fold::fix(&doc.buffer, &mut view.folds, &view.selections);
    }
}

/// Position of `offset` after `edits` (sorted ranges in the old text, replacement length)
/// are applied. A position exactly at an insertion point stays before the new text; a position inside
/// a deleted range moves to the end of the replacement text.
/// Linked editing: one edit inside one of the `linked` ranges plus the same edit at the same relative
/// position in the other ranges (flag `false` = mirror edit, creates no cursor).
/// Second `false` = the linked ranges are dropped (edit outside the ranges, several edits at once, or
/// text that isn't part of a tag name).
// ponytail: the tag name boundary is guessed from characters (space, `<`, `>`, `/` stop it), not from
// the server's `wordPattern`; use the server pattern if a language needs other rules.
fn mirror_linked(linked: &[Range<usize>], edits: Vec<(Range<usize>, String)>) -> (Vec<(Range<usize>, String, bool)>, bool) {
    let own = |edits: Vec<(Range<usize>, String)>| edits.into_iter().map(|(r, t)| (r, t, true)).collect();
    let [(range, text)] = edits.as_slice() else { return (own(edits), false) };
    let Some(home) = linked.iter().find(|l| l.start <= range.start && range.end <= l.end) else { return (own(edits), false) };
    if linked.len() < 2
        || text.chars().any(|c| c.is_whitespace() || matches!(c, '<' | '>' | '/'))
        || linked.iter().any(|l| l.len() != home.len())
    {
        return (own(edits), false);
    }
    let rel = range.start - home.start..range.end - home.start;
    let mut out: Vec<_> = linked
        .iter()
        .map(|l| (l.start + rel.start..l.start + rel.end, text.clone(), l == home))
        .collect();
    out.sort_by_key(|(r, ..)| r.start);
    (out, true)
}

fn map_offset(offset: usize, edits: &[(Range<usize>, usize)]) -> usize {
    let mut delta = 0isize;
    for (range, len) in edits {
        if offset <= range.start {
            break;
        }
        if offset < range.end {
            return (range.start as isize + delta) as usize + len;
        }
        delta += *len as isize - range.len() as isize;
    }
    (offset as isize + delta) as usize
}

/// Like `map_offset`, but a position exactly at an insertion point moves behind the new text (the end
/// of a range that widens when typing at its end).
fn map_end(offset: usize, edits: &[(Range<usize>, usize)]) -> usize {
    let mut delta = 0isize;
    for (range, len) in edits {
        if offset < range.start {
            break;
        }
        if offset <= range.end {
            return (range.start as isize + delta) as usize + len;
        }
        delta += *len as isize - range.len() as isize;
    }
    (offset as isize + delta) as usize
}

/// Like `map_offset`, but a position inside (or at the end of) a replaced range keeps its
/// relative column, clamped to the replacement length (case changes: the cursor doesn't jump).
fn map_inside(offset: usize, edits: &[(Range<usize>, usize)]) -> usize {
    let mut delta = 0isize;
    for (range, len) in edits {
        if offset < range.start {
            break;
        }
        if offset <= range.end {
            return (range.start as isize + delta) as usize + (offset - range.start).min(*len);
        }
        delta += *len as isize - range.len() as isize;
    }
    (offset as isize + delta) as usize
}

/// Selection `start..end` in the same direction as `s` (head at the back if `s` is forward).
fn with_direction(s: &Selection, start: usize, end: usize) -> Selection {
    match s.head >= s.anchor {
        true => Selection { anchor: start, head: end, goal: None, upstream: false },
        false => Selection { anchor: end, head: start, goal: None, upstream: false },
    }
}

/// Sort and merge overlapping selections or cursors at the same position.
fn normalize(selections: &mut Vec<Selection>) {
    selections.sort_by_key(|s| (s.range().start, s.range().end));
    let mut out: Vec<Selection> = Vec::with_capacity(selections.len());
    for s in selections.drain(..) {
        if let Some(last) = out.last_mut() {
            let (a, b) = (last.range(), s.range());
            if b.start < a.end || (b.start == a.start && (a.is_empty() || b.is_empty())) {
                let (start, end) = (a.start, a.end.max(b.end));
                let forward = last.head >= last.anchor;
                *last = if forward {
                    Selection { anchor: start, head: end, goal: None, upstream: false }
                } else {
                    Selection { anchor: end, head: start, goal: None, upstream: false }
                };
                continue;
            }
        }
        out.push(s);
    }
    *selections = out;
}

/// Move up/down one display row (skipping folded lines, entering continuation rows of wrapped
/// lines), remembering the goal column. On the first/last row: to the start/end of the document.
fn vertical(buf: &Buffer, s: &Selection, dir: isize, map: &DisplayMap) -> (usize, Option<usize>, bool) {
    match vertical_target(buf, s, dir, map) {
        Some((offset, goal, upstream)) => (offset, Some(goal), upstream),
        None if dir < 0 => (0, None, false),
        None => (buf.len_chars(), None, false),
    }
}

/// Position one display row above/below head `s`: (offset, goal column, upstream), or
/// `None` outside the document. The goal column is counted from the row's left edge (continuation row
/// indentation included), so the cursor goes straight down through wrapped lines.
fn vertical_target(buf: &Buffer, s: &Selection, dir: isize, map: &DisplayMap) -> Option<(usize, usize, bool)> {
    let (line, col) = buf.offset_to_point(s.head);
    let wraps = &map.wraps;
    let seg = wraps.segment(line, col, s.upstream);
    let (start, _, indent) = wraps.bounds(line, seg, buf.line_len(line));
    let goal = s.goal.unwrap_or(if seg == 0 { col } else { indent + col - start });
    let row = (map.line_to_row(line) + seg).checked_add_signed(dir)?;
    if row >= map.row_count(buf.len_lines()) {
        return None;
    }
    let (target, seg) = map.row_to_line(row, buf.len_lines());
    let (start, end, indent) = wraps.bounds(target, seg, buf.line_len(target));
    let col = if seg == 0 { goal } else { start + goal.saturating_sub(indent) }.clamp(start, end);
    let last = seg + 1 == wraps.rows(target);
    Some((buf.line_start(target) + col, goal, !last && col == end))
}

/// Line blocks (first, last; inclusive) touched by `selections`, sorted; overlapping or
/// adjacent blocks are merged. A selection ending at column 0 doesn't touch that line.
fn line_blocks(buf: &Buffer, selections: &[Selection]) -> Vec<(usize, usize)> {
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    for s in selections {
        let r = s.range();
        let (first, mut last) = (buf.char_to_line(r.start), buf.char_to_line(r.end));
        if last > first && buf.line_start(last) == r.end {
            last -= 1;
        }
        match blocks.last_mut() {
            Some(b) if first <= b.1 + 1 => b.1 = b.1.max(last),
            _ => blocks.push((first, last)),
        }
    }
    blocks
}

fn leading_whitespace(buf: &Buffer, line: usize) -> String {
    buf.rope().line(line).chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

/// The next Markdown line marker for the line text before cursor `before`: `Some(Some(p))` =
/// the new line starts with `p` (indentation + marker, number incremented, task becomes `[ ] `); `Some(None)` =
/// an item/quote without content; `None` = not a list or quote.
fn markdown_continuation(before: &str) -> Option<Option<String>> {
    let rest = before.trim_start_matches([' ', '\t']);
    let indent = &before[..before.len() - rest.len()];
    let (marker, content) = if rest.starts_with('>') {
        let body = rest.trim_start_matches(['>', ' ']);
        (rest[..rest.len() - body.len()].to_string(), body)
    } else {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        let (marker, after) = match rest[digits..].chars().next()? {
            '-' | '*' | '+' if digits == 0 => (rest[..1].to_string(), &rest[1..]),
            c @ ('.' | ')') if (1..10).contains(&digits) => (format!("{}{c}", rest[..digits].parse::<u64>().ok()? + 1), &rest[digits + 1..]),
            _ => return None,
        };
        let after = after.strip_prefix(' ')?;
        match ["[ ] ", "[x] ", "[X] "].iter().find_map(|t| after.strip_prefix(t)) {
            Some(task) => (format!("{marker} [ ] "), task),
            None => (format!("{marker} "), after),
        }
    };
    Some((!content.trim().is_empty()).then(|| format!("{indent}{marker}")))
}

/// The unclosed `open` bracket before `pos`, found by counting depth.
fn find_open(rope: &Rope, pos: usize, open: char, close: char) -> Option<usize> {
    let mut chars = rope.chars_at(pos);
    let mut depth = 0;
    for i in (pos.saturating_sub(BRACKET_SCAN_LIMIT)..pos).rev() {
        match chars.prev()? {
            c if c == close => depth += 1,
            c if c == open && depth == 0 => return Some(i),
            c if c == open => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Bracket pair at `pos` without a syntax tree (plain text).
// ponytail: doesn't know about strings/comments; only for files without a grammar.
fn scan_bracket(rope: &Rope, pos: usize) -> Option<(usize, usize)> {
    let c = rope.get_char(pos)?;
    let &(open, close) = BRACKETS.iter().find(|&&(o, cl)| c == o || c == cl)?;
    if c == close {
        return find_open(rope, pos, open, close).map(|o| (o, pos));
    }
    let mut depth = 0;
    for (i, ch) in rope.chars_at(pos).enumerate().take(BRACKET_SCAN_LIMIT) {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some((pos, pos + i));
            }
        }
    }
    None
}

/// Transform to Title Case: first letter of each word uppercase, the rest lowercase (`don't` stays one word).
pub fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut start = true;
    for c in text.chars() {
        match start {
            true => out.extend(c.to_uppercase()),
            false => out.extend(c.to_lowercase()),
        }
        start = !(c.is_alphanumeric() || c == '\'');
    }
    out
}

fn re(pattern: &str) -> regex::Regex {
    regex::Regex::new(pattern).expect("regex transform case")
}

static CASE_BOUNDARY: LazyLock<regex::Regex> = LazyLock::new(|| re(r"(\p{Ll})(\p{Lu})"));

/// Transform to Snake Case, same rules as VS Code: `parseHTMLString` → `parse_html_string`
/// (spaces and `-` are unchanged).
pub fn snake_case(text: &str) -> String {
    static SINGLE: LazyLock<regex::Regex> = LazyLock::new(|| re(r"(\p{Lu}|\p{N})(\p{Lu})(\p{Ll})"));
    let text = CASE_BOUNDARY.replace_all(text, "${1}_${2}");
    SINGLE.replace_all(&text, "${1}_${2}${3}").to_lowercase()
}

/// Transform to Kebab Case: like snake case with `-`, and `_` inside words also becomes `-`.
pub fn kebab_case(text: &str) -> String {
    static UNDERSCORE: LazyLock<regex::Regex> = LazyLock::new(|| re(r"(\S)_(\S)"));
    static SINGLE: LazyLock<regex::Regex> = LazyLock::new(|| re(r"(\p{Lu}|\p{N})(\p{Lu}\p{Ll})"));
    let text = UNDERSCORE.replace_all(text, "${1}-${2}");
    let text = CASE_BOUNDARY.replace_all(&text, "${1}-${2}");
    SINGLE.replace_all(&text, "${1}-${2}").to_lowercase()
}

/// Transform to Camel Case: `_`/`-`/spaces (multi-line text: only `_`/`-`) are removed and the
/// following word starts uppercase; an uppercase start of the first word is lowercased except acronyms
/// (`XMLHttpRequest` stays).
pub fn camel_case(text: &str) -> String {
    static SINGLE_LINE: LazyLock<regex::Regex> = LazyLock::new(|| re(r"[_\s-]+"));
    static MULTI_LINE: LazyLock<regex::Regex> = LazyLock::new(|| re(r"[_-]+"));
    static WORD_START: LazyLock<regex::Regex> = LazyLock::new(|| re(r"(?m)^\p{Lu}[^\p{Lu}]"));
    let boundary = if text.contains('\n') { &MULTI_LINE } else { &SINGLE_LINE };
    let mut words = boundary.split(text);
    let first = words.next().unwrap_or_default();
    let mut out = WORD_START.replace_all(first, |c: &regex::Captures| c[0].to_lowercase()).into_owned();
    for word in words {
        out.push_str(&upper_first(word));
    }
    out
}

/// Transform to Pascal Case: each word (separated by `_`, `-`, space, tab, or after `.`) starts
/// uppercase; all-uppercase words (`FOO`) become `Foo`.
pub fn pascal_case(text: &str) -> String {
    static BOUNDARY: LazyLock<regex::Regex> = LazyLock::new(|| re(r"[_ \t-]"));
    let mut out = String::with_capacity(text.len());
    // `.` stays at the end of the previous piece (VS Code: split `(?<=\.)`).
    for piece in text.split_inclusive('.') {
        for word in BOUNDARY.split(piece) {
            let word = upper_first(word);
            let mut chars = word.chars();
            let all_caps = word.chars().count() > 1 && word.chars().all(char::is_uppercase);
            match (all_caps, chars.next()) {
                (true, Some(c)) => {
                    out.push(c);
                    out.push_str(&chars.as_str().to_lowercase());
                }
                _ => out.push_str(&word),
            }
        }
    }
    out
}

fn upper_first(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

fn char_class(c: char) -> u8 {
    if c.is_alphanumeric() || c == '_' {
        2
    } else if c.is_whitespace() {
        0
    } else {
        1
    }
}

/// Double click in plain text (not a buffer, e.g. the agent transcript): byte range of the word (or run of
/// punctuation/whitespace) at `offset`, same rules as [`Editor::select_word_at`].
pub fn word_range(text: &str, offset: usize) -> Range<usize> {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let class_of = |c: char| (c != '\n').then(|| char_class(c));
    let (before, after) = text.split_at(offset);
    let class = match (after.chars().next().and_then(class_of), before.chars().next_back().and_then(class_of)) {
        (Some(c), Some(p)) if c != 2 && p == 2 => p,
        (Some(c), _) => c,
        (None, Some(p)) => p,
        (None, None) => return offset..offset,
    };
    let span = |chars: &mut dyn Iterator<Item = char>| chars.take_while(|&c| class_of(c) == Some(class)).map(char::len_utf8).sum::<usize>();
    offset - span(&mut before.chars().rev())..offset + span(&mut after.chars())
}

/// Word range (letters, digits, `_`) at `offset` or immediately left of it.
fn word_at(rope: &Rope, offset: usize) -> Option<Range<usize>> {
    let is_word = |i: usize| i < rope.len_chars() && char_class(rope.char(i)) == 2;
    let pos = match (is_word(offset), offset.checked_sub(1).is_some_and(is_word)) {
        (true, _) => offset,
        (false, true) => offset - 1,
        (false, false) => return None,
    };
    let (mut start, mut end) = (pos, pos + 1);
    while start > 0 && is_word(start - 1) {
        start -= 1;
    }
    while is_word(end) {
        end += 1;
    }
    Some(start..end)
}

fn word_left(buf: &Buffer, mut pos: usize) -> usize {
    let rope = buf.rope();
    while pos > 0 && char_class(rope.char(pos - 1)) == 0 {
        pos -= 1;
    }
    if pos > 0 {
        let class = char_class(rope.char(pos - 1));
        while pos > 0 && char_class(rope.char(pos - 1)) == class {
            pos -= 1;
        }
    }
    pos
}

fn word_right(buf: &Buffer, mut pos: usize) -> usize {
    let rope = buf.rope();
    let len = rope.len_chars();
    while pos < len && char_class(rope.char(pos)) == 0 {
        pos += 1;
    }
    if pos < len {
        let class = char_class(rope.char(pos));
        while pos < len && char_class(rope.char(pos)) == class {
            pos += 1;
        }
    }
    pos
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untitled_number_is_shared_by_split_views() {
        let mut a = Editor::from_text("");
        let b = a.new_view();
        a.set_untitled_number(3);
        assert_eq!(b.untitled_number(), 3);
    }

    #[test]
    fn snippet_tabstops_follow_edits() {
        // `foo(${1:x}, ${2:y})$0` inserted at the start of document `;`.
        let mut e = Editor::from_text("foo(x, y);");
        e.start_snippet(vec![vec![4..5], vec![7..8], vec![9..9]]);
        assert_eq!(e.primary().range(), 4..5, "first tabstop is selected");
        e.insert("abc");
        assert_eq!(e.text(), "foo(abc, y);");
        assert!(e.next_tabstop(true));
        assert_eq!(e.primary().range(), 9..10, "second tabstop shifts along");
        assert!(e.next_tabstop(false));
        assert_eq!(e.primary().range(), 4..7, "typing widens the tabstop");
        assert!(e.next_tabstop(true) && e.next_tabstop(true));
        assert_eq!(e.primary().range(), 11..11, "last tabstop ($0)");
        assert!(!e.next_tabstop(true), "session ends at the last tabstop");

        // A repeated tabstop becomes several cursors; a cursor leaving the snippet ends the session.
        let mut e = Editor::from_text("a = a;
z");
        e.start_snippet(vec![vec![0..1, 4..5], vec![6..6]]);
        assert_eq!(e.selections().len(), 2);
        e.set_cursor(8);
        assert!(!e.next_tabstop(true));
    }

    #[test]
    fn outdent_removes_one_level() {
        let mut e = Editor::from_text("      a\n\tb\n  c\n  d");
        let end = e.buffer().line_start(3);
        e.select(0, end);
        e.outdent(4);
        assert_eq!(e.text(), "  a\nb\nc\n  d", "line at column 0 at the selection end is excluded");
    }

    #[test]
    fn undo_after_apply_edits_keeps_cursor() {
        let mut e = Editor::from_text("first text
");
        e.insert("word ");
        let len = e.buffer().len_chars();
        e.apply_edits(vec![(0..len, "first text
".into())]);
        assert_eq!(e.text(), "first text
");
        e.undo();
        assert_eq!(e.text(), "word first text
");
        assert_eq!(e.primary().head, 5, "cursor before the edit is restored, not an empty selection");
    }

    #[test]
    fn double_and_triple_click_selection() {
        let mut e = Editor::from_text("let foo_bar = 1;\nx");
        e.select_word_at(6);
        assert_eq!(e.selected_text(), "foo_bar");
        e.select_word_at(11); // exactly at the right end of a word
        assert_eq!(e.selected_text(), "foo_bar");
        e.select_word_at(12);
        assert_eq!(e.selected_text(), "=");
        e.select_word_at(16); // at `\n`: the previous word, doesn't cross lines
        assert_eq!(e.selected_text(), ";");
        e.select_line_at(3);
        assert_eq!(e.selected_text(), "let foo_bar = 1;\n");
        e.select_line_at(18);
        assert_eq!(e.selected_text(), "x");
    }

    #[test]
    fn word_range_in_plain_text_matches_editor_rules() {
        let text = "let foo_bar = 1;\nx";
        let word = |at| &text[word_range(text, at)];
        assert_eq!((word(6), word(11), word(12), word(16)), ("foo_bar", "foo_bar", "=", ";"));
        let utf = "java ☕ é_and cafe";
        assert_eq!(&utf[word_range(utf, 11)], "é_and", "byte offset, multibyte character");
        assert_eq!(&utf[word_range(utf, 6)], "☕", "offset in the middle of a character is rounded to its start");
        assert_eq!(word_range("", 3), 0..0);
    }

    #[test]
    fn type_and_undo_groups_typing() {
        let mut e = Editor::from_text("");
        for c in ["h", "a", "i"] {
            e.insert(c);
        }
        assert_eq!(e.text(), "hai");
        assert!(e.is_dirty());
        e.undo();
        assert_eq!(e.text(), "");
        assert!(!e.is_dirty());
        e.redo();
        assert_eq!(e.text(), "hai");
    }

    fn ranges(e: &Editor) -> Vec<Range<usize>> {
        e.selections().iter().map(Selection::range).collect()
    }

    #[test]
    fn add_selection_to_next_match() {
        // From a cursor: whole word, case-sensitive, wrapping to the start of the document.
        let mut e = Editor::from_text("foo bar Foo foobar foo foo");
        e.set_cursor(20);
        e.add_selection_to_next_match();
        assert_eq!(ranges(&e), vec![19..22]);
        e.add_selection_to_next_match();
        assert_eq!(ranges(&e), vec![19..22, 23..26]);
        e.add_selection_to_next_match();
        assert_eq!(ranges(&e), vec![0..3, 19..22, 23..26]);
        e.add_selection_to_next_match();
        assert_eq!(ranges(&e), vec![0..3, 19..22, 23..26], "all already selected");
        e.insert("x");
        assert_eq!(e.text(), "x bar Foo foobar x x");

        // From a manual selection: also match inside words.
        let mut e = Editor::from_text("foo foobar");
        e.select(0, 3);
        e.add_selection_to_next_match();
        assert_eq!(ranges(&e), vec![0..3, 4..7]);
    }

    #[test]
    fn select_all_matches() {
        let mut e = Editor::from_text("ab abc ab\nab");
        e.set_cursor(1);
        e.select_all_matches();
        assert_eq!(ranges(&e), vec![0..2, 7..9, 10..12]);
        e.select(0, 2);
        e.select_all_matches();
        assert_eq!(ranges(&e), vec![0..2, 3..5, 7..9, 10..12]);
        e.set_cursor(2); // on the space after a word: the word to its left
        e.select_all_matches();
        assert_eq!(ranges(&e).len(), 3);
    }

    #[test]
    fn move_lines_up_and_down() {
        let mut e = Editor::from_text("a\nbb\nc");
        e.set_cursor(3);
        e.move_lines(true);
        assert_eq!((e.text().as_str(), ranges(&e)), ("bb\na\nc", vec![1..1]));
        e.move_lines(true);
        assert_eq!(e.text(), "bb\na\nc", "first line can't move up");
        e.move_lines(false);
        e.move_lines(false);
        assert_eq!((e.text().as_str(), ranges(&e)), ("a\nc\nbb", vec![5..5]));
        e.move_lines(false);
        assert_eq!(e.text(), "a\nc\nbb", "last line can't move down");
        e.undo();
        assert_eq!(e.text(), "a\nbb\nc", "one undo step per move");

        // A selection ending at column 0 doesn't bring that line along; two adjacent cursors form one block.
        let mut e = Editor::from_text("1\n2\n3\n4");
        e.select(2, 6);
        e.move_lines(true);
        assert_eq!((e.text().as_str(), ranges(&e)), ("2\n3\n1\n4", vec![0..4]));
        let mut e = Editor::from_text("1\n2\n3\n4\n5");
        e.set_cursor(0);
        e.add_cursor(2);
        e.add_cursor(8);
        e.move_lines(false);
        assert_eq!((e.text().as_str(), ranges(&e)), ("3\n1\n2\n4\n5", vec![2..2, 4..4, 8..8]), "block at the edge stays");
    }

    #[test]
    fn delete_lines_keeps_column() {
        let mut e = Editor::from_text("a\nbb\nc");
        e.set_cursor(3);
        e.delete_lines();
        assert_eq!((e.text().as_str(), ranges(&e)), ("a\nc", vec![3..3]), "column clamped to the replacing line");
        e.delete_lines();
        assert_eq!((e.text().as_str(), ranges(&e)), ("a", vec![1..1]), "last line: moves up to the previous line");
        e.delete_lines();
        assert_eq!((e.text().as_str(), ranges(&e)), ("", vec![0..0]));
        e.undo();
        assert_eq!(e.text(), "a");

        let mut e = Editor::from_text("1\n2\n3\n4\n5");
        e.set_cursor(0);
        e.add_cursor(4);
        e.delete_lines();
        assert_eq!((e.text().as_str(), ranges(&e)), ("2\n4\n5", vec![0..0, 2..2]));
        let mut e = Editor::from_text("1\n2\n3");
        e.select(0, 4); // ends at column 0 of line 3: that line is excluded
        e.delete_lines();
        assert_eq!(e.text(), "3");
    }

    #[test]
    fn copy_lines_up_and_down() {
        let mut e = Editor::from_text("a\nbb");
        e.set_cursor(3);
        e.copy_lines(false);
        assert_eq!((e.text().as_str(), ranges(&e)), ("a\nbb\nbb", vec![6..6]));
        e.copy_lines(true);
        assert_eq!((e.text().as_str(), ranges(&e)), ("a\nbb\nbb\nbb", vec![6..6]));
        let mut e = Editor::from_text("x\ny\nz");
        e.set_cursor(0);
        e.add_cursor(4);
        e.copy_lines(false);
        assert_eq!((e.text().as_str(), ranges(&e)), ("x\nx\ny\nz\nz", vec![2..2, 8..8]));
    }

    #[test]
    fn expand_line_selection_grows_downward() {
        let mut e = Editor::from_text("ab\ncd\nef");
        e.set_cursor(1);
        e.expand_line_selection();
        assert_eq!(ranges(&e), vec![0..3]);
        e.expand_line_selection();
        assert_eq!(ranges(&e), vec![0..6]);
        e.expand_line_selection();
        e.expand_line_selection();
        assert_eq!(ranges(&e), vec![0..8], "stops at the end of the document");
    }

    #[test]
    fn insert_line_after_and_before() {
        let mut e = Editor::from_text("  ab\ncd");
        e.set_cursor(3);
        e.insert_line_after("  ");
        assert_eq!((e.text().as_str(), ranges(&e)), ("  ab\n  \ncd", vec![7..7]));
        let mut e = Editor::from_text("x\n  ab");
        e.set_cursor(5);
        e.insert_line_before();
        assert_eq!((e.text().as_str(), ranges(&e)), ("x\n  \n  ab", vec![4..4]));
    }

    #[test]
    fn indent_lines_skips_blank_lines() {
        let mut e = Editor::from_text("a\n\nb\nc");
        e.select(0, 5);
        e.indent_lines("\t");
        assert_eq!((e.text().as_str(), ranges(&e)), ("\ta\n\n\tb\nc", vec![0..7]));
        let mut e = Editor::from_text("ab");
        e.set_cursor(0);
        e.indent_lines("  ");
        assert_eq!((e.text().as_str(), ranges(&e)), ("  ab", vec![2..2]), "cursor shifts along");
    }

    #[test]
    fn delete_all_left_and_right_stop_at_line_edges() {
        let mut e = Editor::from_text("foo bar\nbaz");
        e.set_cursor(3);
        e.delete_all_right();
        assert_eq!((e.text().as_str(), ranges(&e)), ("foo\nbaz", vec![3..3]));
        e.delete_all_right();
        assert_eq!(e.text(), "foobaz", "at the end of the line: joins the next one");
        e.delete_all_left();
        assert_eq!((e.text().as_str(), ranges(&e)), ("baz", vec![0..0]));
        e.delete_all_left();
        assert_eq!(e.text(), "baz", "start of the document: nothing to delete");
        e.set_cursor(3);
        e.delete_all_right();
        assert_eq!(e.text(), "baz", "end of the document: nothing to delete");
        let mut e = Editor::from_text("a\nb");
        e.set_cursor(2);
        e.delete_all_left();
        assert_eq!(e.text(), "ab", "at the start of the line: joins the previous one");
    }

    #[test]
    fn delete_word_right() {
        let mut e = Editor::from_text("foo bar");
        e.set_cursor(3);
        e.delete_word_right();
        assert_eq!(e.text(), "foo");
    }

    #[test]
    fn toggle_block_comment_wraps_and_unwraps() {
        let mut e = Editor::new(Buffer::from_text("a = b;"), Some("a.js".into()));
        e.select(4, 5);
        e.toggle_block_comment();
        assert_eq!((e.text().as_str(), ranges(&e)), ("a = /* b */;", vec![7..8]));
        e.toggle_block_comment();
        assert_eq!((e.text().as_str(), ranges(&e)), ("a = b;", vec![4..5]), "markers outside the selection");
        e.select(0, 6);
        e.toggle_block_comment();
        e.select(0, 12);
        e.toggle_block_comment();
        assert_eq!(e.text(), "a = b;", "markers inside the selection");
        e.set_cursor(6);
        e.toggle_block_comment();
        assert_eq!((e.text().as_str(), ranges(&e)), ("a = b;/*  */", vec![9..9]));
    }

    #[test]
    fn transform_case_keeps_cursor() {
        let mut e = Editor::from_text("foo bar");
        e.set_cursor(1);
        e.transform(str::to_uppercase);
        assert_eq!((e.text().as_str(), ranges(&e)), ("FOO bar", vec![1..1]));
        e.select(4, 7);
        e.transform(title_case);
        assert_eq!((e.text().as_str(), ranges(&e)), ("FOO Bar", vec![4..7]));
        assert_eq!(title_case("hELLO wORLD-foo don't"), "Hello World-Foo Don't");
    }

    #[test]
    fn case_transforms_match_vscode() {
        // Example from VS Code's linesOperations test.
        for (input, snake) in [
            ("parseHTMLString", "parse_html_string"),
            ("getElementById", "get_element_by_id"),
            ("CSSSelectorsList", "css_selectors_list"),
            ("iD", "i_d"),
            ("tEST", "t_est"),
            ("öçşÖÇŞğüĞÜ", "öçş_öç_şğü_ğü"),
            ("audioConverter.convertM4AToMP3();", "audio_converter.convert_m4a_to_mp3();"),
            ("Capital_Snake_Case", "capital_snake_case"),
            ("parseHTML4String", "parse_html4_string"),
            ("_accessor: ServicesAccessor", "_accessor: services_accessor"),
        ] {
            assert_eq!(snake_case(input), snake, "snake {input}");
        }
        for (input, kebab) in [
            ("hello world", "hello world"),
            ("parseHTMLString", "parse-html-string"),
            ("audioConverter.convertM4AToMP3();", "audio-converter.convert-m4a-to-mp3();"),
            ("Capital_Snake_Case", "capital-snake-case"),
            ("parseHTML4String", "parse-html4-string"),
            ("_accessor: ServicesAccessor", "_accessor: services-accessor"),
            ("Kebab-Case", "kebab-case"),
        ] {
            assert_eq!(kebab_case(input), kebab, "kebab {input}");
        }
        for (input, camel) in [
            ("camel from words", "camelFromWords"),
            ("from_snake_case", "fromSnakeCase"),
            ("from-kebab-case", "fromKebabCase"),
            ("alreadyCamel", "alreadyCamel"),
            ("ReTain_some_CAPitalization", "reTainSomeCAPitalization"),
            ("my_var.test_function()", "myVar.testFunction()"),
            ("öçş_öç_şğü_ğü", "öçşÖçŞğüĞü"),
            ("XMLHttpRequest", "XMLHttpRequest"),
            ("\tfunction hello_world() {\n\t\treturn some_global_object;", "\tfunction helloWorld() {\n\t\treturn someGlobalObject;"),
        ] {
            assert_eq!(camel_case(input), camel, "camel {input}");
        }
        for (input, pascal) in [
            ("hello world", "HelloWorld"),
            ("parseHTMLString", "ParseHTMLString"),
            ("öçşÖÇŞğüĞÜ", "ÖçşÖÇŞğüĞÜ"),
            ("audioConverter.convertM4AToMP3();", "AudioConverter.ConvertM4AToMP3();"),
            ("Kebab-Case", "KebabCase"),
            ("FOO_BAR", "FooBar"),
            ("FOO BAR A", "FooBarA"),
            ("ÉCOLE", "École"),
            ("ΩMEGA_CASE", "ΩmegaCase"),
        ] {
            assert_eq!(pascal_case(input), pascal, "pascal {input}");
        }
    }

    #[test]
    fn reverse_and_dedupe_lines() {
        let mut e = Editor::from_text("a\nb\nc\n");
        e.set_cursor(0);
        e.reverse_lines();
        assert_eq!(e.text(), "c\nb\na\n", "one cursor: whole document, trailing empty line stays");
        e.select(0, 4);
        e.reverse_lines();
        assert_eq!(e.text(), "b\nc\na\n");
        let mut e = Editor::from_text("x\ny\nx\ny\nz");
        e.set_cursor(0);
        e.delete_duplicate_lines();
        assert_eq!(e.text(), "x\ny\nz");
        let mut e = Editor::from_text("a\na\nb\nb");
        e.select(0, 3);
        e.delete_duplicate_lines();
        assert_eq!((e.text().as_str(), ranges(&e)), ("a\nb\nb", vec![0..1]), "only the selection block, then selected");
    }

    #[test]
    fn duplicate_selection_selects_copy() {
        let mut e = Editor::from_text("foo bar");
        e.select(0, 3);
        e.duplicate_selection();
        assert_eq!((e.text().as_str(), ranges(&e)), ("foofoo bar", vec![3..6]));
        let mut e = Editor::from_text("ab\ncd");
        e.set_cursor(1);
        e.duplicate_selection();
        assert_eq!((e.text().as_str(), ranges(&e)), ("ab\nab\ncd", vec![4..4]), "no selection: copy line down");
    }

    #[test]
    fn sort_and_join_lines() {
        let mut e = Editor::from_text("c\na\nb\n");
        e.sort_lines(false);
        assert_eq!(e.text(), "a\nb\nc\n", "no selection: whole document, trailing empty line stays");
        e.select(0, 3);
        e.sort_lines(true);
        assert_eq!(e.text(), "b\na\nc\n");
        let mut e = Editor::from_text("a  \n    b\nc");
        e.set_cursor(0);
        e.join_lines();
        assert_eq!(e.text(), "a b\nc");
        e.select_all();
        e.join_lines();
        assert_eq!(e.text(), "a b c");
    }

    #[test]
    fn cursor_undo_restores_previous_selection() {
        let mut e = Editor::from_text("abc def");
        e.set_cursor(1);
        e.move_word_right(false);
        e.select(0, 3);
        e.cursor_undo();
        assert_eq!(ranges(&e), vec![3..3]);
        e.cursor_undo();
        assert_eq!(ranges(&e), vec![1..1]);
        e.insert("x");
        e.cursor_undo();
        assert_eq!(ranges(&e), vec![2..2], "history dropped after the text changes");
    }

    #[test]
    fn multi_cursor_insert_and_backspace() {
        let mut e = Editor::from_text("ab\ncd\nef");
        e.set_cursor(1);
        e.add_cursor_below();
        e.add_cursor_below();
        assert_eq!(e.selections().len(), 3);
        e.insert("X");
        assert_eq!(e.text(), "aXb\ncXd\neXf");
        e.backspace();
        e.backspace();
        assert_eq!(e.text(), "b\nd\nf");
        assert_eq!(e.selections().len(), 3);
    }

    #[test]
    fn apply_edits_keeps_cursor_and_reports_new_ranges() {
        let mut e = Editor::from_text("fn  a(){x}");
        e.set_cursor(9); // before `}`
        // Unsorted, like formatting results from a language server.
        let ranges = e.apply_edits(vec![(8..9, " x ".into()), (2..4, " ".into())]);
        assert_eq!(e.text(), "fn a(){ x }");
        assert_eq!(ranges, vec![7..10, 2..3]);
        assert_eq!(e.primary().head, 10, "cursor shifts along, doesn't move to the end of an edit");
        e.undo();
        assert_eq!(e.text(), "fn  a(){x}", "one undo step");
    }

    #[test]
    fn newline_keeps_indent() {
        let mut e = Editor::from_text("    foo");
        e.move_line_end(false);
        e.newline("  ");
        assert_eq!(e.text(), "    foo\n    ");
    }

    #[test]
    fn markdown_toggles_wrap_and_unwrap() {
        // `|` = cursor, `[..]` = selection.
        let run = |text: &str, sel: Range<usize>, marker: &str| {
            let mut e = Editor::from_text(text);
            e.select(sel.start, sel.end);
            e.toggle_markdown(marker);
            let s = e.primary();
            let (a, b) = (s.range().start, s.range().end);
            let t = e.text();
            let at = |i: usize| t.char_indices().nth(i).map_or(t.len(), |(b, _)| b);
            if a == b { format!("{}|{}", &t[..at(a)], &t[at(a)..]) } else { format!("{}[{}]{}", &t[..at(a)], &t[at(a)..at(b)], &t[at(b)..]) }
        };
        assert_eq!(run("a foo b", 2..5, "**"), "a **[foo]** b");
        assert_eq!(run("a **foo** b", 4..7, "**"), "a [foo] b", "markers outside the selection");
        assert_eq!(run("a **foo** b", 2..9, "**"), "a [foo] b", "markers inside the selection");
        assert_eq!(run("a foo b", 3..3, "*"), "a *f|oo* b", "cursor inside a word");
        assert_eq!(run("a *foo* b", 4..4, "*"), "a f|oo b");
        assert_eq!(run("a ", 2..2, "~~"), "a ~~|~~");
        assert_eq!(run("a ~~~~", 4..4, "~~"), "a |", "empty pair is removed");
        assert_eq!(run("ünï", 0..3, "**"), "**[ünï]**");
    }

    #[test]
    fn markdown_lists_continue_on_enter() {
        let enter = |text: &str| {
            let mut e = Editor::new(Buffer::from_text(text), Some("a.md".into()));
            e.move_doc_end(false);
            e.newline("  ");
            e.text()
        };
        assert_eq!(enter("- one"), "- one\n- ");
        assert_eq!(enter("  * a"), "  * a\n  * ");
        assert_eq!(enter("9. nine"), "9. nine\n10. ");
        assert_eq!(enter("1) a"), "1) a\n2) ");
        assert_eq!(enter("- [x] done"), "- [x] done\n- [ ] ");
        assert_eq!(enter("> > quote"), "> > quote\n> > ");
        // Empty item: the list ends.
        assert_eq!(enter("- a\n- "), "- a\n");
        assert_eq!(enter("- a\n- [ ] "), "- a\n");
        // Not a list.
        assert_eq!(enter("---"), "---\n");
        assert_eq!(enter("**bold**"), "**bold**\n");
        assert_eq!(enter("2024. year"), "2024. year\n2025. ");
        // Doesn't apply outside Markdown.
        let mut e = Editor::new(Buffer::from_text("- a"), Some("a.txt".into()));
        e.move_doc_end(false);
        e.newline("  ");
        assert_eq!(e.text(), "- a\n");
    }

    #[test]
    fn toggle_line_comment_per_language() {
        let all = |file: &str, text: &str| {
            let mut e = Editor::new(Buffer::from_text(text), Some(file.into()));
            e.select_all();
            e.toggle_line_comment();
            let once = e.text();
            e.toggle_line_comment();
            (once, e.text())
        };
        // Markers at the smallest indentation, empty lines skipped; a second toggle restores the text.
        let src = "fn a() {\n    x();\n\n}";
        assert_eq!(all("a.rs", src), ("// fn a() {\n//     x();\n\n// }".into(), src.into()));
        let src = "  a: 1\n    b: 2";
        assert_eq!(all("a.yaml", src), ("  # a: 1\n  #   b: 2".into(), src.into()));
        assert_eq!(all("a.sql", "select 1").0, "-- select 1");
        assert_eq!(all(".env.local", "A=1\nexport B=2").0, "# A=1\n# export B=2");
        // Without line comments: wrapped in a block comment.
        let src = "a {\n  color: red;\n}";
        assert_eq!(all("a.css", src), ("/* a {\n  color: red;\n} */".into(), src.into()));
        // Embedded language: `<script>` in HTML uses `//`, the rest `<!-- -->`.
        let mut e = Editor::new(Buffer::from_text("<p>x</p>\n<script>\nlet a;\n</script>"), Some("a.html".into()));
        e.toggle_line_comment();
        e.set_cursor(e.text().find("let").unwrap());
        e.toggle_line_comment();
        assert_eq!(e.text(), "<!-- <p>x</p> -->\n<script>\n// let a;\n</script>");
        // Partly commented already: everything gets commented; cursors shift along.
        let mut e = Editor::new(Buffer::from_text("# a\nb"), Some("a.py".into()));
        e.set_cursor(5);
        e.toggle_line_comment();
        assert_eq!((e.text().as_str(), e.primary().head), ("# a\n# b", 7));
        e.select_all();
        e.toggle_line_comment();
        assert_eq!(e.text(), "a\nb");
        // Without a known language: unchanged.
        assert_eq!(all("a.txt", "x").0, "x");
    }

    #[test]
    fn newline_indents_after_open_bracket() {
        let mut e = Editor::from_text("  f() {");
        e.move_line_end(false);
        e.newline("  ");
        assert_eq!(e.text(), "  f() {\n    ");

        let mut e = Editor::from_text("  g()");
        e.set_cursor(4);
        e.newline("  ");
        assert_eq!(e.text(), "  g(\n    \n  )");
        assert_eq!(e.buffer().offset_to_point(e.primary().head), (1, 4), "cursor on the middle line");

        let mut e = Editor::new(Buffer::from_text("if x:"), Some("a.py".into()));
        e.move_line_end(false);
        e.newline("    ");
        assert_eq!(e.text(), "if x:\n    ");
    }

    #[test]
    fn closing_bracket_outdents_to_its_opener() {
        let mut e = Editor::from_text("  a {\n      ");
        e.move_doc_end(false);
        e.insert("}");
        assert_eq!(e.text(), "  a {\n  }");
        e.insert("}");
        assert_eq!(e.text(), "  a {\n  }}", "not a blank line: typed normally");
    }

    #[test]
    fn bracket_pairs_with_and_without_grammar() {
        let mut plain = Editor::from_text("f(a[1])");
        plain.set_cursor(2); // after `(`
        assert_eq!(plain.bracket_pair(), Some((1, 6)));
        plain.set_cursor(6); // before `)`, after `]`: left takes precedence
        assert_eq!(plain.bracket_pair(), Some((3, 5)));

        let mut rust = Editor::new(Buffer::from_text("f(a, \"(\")"), Some("a.rs".into()));
        rust.set_cursor(2);
        assert_eq!(rust.bracket_pair(), Some((1, 8)));
        rust.jump_to_bracket();
        assert_eq!(rust.primary().head, 8);
        rust.set_cursor(7); // after `(` inside a string
        assert_eq!(rust.bracket_pair(), None, "brackets in strings are ignored");
    }

    #[test]
    fn bracket_levels_use_char_offsets() {
        let rust = Editor::new(Buffer::from_text("// é\nf(g[1]);"), Some("a.rs".into()));
        assert_eq!(rust.bracket_levels(5..13), [(6, Some(0)), (8, Some(1)), (10, Some(1)), (11, Some(0))]);
        assert!(Editor::from_text("f(1)").bracket_levels(0..4).is_empty(), "without a grammar");
    }

    #[test]
    fn highlights_use_char_offsets() {
        let e = Editor::new(Buffer::from_text("// é\nfn x() {}"), Some("a.rs".into()));
        let spans = e.highlights(0..e.buffer().len_chars());
        assert!(spans.contains(&(0..4, "source.rust comment")));
        assert!(spans.contains(&(5..7, "source.rust keyword")));
        assert!(Editor::from_text("fn").highlights(0..2).is_empty());
    }

    #[test]
    fn expand_and_shrink_selection() {
        let src = "fn f() { g(ab, c); }";
        let mut e = Editor::new(Buffer::from_text(src), Some("a.rs".into()));
        let selected = |e: &Editor| {
            let r = e.primary().range();
            e.buffer().slice(r.start, r.end)
        };
        e.set_cursor(src.find("ab").unwrap() + 2); // exactly right of a word
        let mut steps = Vec::new();
        for _ in 0..7 {
            e.expand_selection();
            steps.push(selected(&e));
        }
        assert_eq!(steps, ["ab", "ab, c", "(ab, c)", "g(ab, c)", "g(ab, c);", "{ g(ab, c); }", src]);
        e.shrink_selection();
        e.shrink_selection();
        assert_eq!(selected(&e), "g(ab, c);");
        // Selection changed another way: history dropped, Shrink does nothing.
        e.set_cursor(0);
        e.shrink_selection();
        assert!(e.primary().is_empty());

        // Without a grammar: word, line, whole document; each cursor on its own.
        let mut e = Editor::from_text("aa bb
cc");
        e.set_cursor(1);
        e.add_cursor(7);
        e.expand_selection();
        assert_eq!(e.selections().iter().map(|s| s.range()).collect::<Vec<_>>(), [0..2, 6..8]);
        // Line "cc" equals its word, so straight to the whole document, merged.
        e.expand_selection();
        assert_eq!(e.selections().iter().map(|s| s.range()).collect::<Vec<_>>(), [0..8]);
    }

    #[test]
    fn symbols_use_char_offsets() {
        let e = Editor::new(Buffer::from_text("// é
fn x() {}"), Some("a.rs".into()));
        let s = &e.symbols()[0];
        assert_eq!((s.name.as_str(), s.name_range.clone(), s.range.clone()), ("x", 8..9, 5..14));
        assert!(Editor::from_text("fn x() {}").symbols().is_empty());
    }

    #[test]
    fn symbols_job_runs_on_snapshot_in_other_thread() {
        let mut e = Editor::new(Buffer::from_text("// é\nfn x() {}"), Some("a.rs".into()));
        let job = e.symbols_job().unwrap();
        // Text changed after the job was created: the job still uses the text from when it was created.
        e.set_cursor(0);
        e.insert("fn y() {}\n");
        let names = |s: Vec<syntax::Symbol>| s.into_iter().map(|s| (s.name, s.range)).collect::<Vec<_>>();
        assert_eq!(names(std::thread::spawn(job).join().unwrap()), [("x".to_string(), 5..14)]);
        assert_eq!(names(e.symbols()), [("y".to_string(), 0..9), ("x".to_string(), 15..24)]);
    }

    #[test]
    fn folding_hides_lines_and_follows_edits() {
        let mut e = Editor::from_text("a\n  b\n  c\nd\n  e");
        e.set_cursor(5); // on "b"
        e.fold();
        assert_eq!(e.fold_map(), FoldMap::new(vec![(0, 2)]));
        assert_eq!(e.primary().head, 1, "cursor moves to the end of the header");

        e.move_down(false);
        assert_eq!(e.buffer().offset_to_point(e.primary().head), (3, 1), "moves down past the fold");
        e.move_left(false);
        e.move_left(false);
        assert_eq!(e.primary().head, 1, "back to the header, not into the fold");

        e.set_cursor(0);
        e.insert("x\n");
        assert_eq!(e.fold_map(), FoldMap::new(vec![(1, 3)]), "fold shifts along");
        e.insert("z");
        assert_eq!(e.fold_map(), FoldMap::new(vec![(1, 3)]), "typing on the header stays folded");

        e.fold_all();
        assert_eq!(e.fold_map(), FoldMap::new(vec![(1, 3), (4, 5)]));
        let end = e.buffer().len_chars();
        e.set_cursor(end);
        assert_eq!(e.fold_map(), FoldMap::new(vec![(1, 3)]), "cursor enters the fold: unfolded");
        e.toggle_fold(1);
        assert_eq!(e.fold_map(), FoldMap::default());
    }

    #[test]
    fn linked_editing_mirrors_tag_names() {
        let mut e = Editor::from_text("<div></div>");
        e.set_cursor(4);
        e.set_linked_ranges(e.version(), vec![1..4, 7..10]);
        e.insert("x");
        assert_eq!((e.text().as_str(), ranges(&e)), ("<divx></divx>", vec![5..5]));
        e.select(1, 5);
        e.insert("p");
        assert_eq!(e.text(), "<p></p>", "replaces the whole name");
        assert_eq!(e.linked_ranges(), vec![1..2, 5..6]);
        e.undo();
        assert_eq!(e.text(), "<divx></divx>", "one undo step");
        e.set_cursor(2);
        e.set_linked_ranges(e.version(), vec![1..5, 8..12]);
        e.insert(" ");
        assert_eq!(e.text(), "<d ivx></divx>", "a space stops linked editing");
        assert!(e.linked_ranges().is_empty());
        e.set_linked_ranges(e.version() + 1, vec![1..2, 5..6]);
        assert!(e.linked_ranges().is_empty(), "stale version is ignored");
    }

    #[test]
    fn server_fold_regions_and_levels() {
        let mut e = Editor::from_text("fn a() {\n    x\n    y\n}\nfn b() {\n    z\n}");
        assert!(e.is_foldable(0) && !e.is_foldable(3), "without a server: indentation");
        let region = |start, end| FoldRegion { start, end, kind: FoldKind::Other };
        e.set_fold_regions(e.version(), vec![region(0, 3), region(1, 2), region(4, 6)]);
        assert!(e.is_foldable(1));
        e.set_cursor(0);
        e.fold_level(1);
        assert_eq!(e.fold_map(), FoldMap::new(vec![(4, 6)]), "region containing the cursor is not folded");
        e.fold_level(2);
        assert_eq!(e.fold_map(), FoldMap::new(vec![(1, 2), (4, 6)]));
        e.unfold_all_except_selected();
        e.toggle_fold_at_cursor();
        assert_eq!(e.fold_map(), FoldMap::new(vec![(0, 3)]));
        e.set_cursor(e.text().len());
        e.insert("!");
        assert!(!e.is_foldable(1), "other version: back to indentation");
    }

    #[test]
    fn wrapped_lines_move_per_display_row() {
        // `aaaa bbbb cccc` wrapped at columns 5 and 10, continuation rows indented 2 columns.
        let mut e = Editor::from_text("aaaa bbbb cccc\nxy");
        e.set_wrap_map(Rc::new(WrapMap::new([(0, vec![Break { col: 5, indent: 2 }, Break { col: 10, indent: 2 }])])));
        e.set_cursor(2);
        e.move_down(false);
        assert_eq!(e.primary().head, 5, "display column 2 on a row indented by 2 = row start");
        e.move_down(false);
        assert_eq!(e.primary().head, 10);
        e.move_down(false);
        assert_eq!(e.primary().head, 17, "next row is line 1, clamped to its end");
        e.move_up(false);
        assert_eq!(e.primary().head, 10, "goal column is remembered");

        // End: end of the row (at the break point, upstream), End again: end of the line.
        e.set_cursor(1);
        e.move_line_end(false);
        assert_eq!((e.primary().head, e.primary().upstream()), (5, true));
        e.move_down(false);
        assert_eq!((e.primary().head, e.primary().upstream()), (8, false), "down from the end of row 0 = display column 5");
        e.set_cursor(1);
        e.move_line_end(false);
        e.move_line_end(false);
        assert_eq!((e.primary().head, e.primary().upstream()), (14, false));

        // Home in the middle of a continuation row: row start, then normal Home (line indentation).
        e.set_cursor(12);
        e.move_line_start(false);
        assert_eq!(e.primary().head, 10);
        e.move_line_start(false);
        assert_eq!(e.primary().head, 0);

        e.set_cursor(7);
        e.add_cursor_above();
        assert_eq!(e.selections().iter().map(|s| s.head).collect::<Vec<_>>(), [4, 7], "new cursor on the row above");

        e.insert("z");
        assert!(e.display_map().wraps.is_empty(), "text changed: old break points not used");
    }

    #[test]
    fn vertical_movement_remembers_goal_column() {
        let mut e = Editor::from_text("abcdef\nab\nabcdef");
        e.set_cursor(5);
        e.move_down(false);
        assert_eq!(e.primary().head, 9);
        e.move_down(false);
        assert_eq!(e.buffer().offset_to_point(e.primary().head), (2, 5));
    }

    #[test]
    fn selection_replace_and_cut() {
        let mut e = Editor::from_text("hello world");
        e.set_cursor(0);
        e.move_word_right(true);
        assert_eq!(e.selected_text(), "hello");
        assert_eq!(e.cut(), "hello");
        assert_eq!(e.text(), " world");
        e.select_all();
        e.insert("x");
        assert_eq!(e.text(), "x");
    }

    #[test]
    fn overlapping_cursors_merge() {
        let mut e = Editor::from_text("abc");
        e.set_cursor(1);
        e.add_cursor(1);
        assert_eq!(e.selections().len(), 1);
        e.add_cursor(2);
        e.move_doc_end(false);
        assert_eq!(e.selections().len(), 1);
    }

    #[test]
    fn map_offset_through_edits() {
        // "abcdef": replace "bc" (1..3) with "X", insert "YY" at 5.
        let edits = [(1..3, 1), (5..5, 2)];
        assert_eq!(map_offset(0, &edits), 0);
        assert_eq!(map_offset(1, &edits), 1, "exactly at the range start: doesn't shift");
        assert_eq!(map_offset(2, &edits), 2, "inside a deleted range: to the end of the replacement");
        assert_eq!(map_offset(4, &edits), 3);
        assert_eq!(map_offset(5, &edits), 4, "at the insertion point: stays before the new text");
        assert_eq!(map_offset(6, &edits), 7);
    }

    #[test]
    fn find_and_replace_all_is_one_undo_step() {
        let mut e = Editor::from_text("a1 b22\nc3");
        let q = Query::new(r"\d+", true, false, true).unwrap();
        assert_eq!(e.find_all(&q), vec![1..2, 4..6, 8..9]);
        assert_eq!(e.replace_all(&Query::new(r"(\w)(\d+)", true, false, true).unwrap(), "$2$1"), 3);
        assert_eq!(e.text(), "1a 22b\n3c");
        e.undo();
        assert_eq!(e.text(), "a1 b22\nc3");
    }

    #[test]
    fn replace_all_with_many_matches_keeps_colors_and_brackets_right() {
        let mut e = Editor::new(Buffer::from_text(&"f([a1]); // a1\n".repeat(BULK_EDITS + 8)), Some("a.rs".into()));
        let all = |e: &Editor| (e.highlights(0..e.buffer().len_chars()), e.bracket_levels(0..e.buffer().len_chars()));
        all(&e);
        assert_eq!(e.replace_all(&Query::new("[a1", false, false, false).unwrap(), "{(b"), BULK_EDITS + 8);
        assert_eq!(all(&e), all(&Editor::new(Buffer::from_text(&e.text()), Some("a.rs".into()))));
    }

    #[test]
    fn reload_replaces_text_and_marks_saved() {
        let mut e = Editor::from_text("hello");
        e.set_cursor(1);
        e.reload("hi there\r\n");
        assert_eq!(e.text(), "hi there\n");
        assert!(!e.is_dirty());
        assert_eq!(e.buffer().to_text(), "hi there\r\n", "line ending follows the new file");
        assert_eq!(e.primary().head, 1, "cursor doesn't jump");
        e.undo();
        assert_eq!(e.text(), "hello");
    }

    #[test]
    fn reload_follows_bom_on_disk() {
        let mut e = Editor::from_text("hello");
        e.reload("\u{feff}hello");
        assert_eq!(e.buffer().to_text(), "\u{feff}hello", "BOM added on disk is not dropped");
        e.reload("hello");
        assert_eq!(e.buffer().to_text(), "hello", "BOM removed on disk is not added back");
    }

    #[test]
    fn views_share_text_but_not_selections() {
        let mut a = Editor::from_text("hello world");
        let mut b = a.new_view();
        assert_eq!(a.view_count(), 2);
        assert!(a.same_document(&b));

        b.set_cursor(6); // before "world"
        a.set_cursor(0);
        a.insert("> ");
        assert_eq!(b.text(), "> hello world");
        assert_eq!(b.primary().head, 8, "the other editor's cursor shifts along");
        assert!(b.is_dirty());

        b.select_all();
        b.insert("x");
        assert_eq!(a.primary().head, 1, "cursor whose text was deleted is clamped");

        a.undo();
        assert_eq!(b.text(), "> hello world");
        b.undo();
        assert_eq!(a.text(), "hello world");
        assert!(a.primary().head <= a.buffer().len_chars());

        a.mark_saved("x.txt".into());
        assert_eq!(b.path(), Some("x.txt".into()));
        b.insert("!");
        a.set_path("y.rs".into());
        assert_eq!((b.path(), b.is_dirty()), (Some("y.rs".into()), true), "rename doesn't save");
        assert_eq!(a.language().map(|l| l.name), Some("Rust"), "language follows the new extension");
        drop(b);
        assert_eq!(a.view_count(), 1);
    }

    #[test]
    fn undo_and_reload_reparse_incrementally_like_fresh_parse() {
        // Undo/redo/reload record the changed range to the parser (not a full parse); the
        // highlight result must equal a document parsed from scratch.
        let path = || Some(PathBuf::from("a.rs"));
        let fresh = |e: &Editor| {
            let len = e.buffer().len_chars();
            (e.highlights(0..len), Editor::new(Buffer::from_text(&e.text()), path()).highlights(0..len))
        };
        let mut e = Editor::new(Buffer::from_text("fn a() {\n    let x = 1;\n}\n"), path());
        e.highlights(0..1);
        e.set_cursor(12);
        e.insert("\"s");
        e.set_cursor(0);
        e.insert("// c\n");
        let (got, want) = fresh(&e);
        assert_eq!(got, want);
        e.undo();
        let (got, want) = fresh(&e);
        assert_eq!(got, want, "after undo");
        e.undo();
        e.redo();
        let (got, want) = fresh(&e);
        assert_eq!(got, want, "after redo");
        e.reload("struct S;\nfn a() {\n    let x = \"q\";\n}\n");
        let (got, want) = fresh(&e);
        assert_eq!(got, want, "after reload");
        assert_eq!(e.text(), "struct S;\nfn a() {\n    let x = \"q\";\n}\n");
    }

    /// Rust text over `BACKGROUND_PARSE_BYTES` in size, so `parse_job` applies.
    fn big_rust() -> String {
        "fn a(x: u32) -> &'static str {\n    \"s\" // c\n}\n".repeat(BACKGROUND_PARSE_BYTES / 40 + 1)
    }

    #[test]
    fn background_parse_matches_sync_parse() {
        let path = || Some(PathBuf::from("a.rs"));
        let text = big_rust();
        let e = Editor::new(Buffer::from_text(&text), path());
        let (version, job) = e.parse_job().expect("large document is parsed on another thread");
        assert!(e.parse_pending());
        assert!(e.highlights(0..200).is_empty(), "no synchronous parse while pending");
        assert!(e.parse_job().is_none(), "job isn't created twice");
        let parsed = std::thread::spawn(job).join().unwrap();
        assert!(e.finish_parse(version, parsed));
        assert!(!e.parse_pending());
        let len = e.buffer().len_chars();
        let want = Editor::new(Buffer::from_text(&text), path()).highlights(0..len);
        assert!(!want.is_empty());
        assert_eq!(e.highlights(0..len), want);
        assert!(Editor::new(Buffer::from_text("fn a() {}"), path()).parse_job().is_none(), "small document stays synchronous");
    }

    #[test]
    fn edit_while_background_parse_pending_discards_job() {
        let path = || Some(PathBuf::from("a.rs"));
        let mut e = Editor::new(Buffer::from_text(&big_rust()), path());
        let (version, job) = e.parse_job().unwrap();
        e.set_cursor(0);
        e.insert("struct S;\n");
        assert!(!e.parse_pending(), "an edit cancels the job");
        let len = e.buffer().len_chars();
        let want = Editor::new(Buffer::from_text(&e.text()), path()).highlights(0..len);
        assert_eq!(e.highlights(0..len), want, "synchronous parse after an edit");
        // A job result for old text arrives late: discarded, the current tree is kept.
        assert!(!e.finish_parse(version, job()));
        assert_eq!(e.highlights(0..len), want);
        assert!(e.parse_job().is_none(), "tree already exists");
    }
}
