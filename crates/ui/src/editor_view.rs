//! GPUI view for one `editor::Editor`: draws only the visible lines (with
//! syntax highlighting and folds), cursors/selections, a gutter with line numbers + fold chevrons,
//! mouse, scrolling (overview scrollbar with search-result and cursor markers, plus a minimap),
//! indent guides, word wrap (`wrap.rs`: long lines are split into several display rows), and
//! text input (including IME). The text cursor glides smoothly when moved by the keyboard and blinks
//! with a fade; mouse wheel scrolling is smoothed too.

use std::cell::{Cell, Ref, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use editor::{AutoClose, Buffer, DisplayMap, Editor, FoldMap, Query, TypingOptions, WrapMap};
use gpui::{
    Anchor, AnyElement, App, BorderStyle, Bounds, ClipboardItem, ContentMask, Context, CursorStyle, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, Font, FontFeatures, FontStyle, FontWeight,
    GlobalElementId, HighlightStyle, Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId, MouseButton, MouseDownEvent,
    MouseMoveEvent, Pixels, Point, ScrollDelta, ScrollEvent, ShapedLine, Style, StyledText, Task, TextAlign, TextRun,
    StrikethroughStyle, TransformationMatrix, UTF16Selection, UnderlineStyle, Window, actions, anchored, deferred, div, fill, font, outline, point, prelude::*, px, quad,
    relative, rgba, size,
};
use settings::Settings;
use theme::Theme;

use crate::anim::{self, Tween};
use suggest_memory::{Candidate, memory};
pub(crate) use suggest_memory::save as save_suggest_memory;
use crate::icons::{Icon, icon};

actions!(
    editor,
    [
        MoveLeft,
        MoveRight,
        MoveUp,
        MoveDown,
        MoveWordLeft,
        MoveWordRight,
        MoveLineStart,
        MoveLineEnd,
        MoveDocStart,
        MoveDocEnd,
        PageUp,
        PageDown,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        SelectWordLeft,
        SelectWordRight,
        SelectLineStart,
        SelectLineEnd,
        SelectDocStart,
        SelectDocEnd,
        SelectAll,
        AddCursorAbove,
        AddCursorBelow,
        /// Ctrl+D: select the word at the cursor, then add a selection at the next occurrence.
        AddSelectionToNextMatch,
        /// Ctrl+Shift+L: select all occurrences.
        SelectAllMatches,
        MoveLinesUp,
        MoveLinesDown,
        CopyLinesUp,
        CopyLinesDown,
        DeleteLines,
        /// Ctrl+L: select the whole line, repeated adds one more line.
        ExpandLineSelection,
        InsertLineAfter,
        InsertLineBefore,
        IndentLines,
        OutdentLines,
        ToggleBlockComment,
        TransformToUppercase,
        TransformToLowercase,
        TransformToTitlecase,
        TransformToSnakecase,
        TransformToCamelcase,
        TransformToPascalcase,
        TransformToKebabcase,
        SortLinesAscending,
        ReverseLines,
        DeleteDuplicateLines,
        DuplicateSelection,
        /// Ctrl+Shift+Alt+arrow/PageUp/PageDown: column (box) selection from the keyboard.
        ColumnSelectUp,
        ColumnSelectDown,
        ColumnSelectLeft,
        ColumnSelectRight,
        ColumnSelectPageUp,
        ColumnSelectPageDown,
        SortLinesDescending,
        JoinLines,
        TrimTrailingWhitespace,
        /// Ctrl+U: the selection before the last selection change.
        CursorUndo,
        /// Ctrl+↑/↓: scroll one line without moving the cursor.
        ScrollLineUp,
        ScrollLineDown,
        CollapseCursors,
        Backspace,
        Delete,
        DeleteWordLeft,
        DeleteWordRight,
        DeleteAllLeft,
        DeleteAllRight,
        Newline,
        /// Shift+Enter: new line, also in multi-line inputs (Enter there submits).
        LineBreak,
        Tab,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
        Fold,
        Unfold,
        FoldAll,
        UnfoldAll,
        ToggleFold,
        FoldRecursively,
        UnfoldRecursively,
        FoldLevel1,
        FoldLevel2,
        FoldLevel3,
        FoldLevel4,
        FoldLevel5,
        FoldLevel6,
        FoldLevel7,
        FoldAllBlockComments,
        FoldAllMarkerRegions,
        UnfoldAllMarkerRegions,
        FoldAllExcept,
        UnfoldAllExcept,
        JumpToBracket,
        ExpandSelection,
        ShrinkSelection,
        /// Developer: Inspect Editor Tokens and Scopes (panel with the TextMate scope at the cursor).
        InspectTokens,
        /// Markdown bold/italic/strikethrough (Ctrl+B/Ctrl+I/Alt+S in Markdown files).
        ToggleBold,
        ToggleItalic,
        ToggleStrikethrough,
        /// Ctrl+/: line comment for the language at the cursor.
        ToggleLineComment,
        /// Alt+Z: word wrap for this document on/off, overriding `editor.wordWrap` while open.
        ToggleWordWrap,
        // Language server features: handled by `Workspace` (actions bubble up from the focused editor).
        GoToDefinition,
        /// Ctrl+Shift+F2: linked editing at the cursor even when `editor.linkedEditing` is off.
        StartLinkedEditing,
        GoToDeclaration,
        GoToTypeDefinition,
        GoToImplementation,
        ShowHover,
        TriggerSuggest,
        RenameSymbol,
        FormatDocument,
        FormatSelection,
        FindReferences,
        TriggerParameterHints,
        QuickFix,
        RunCodeLens,
        Outdent,
        /// Right-click in an input (single-line or composer): Undo/Cut/Copy/Paste menu at the mouse
        /// position, opened by `Workspace`. Done via an action so inputs owned by other views (picker, Settings,
        /// Claude Code) are covered without subscribing to events one by one.
        InputContextMenu,
    ]
);

/// Diagnostic severity. Hints are not underlined; only their tags (faded, struck through) and
/// their message on hover are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

/// Diagnostic from a language server in document char offsets.
// ponytail: ranges are shifted along with edits (`EditorView::refresh_decorations`), but several
// edits between two renders are merged into one range and diagnostics inside it disappear until
// the server resends them.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Diagnostic {
    pub(crate) range: Range<usize>,
    pub(crate) severity: Severity,
    pub(crate) message: String,
    /// `DiagnosticTag.Unnecessary`: the text is faded (unused code).
    pub(crate) unnecessary: bool,
    /// `DiagnosticTag.Deprecated`: the text is struck through.
    pub(crate) deprecated: bool,
}

/// Inlay hint from a language server: faint text inserted between characters.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Inlay {
    /// Char offset where the hint is inserted (before the character at this offset).
    pub(crate) offset: usize,
    /// Label including its padding spaces.
    pub(crate) text: String,
    /// The hint sticks to the previous character (types: `x: i32`), so a cursor at `offset` is shown
    /// before the hint; otherwise (parameter names) the cursor is shown after it.
    pub(crate) attach_left: bool,
    /// Hint tooltip and label parts (markdown/text), shown when the mouse is over the hint.
    pub(crate) tooltip: String,
    /// Label parts pointing at a location: byte range in `text`, file, and LSP range.
    /// Ctrl+click opens it.
    pub(crate) links: Vec<(Range<usize>, std::path::PathBuf, serde_json::Value)>,
    /// Color swatch (`editor.colorDecorators`, from `textDocument/documentColor`) before color
    /// text, not a text hint. Its list is replaced separately from inlay hints (`set_colors`).
    pub(crate) color: Option<Hsla>,
}

/// Text where the color swatch sits: one em, the swatch is drawn over it.
pub(crate) const COLOR_BOX: &str = "\u{2003}";

/// Shift the inlay at `offset` along with one edit (`old` in the old text replaced by `new`); `None` if
/// the offset is inside the replaced text. Text inserted exactly at its offset pushes
/// `attach_left` hints to the right (the identifier on its left grows longer); other hints stay.
fn shift_offset(offset: usize, attach_left: bool, old: &Range<usize>, new: &Range<usize>) -> Option<usize> {
    match offset {
        o if o < old.start => Some(o),
        o if o == old.start && (!old.is_empty() || !attach_left) => Some(o),
        o if o >= old.end => Some(o - old.end + new.end),
        _ => None,
    }
}

/// Semantic token from a language server, a char offset range in the document.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SemanticToken {
    pub(crate) range: Range<usize>,
    /// TextMate scope for its color (`None`: only the `mutable` modifier).
    pub(crate) scope: Option<&'static str>,
    /// Mutable variable/parameter: underlined if the theme underlines
    /// `markup.underline` (like rust-analyzer in VS Code).
    pub(crate) mutable: bool,
}

/// Code lens from a language server: small commands in an extra row above a document line.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CodeLens {
    /// Start of the line where the lens is shown (char offset).
    pub(crate) offset: usize,
    /// Title and LSP `Command` of each command, in display order.
    pub(crate) items: Vec<(String, serde_json::Value)>,
}

/// Old line drawn in a diff zone (inline mode): display text, syntax scopes and change
/// highlights per byte range of that text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ZoneLine {
    pub(crate) text: String,
    pub(crate) spans: Vec<(Range<usize>, &'static str)>,
    pub(crate) marks: Vec<Range<usize>>,
}

/// Editor decorations inside a diff tab (`DiffView`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct DiffDecor {
    /// Zones above document lines: (line, content of each of its rows; `None` = a filler row so
    /// it lines up with the other side). Line = number of document lines for a zone after the last line.
    pub(crate) zones: Vec<(usize, Vec<Option<ZoneLine>>)>,
    /// Changed lines, and per-character highlights: (line, char column range).
    pub(crate) lines: Vec<usize>,
    pub(crate) marks: Vec<(usize, Range<usize>)>,
    /// Old side (removed color) or new side (added color).
    pub(crate) removed: bool,
}

/// Extra row above a document line: a code lens, or row `k` of diff zone `z` (see
/// [`DiffDecor::zones`]).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Extra {
    Lens,
    Zone(usize, usize),
}

/// Sticky scroll headers, from outer to inner: (header line, y in rows relative to the top edge
/// of the editor). `top` = topmost visible row (may be fractional), `line_at(row)` = the line at that
/// row, `end_row(line)` = the row after that line's last row. Slot i holds the next outermost
/// region containing the line at that slot's top edge whose header has already scrolled past; a header
/// is pushed up when the last line of its region passes, like VS Code.
// ponytail: regions come from fold ranges (server or indentation), not the symbol outline like
// VS Code's default (`editor.stickyScroll.defaultModel: outlineModel`); comments and imports are skipped.
fn sticky_headers(regions: &[editor::FoldRegion], max: usize, top: f32, line_at: impl Fn(usize) -> usize, end_row: impl Fn(usize) -> f32) -> Vec<(usize, f32)> {
    use editor::FoldKind;
    let mut out = Vec::new();
    let mut prev: Option<usize> = None;
    for i in 0..max {
        let line = line_at((top + i as f32).floor() as usize);
        let next = regions
            .iter()
            .filter(|r| matches!(r.kind, FoldKind::Other | FoldKind::Region) && r.start < line && line <= r.end && prev.is_none_or(|p| r.start > p))
            .min_by_key(|r| r.start);
        let Some(r) = next else { break };
        prev = Some(r.start);
        out.push((r.start, (i as f32).min(end_row(r.end) - top - 1.)));
    }
    out
}

/// The first row whose marker lands earliest at a pixel after `y` (relative to the top of a
/// track `height` tall for `rows` rows), minus one so float rounding doesn't
/// skip markers. The marker of row `r` is at `floor(height * r / rows)`.
fn next_marker_row(y: Pixels, height: Pixels, rows: usize) -> usize {
    let row = (f32::from(y + px(1.)) / f32::from(height).max(1.) * rows as f32).ceil() as usize;
    row.saturating_sub(1)
}

/// One shaped sticky scroll line.
struct StickyLine {
    index: usize,
    slot: usize,
    y: Pixels,
    shaped: LineShape,
    number: Option<ShapedLine>,
}

/// Display rows: document lines not hidden by folds (one row, or more if
/// word-wrapped), plus diff zone rows and one code lens row above their lines.
struct Rows {
    map: DisplayMap,
    /// (line below it, kind), sorted by line; zones come before the lens of the same line. Line =
    /// `lines` for a zone after the last line.
    extra: Vec<(usize, Extra)>,
    /// Number of document lines.
    lines: usize,
}

impl Rows {
    /// `lens`: lines with code lenses; `zones`: (line, row count) of diff zones.
    fn new(map: DisplayMap, mut lens: Vec<usize>, zones: &[(usize, usize)], lines: usize) -> Self {
        lens.sort_unstable();
        lens.dedup();
        let shown = |l: usize| l >= lines || map.folds.header_of(l) == l;
        let mut extra: Vec<(usize, Extra)> =
            zones.iter().enumerate().filter(|(_, (l, _))| shown(*l)).flat_map(|(z, &(l, n))| (0..n).map(move |k| (l.min(lines), Extra::Zone(z, k)))).collect();
        extra.extend(lens.into_iter().filter(|&l| shown(l)).map(|l| (l, Extra::Lens)));
        extra.sort_by_key(|(l, _)| *l);
        Self { map, extra, lines }
    }

    /// First text row of line `line` (after its extra rows); hidden lines use their
    /// header's row.
    fn line_to_row(&self, line: usize) -> usize {
        self.map.line_to_row(line) + self.extra.partition_point(|&(l, _)| l <= line)
    }

    /// Row where `offset` is drawn (segments of wrapped lines are counted).
    fn offset_row(&self, buffer: &Buffer, offset: usize, upstream: bool) -> usize {
        let (line, col) = buffer.offset_to_point(offset.min(buffer.len_chars()));
        let seg = match self.map.folds.header_of(line) == line {
            true => self.map.wraps.segment(line, col, upstream),
            false => 0,
        };
        self.line_to_row(line) + seg
    }

    /// Line and its segment at `row`, and the extra row (above that line) if `row` is not
    /// a text row.
    fn row_to_line(&self, row: usize) -> (usize, usize, Option<Extra>) {
        // Extra row i is at row `line_to_row(line) + i`: strictly increasing, hence binary search
        // (called per visible row and per minimap row every frame; code lenses can number thousands).
        let extra_row = |i: usize| self.map.line_to_row(self.extra[i].0) + i;
        let (mut before, mut hi) = (0, self.extra.len());
        while before < hi {
            let mid = (before + hi) / 2;
            if extra_row(mid) < row { before = mid + 1 } else { hi = mid }
        }
        if let Some(&(l, extra)) = self.extra.get(before)
            && extra_row(before) == row
        {
            return (l.min(self.lines.saturating_sub(1)), 0, Some(extra));
        }
        let (line, seg) = self.map.row_to_line(row - before, self.lines);
        (line, seg, None)
    }

    fn row_count(&self) -> usize {
        self.map.row_count(self.lines) + self.extra.len()
    }

    /// First row belonging to `line`, including the extra rows above its text; past the last line: the end.
    fn line_top(&self, line: usize) -> usize {
        match line < self.lines {
            true => self.map.line_to_row(line) + self.extra.partition_point(|&(l, _)| l < line),
            false => self.row_count(),
        }
    }
}

/// Lines below a fold gliding to their new place.
const FOLD_SLIDE: Duration = Duration::from_millis(200);
/// The matching bracket pair lighting up when the cursor reaches it.
const BRACKET_FLASH: Duration = Duration::from_millis(420);
const BREAKPOINT_IN: Duration = Duration::from_millis(240);

/// Bracket pair of the last frame, its text version, and since when it is lit up.
#[derive(Clone, Copy)]
struct BracketSeen {
    pair: Option<(usize, usize)>,
    version: u64,
    since: Option<Instant>,
}

/// A fold command just ran: what was shown before it.
struct FoldTransition {
    before: FoldMap,
    /// Text version; typing ends the transition.
    version: u64,
    start: Instant,
    /// Rows on screen before the change; the hidden ones stay visible while the gap closes over them.
    ghosts: Rc<Vec<GhostRow>>,
}

struct GhostRow {
    line: usize,
    row: usize,
    x: Pixels,
    shaped: LineShape,
}

/// The region (header, last line) covering everything that differs between two fold states, and whether it
/// is now folded. `None` if several separate regions changed (Fold All): there is no single gap to animate.
fn fold_change(before: &FoldMap, after: &FoldMap) -> Option<(usize, usize, bool)> {
    let (old, new): (HashSet<_>, HashSet<_>) = (before.spans().iter().copied().collect(), after.spans().iter().copied().collect());
    let changed: Vec<(usize, usize)> = old.symmetric_difference(&new).copied().collect();
    let region = (changed.iter().map(|s| s.0).min()?, changed.iter().map(|s| s.1).max()?);
    changed.contains(&region).then(|| (region.0, region.1, new.contains(&region)))
}

/// Row where display row `row` is drawn during `slide`.
fn slid(slide: Option<FoldSlide>, row: usize) -> f32 {
    row as f32 + slide.filter(|s| row >= s.after).map_or(0., |s| s.shift)
}

/// One frame of a fold or unfold, in rows. The rows between the header and `edge` are the ones being covered
/// or uncovered.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FoldSlide {
    folding: bool,
    /// Last line of the region.
    last: usize,
    /// First row below the region in the new layout.
    after: usize,
    /// How far rows from `after` on are drawn from their final place.
    shift: f32,
    /// Row (fractional) where the region currently ends.
    edge: f32,
    /// Unfolding more than a screenful: the lines below are off screen in the new layout, so their ghosts
    /// are pushed down by this instead.
    push: Option<f32>,
}

impl FoldSlide {
    /// `old`/`new`: first row below the region before and after; `t`: eased progress 0..1.
    fn new(folding: bool, last: usize, old: usize, new: usize, screen: usize, t: f32) -> Option<Self> {
        let rows = old.abs_diff(new);
        if rows == 0 {
            return None;
        }
        let (moved, left) = (rows.min(screen) as f32, 1. - t);
        Some(match folding {
            true => Self { folding, last, after: new, shift: moved * left, edge: new as f32 + moved * left, push: None },
            false => {
                let whole = rows <= screen;
                Self { folding, last, after: new, shift: if whole { -moved * left } else { 0. }, edge: old as f32 + moved * t, push: (!whole).then_some(moved * t) }
            }
        })
    }
}

/// Semantic scope style from the theme; empty `color` = the tree-sitter color stays.
#[derive(Clone, Copy, Default)]
struct SemanticStyle {
    color: Option<Hsla>,
    italic: bool,
    bold: bool,
}

fn semantic_styles(theme: &Theme) -> HashMap<&'static str, SemanticStyle> {
    crate::workspace::semantic_scopes()
        .map(|scope| {
            let s = theme.token_style(scope);
            (scope, SemanticStyle { color: s.foreground.map(|c| rgba(c).into()), italic: s.italic, bold: s.bold })
        })
        .collect()
}

/// `0xRRGGBBAA` → `#RRGGBB` (alpha only written if not opaque).
fn hex(c: u32) -> String {
    if c & 0xff == 0xff { format!("#{:06X}", c >> 8) } else { format!("#{c:08X}") }
}

/// Contents of the Inspect Editor Tokens and Scopes panel, like VS Code: (label, value; lines separated by
/// `\n`), `None` = a separator line. `scope`: tree-sitter scopes at the token (language root first),
/// `semantic`: the semantic token there. Final color and style follow how `EditorView` draws:
/// the semantic token color overrides, its italic/bold adds.
fn inspect_rows(theme: &Theme, language: &str, scope: Option<&str>, semantic: Option<&SemanticToken>) -> Vec<Option<(&'static str, String)>> {
    let rules = scope.map(|s| theme.token_rules(s)).unwrap_or_default();
    let semantic_scope = semantic.and_then(|t| t.scope);
    let semantic_style = semantic_scope.map(|s| theme.token_style(s)).unwrap_or_default();
    let color = semantic_style.foreground.or(rules.foreground.as_ref().map(|(_, c)| *c)).unwrap_or(theme.color("editor.foreground"));
    let font_style = rules.font_style.as_ref().map(|(_, fs)| fs.as_str()).unwrap_or_default();
    let styles: Vec<&str> = [
        ("italic", font_style.contains("italic") || semantic_style.italic),
        ("bold", font_style.contains("bold") || semantic_style.bold),
        ("underline", font_style.contains("underline")),
    ]
    .into_iter()
    .filter_map(|(name, on)| on.then_some(name))
    .collect();
    let rule = |r: Option<(String, String)>, key: &str| match r {
        Some((selector, value)) => format!("{selector}\n{{ \"{key}\": \"{value}\" }}"),
        None => "No theme selector".to_string(),
    };
    let mut rows = vec![
        Some(("language", language.to_string())),
        Some(("foreground", hex(color))),
        Some(("font style", if styles.is_empty() { "-".to_string() } else { styles.join(" ") })),
        None,
    ];
    let semantic_row = match semantic {
        Some(t) => format!("{}{}", t.scope.unwrap_or("-"), if t.mutable { " (mutable)" } else { "" }),
        None => "No semantic token".to_string(),
    };
    rows.push(Some(("semantic token", semantic_row)));
    if let Some(s) = semantic_scope {
        rows.push(Some(("semantic rule", rule(theme.token_rules(s).foreground.map(|(sel, c)| (sel, hex(c))), "foreground"))));
    }
    rows.push(None);
    // Like VS Code: innermost scope at the top, language root at the bottom.
    let scopes = scope.map_or("No TextMate scope".to_string(), |s| s.rsplit(' ').collect::<Vec<_>>().join("\n"));
    rows.push(Some(("textmate scopes", scopes)));
    rows.push(Some(("foreground", rule(rules.foreground.map(|(sel, c)| (sel, hex(c))), "foreground"))));
    rows.push(Some(("fontStyle", rule(rules.font_style, "fontStyle"))));
    rows
}

fn shift_inlays(inlays: &mut Vec<Inlay>, old: &Range<usize>, new: &Range<usize>) {
    inlays.retain_mut(|i| shift_offset(i.offset, i.attach_left, old, new).map(|o| i.offset = o).is_some());
}

/// Shift semantic tokens along with one edit; tokens touched by the edit are dropped (their color falls back
/// to tree-sitter until the server sends new ones).
fn shift_tokens(tokens: &mut Vec<SemanticToken>, old: &Range<usize>, new: &Range<usize>) {
    tokens.retain_mut(|t| match (t.range.end <= old.start, t.range.start >= old.end) {
        (true, _) => true,
        (_, true) => {
            t.range = t.range.start - old.end + new.end..t.range.end - old.end + new.end;
            true
        }
        _ => false,
    });
}

/// Change the style of `runs` (lengths in bytes) in byte range `range`, splitting runs at its boundaries.
fn restyle(runs: &mut Vec<TextRun>, range: Range<usize>, f: impl Fn(&mut TextRun)) {
    if range.is_empty() {
        return;
    }
    let mut out = Vec::with_capacity(runs.len() + 2);
    let mut pos = 0;
    for run in runs.drain(..) {
        let end = pos + run.len;
        // The parts before, inside, and after `range`.
        let cuts = [pos, range.start.clamp(pos, end), range.end.clamp(pos, end), end];
        for (i, w) in cuts.windows(2).enumerate() {
            if w[1] > w[0] {
                let mut part = run.clone();
                part.len = w[1] - w[0];
                if i == 1 {
                    f(&mut part);
                }
                out.push(part);
            }
        }
        pos = end;
    }
    *runs = out;
}

/// Byte limit of one shaped and drawn line segment (like VS Code's `editor.stopRenderingLineAfter`,
/// 10000). ponytail: the rest of the line isn't shown at all (a cursor there sticks to the end of the
/// cut); upgrade: shape only the visible column window when scrolling horizontally.
const MAX_SHAPED_BYTES: usize = 10_000;

/// Like [`restyle`] for many ranges at once (sorted first, must not overlap),
/// in a single pass. `restyle` per range copies all runs again, so it is quadratic on long
/// lines: a 100 KB single-line JSON with thousands of brackets froze the UI for seconds per frame.
fn restyle_each<T>(runs: &mut Vec<TextRun>, mut edits: Vec<(Range<usize>, T)>, f: impl Fn(&mut TextRun, &T)) {
    if edits.is_empty() {
        return;
    }
    edits.sort_by_key(|(r, _)| r.start);
    let mut out = Vec::with_capacity(runs.len() + edits.len() * 2);
    let (mut e, mut pos) = (0, 0);
    for run in runs.drain(..) {
        let end = pos + run.len;
        let mut at = pos;
        while at < end {
            while edits.get(e).is_some_and(|(r, _)| r.end <= at) {
                e += 1;
            }
            // Cut up to the end of the range currently in effect, or until the next range starts.
            let (cut, value) = match edits.get(e) {
                Some((r, v)) if r.start <= at => (r.end.min(end), Some(v)),
                Some((r, _)) => (r.start.min(end), None),
                None => (end, None),
            };
            let mut part = run.clone();
            part.len = cut - at;
            if let Some(v) = value {
                f(&mut part, v);
            }
            out.push(part);
            at = cut;
        }
        pos = end;
    }
    *runs = out;
}

/// One shaped display line. GPUI only has one font size per
/// `ShapedLine`, so inlay hints with another size (`editor.inlayHints.fontSize`) are shaped
/// as separate pieces: (start byte, start x, piece). Byte indices and x are relative to the start of
/// the line, same as `ShapedLine`.
#[derive(Clone)]
struct LineShape(Vec<(usize, Pixels, ShapedLine)>);

impl LineShape {
    fn new(window: &Window, text: &str, size: Pixels, runs: &[TextRun], hints: &[Range<usize>], hint_size: Pixels) -> Self {
        let shape = |r: Range<usize>, size| window.text_system().shape_line(text[r.clone()].to_string().into(), size, &slice_runs(runs, &r), None);
        if hints.is_empty() || hint_size == size {
            return Self(vec![(0, px(0.), shape(0..text.len(), size))]);
        }
        let mut out = Vec::new();
        let mut x = px(0.);
        for (r, size) in line_pieces(text.len(), hints, size, hint_size) {
            let shaped = shape(r.clone(), size);
            let w = shaped.width();
            out.push((r.start, x, shaped));
            x += w;
        }
        Self(out)
    }

    /// The piece containing byte `i`.
    fn at_index(&self, i: usize) -> &(usize, Pixels, ShapedLine) {
        self.0.iter().rev().find(|(start, ..)| *start <= i).unwrap_or(&self.0[0])
    }

    /// The piece at position `x`.
    fn at_x(&self, x: Pixels) -> &(usize, Pixels, ShapedLine) {
        self.0.iter().rev().find(|(_, x0, _)| *x0 <= x).unwrap_or(&self.0[0])
    }

    fn width(&self) -> Pixels {
        self.0.last().map_or(px(0.), |(_, x, s)| *x + s.width())
    }

    fn x_for_index(&self, i: usize) -> Pixels {
        let (start, x, s) = self.at_index(i);
        *x + s.x_for_index(i - start)
    }

    fn index_for_x(&self, x: Pixels) -> Option<usize> {
        if x >= self.width() {
            return None;
        }
        let (start, x0, s) = self.at_x(x);
        s.index_for_x(x - *x0).map(|i| start + i)
    }

    fn closest_index_for_x(&self, x: Pixels) -> usize {
        let (start, x0, s) = self.at_x(x);
        start + s.closest_index_for_x(x - *x0)
    }

    fn paint(&self, origin: Point<Pixels>, line_height: Pixels, window: &mut Window, cx: &mut App) {
        for (_, x, s) in &self.0 {
            s.paint(point(origin.x + *x, origin.y), line_height, TextAlign::Left, None, window, cx).ok();
        }
    }
}

/// Pieces of a line `len` bytes long: plain text (`size`) and inlay `hints` (`hint_size`)
/// alternating. `hints` sorted and non-overlapping.
fn line_pieces(len: usize, hints: &[Range<usize>], size: Pixels, hint_size: Pixels) -> Vec<(Range<usize>, Pixels)> {
    let mut out = Vec::new();
    let mut pos = 0;
    for h in hints {
        if h.start > pos {
            out.push((pos..h.start, size));
        }
        out.push((h.clone(), hint_size));
        pos = h.end;
    }
    if pos < len || out.is_empty() {
        out.push((pos..len, size));
    }
    out
}

/// The part of `runs` falling in byte range `r`.
fn slice_runs(runs: &[TextRun], r: &Range<usize>) -> Vec<TextRun> {
    let mut pos = 0;
    runs.iter()
        .filter_map(|run| {
            let (start, end) = (pos.max(r.start), (pos + run.len).min(r.end));
            pos += run.len;
            (end > start).then(|| TextRun { len: end - start, ..run.clone() })
        })
        .collect()
}

/// Events from the editor for the components using it.
pub(crate) enum EditorEvent {
    /// The mouse is resting over this offset: request hover content.
    Hover(usize),
    /// One character was just typed: may trigger completion.
    Typed(char),
    /// The breakpoint column in the gutter was clicked on this line (0-based).
    ToggleBreakpoint(usize),
    /// Completion suggestion n (its raw LSP item) is highlighted and not yet resolved by the server
    /// (`completionItem/resolve`): its documentation and additional edits are requested.
    ResolveCompletion(usize, serde_json::Value),
    /// A suggestion not yet resolved by the server was just accepted: its additional edits (e.g. imports) are requested
    /// and applied afterwards.
    CompletionAccepted(serde_json::Value),
    /// Right-click in a document editor at this position (window coordinates): open the context menu.
    /// `Some(line)` (0-based) if the gutter was clicked, not the text. Inputs use
    /// [`InputContextMenu`].
    ContextMenu(Point<Pixels>, Option<usize>),
    /// A git change bar in the gutter was clicked at this position (window coordinates), 0-based line.
    DiffMarkClicked(Point<Pixels>, usize),
    /// The color swatch at this offset was clicked: find its color range then open the color picker.
    ColorBoxClicked(usize),
    /// Text was copied via the Copy action.
    Copied,
    /// The color in the color picker changed: request presentation number `presentation` (cycled) for the color
    /// text at `range` (text of version `version`).
    /// `presentation` `None` = the one whose format matches the original color text `original`.
    ColorChanged { range: Range<usize>, version: u64, color: gpui::Rgba, presentation: Option<usize>, original: String },
}

impl EventEmitter<EditorEvent> for EditorView {}

/// One completion suggestion already translated to document offsets.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CompletionItem {
    pub(crate) label: String,
    pub(crate) detail: String,
    /// LSP `CompletionItemKind` (1 = text, 2 = method, 3 = function, ...); determines its icon.
    pub(crate) kind: u64,
    /// Parameters or a short signature right after the label (`labelDetails.detail`).
    pub(crate) signature: String,
    pub(crate) filter: String,
    pub(crate) sort: String,
    /// Start of the replaced text; its end is the cursor when the suggestion is accepted.
    pub(crate) start: usize,
    pub(crate) text: String,
    /// Snippet tabstops (char ranges in `text`, in Tab order); plain text: one tabstop at the
    /// end.
    pub(crate) tabstops: Vec<Vec<Range<usize>>>,
    /// Additional edits (e.g. automatic `use`), ranges in the document.
    pub(crate) additional: Vec<(Range<usize>, String)>,
    /// Documentation (markdown/text) for the panel beside the list.
    pub(crate) docs: String,
    /// Raw LSP item, for `completionItem/resolve`.
    pub(crate) raw: serde_json::Value,
    pub(crate) resolve: Resolve,
    /// `commitCharacters`: typing one of them while this suggestion is highlighted accepts it first.
    pub(crate) commit: Vec<char>,
    /// Number of chars after the cursor also overwritten in replace mode (`InsertReplaceEdit`);
    /// `None`: up to the end of the word at the cursor.
    pub(crate) replace_tail: Option<usize>,
    /// `preselect`: highlighted when the list shows (if its score is top).
    pub(crate) preselect: bool,
    /// `CompletionItemTag.Deprecated`: the label is struck through.
    pub(crate) deprecated: bool,
}

/// Plain word suggestion from the document (`editor.wordBasedSuggestions`) replacing text starting at `start`.
pub(crate) fn word_completion(word: String, start: usize) -> CompletionItem {
    let n = word.chars().count();
    CompletionItem {
        label: word.clone(),
        detail: String::new(),
        kind: 1,
        signature: String::new(),
        filter: word.clone(),
        // After server and template suggestions when the score is equal.
        sort: format!("~~{word}"),
        start,
        text: word,
        tabstops: vec![vec![n..n]],
        additional: Vec::new(),
        docs: String::new(),
        raw: serde_json::Value::Null,
        resolve: Resolve::Done,
        commit: Vec::new(),
        replace_tail: None,
        preselect: false,
        deprecated: false,
    }
}

/// Edits for accepting suggestion `text` at all selections `ranges`. At the primary cursor this overwrites
/// `word` (word start up to the cursor) plus `tail` chars after it; other cursors only overwrite the surrounding
/// text if it equals that at the primary cursor (like VS Code), otherwise it is just inserted.
fn completion_edits(buffer: &Buffer, ranges: &[Range<usize>], word: Range<usize>, tail: usize, text: &str) -> Vec<(Range<usize>, String)> {
    let len = buffer.len_chars();
    let before = buffer.slice(word.start, word.end);
    let after = buffer.slice(word.end, (word.end + tail).min(len));
    let (nb, na) = (word.len(), after.chars().count());
    ranges
        .iter()
        .map(|r| {
            let from = if r.start >= nb && buffer.slice(r.start - nb, r.start) == before { r.start - nb } else { r.start };
            let to = if r.end + na <= len && buffer.slice(r.end, r.end + na) == after { r.end + na } else { r.end };
            (from..to, text.to_string())
        })
        .collect()
}

/// Whether accepting suggestion `text` for word `word` (word start up to the cursor) changes the text
/// (`editor.acceptSuggestionOnEnter: smart`).
fn completion_changes_text(buffer: &Buffer, word: Range<usize>, text: &str) -> bool {
    buffer.slice(word.start, word.end) != text
}

/// Words (letters, digits, `_`; not starting with a digit) in `text` are added to `words`, except the word
/// occupying exactly char range `skip` (the word being typed).
pub(crate) fn collect_words(text: impl Iterator<Item = char>, skip: Range<usize>, words: &mut BTreeSet<String>) {
    let mut word = String::new();
    let mut start = 0;
    for (i, c) in text.chain(std::iter::once(' ')).enumerate() {
        if is_word_char(c) {
            if word.is_empty() {
                start = i;
            }
            word.push(c);
        } else if !word.is_empty() {
            if !(start == skip.start && i == skip.end) && !word.starts_with(|c: char| c.is_numeric()) {
                words.insert(std::mem::take(&mut word));
            }
            word.clear();
        }
    }
}

/// `completionItem/resolve` status of a suggestion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Resolve {
    Unresolved,
    Pending,
    Done,
}

struct Completion {
    /// Start of the word being typed; the text from here up to the cursor is the filter.
    start: usize,
    items: Vec<CompletionItem>,
    /// Indices into `items` matching the filter, sorted by score.
    matches: Vec<usize>,
    selected: usize,
    /// Highlight of `selected` that glides on ↑/↓.
    glide: anim::ListGlide,
    /// When the popup first appeared (kept when the list is re-requested): its edge glows from here.
    opened: Instant,
    /// The server said the list is incomplete: re-request on the next keystroke.
    incomplete: bool,
}

/// Signature help: the signature of the function whose arguments are being typed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Signature {
    pub(crate) label: String,
    /// Byte range of the active parameter in `label`.
    pub(crate) active: Option<Range<usize>>,
    pub(crate) doc: String,
}

struct HoverPopup {
    /// The mouse leaving this range closes the popup.
    range: Range<usize>,
    text: String,
}

/// Colored icon for an LSP `CompletionItemKind`.
fn kind_icon(kind: u64, colors: &Colors) -> impl IntoElement {
    let (glyph, color) = match kind {
        2..=4 => (Icon::SymbolMethod, colors.symbol_method),
        5 | 10 => (Icon::SymbolField, colors.symbol_field),
        6 | 12 | 20 | 21 => (Icon::SymbolVariable, colors.symbol_variable),
        7 | 8 | 13 | 22 | 25 => (Icon::SymbolClass, colors.symbol_class),
        9 => (Icon::Braces, colors.symbol_keyword),
        14 => (Icon::SymbolKeyword, colors.symbol_keyword),
        15 => (Icon::SymbolSnippet, colors.symbol_keyword),
        17 => (Icon::File, colors.description),
        19 => (Icon::Folder, colors.description),
        24 => (Icon::Plus, colors.description),
        _ => (Icon::SymbolText, colors.description),
    };
    icon(glyph, 15., color)
}

mod color_picker;
mod suggest_memory;
mod wrap;

/// Number of completion rows visible at once.
const COMPLETION_ROWS: usize = 10;

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Suggestion filter text for a replacement starting at `start`: from `start` up to the cursor, `None` if
/// the cursor is already before `start` or moved to another line.
fn item_prefix(buffer: &editor::Buffer, start: usize, head: usize) -> Option<String> {
    (start <= head && buffer.char_to_line(start) == buffer.char_to_line(head)).then(|| buffer.slice(start, head))
}

/// Width of the fold chevron column to the right of line numbers.
const FOLD_COLUMN: f32 = 16.;
/// Width of the breakpoint dot column to the left of line numbers (plus 4 px from the editor edge).
const BREAKPOINT_COLUMN: f32 = 16.;
/// Width of the vertical scrollbar track at the editor's right edge.
const SCROLLBAR_WIDTH: f32 = 14.;
const MIN_THUMB: f32 = 24.;
/// Duration of the text cursor gliding to a new position, and of smoothed mouse wheel scrolling.
const CARET_GLIDE: Duration = Duration::from_millis(90);
/// Fade duration of the highlight on a range just changed by a command (undo, paste, format, reload).
const FLASH: Duration = Duration::from_millis(1100);
/// Fade duration of the highlight on a jump target line (e.g. definitions and Problems).
const LANDING: Duration = Duration::from_millis(1300);
/// Duration of the accent on a navigation target.
const NAVIGATION_HIGHLIGHT: Duration = Duration::from_millis(250);
/// Duration for a new diagnostic squiggle to draw from left to right.
const SQUIGGLE_DRAW: Duration = Duration::from_millis(420);
/// Duration for the debug frame line highlight to glide to the next line on step.
const DEBUG_GLIDE: Duration = Duration::from_millis(180);
/// Temporary highlights stay fully lit for this long before starting to fade.
const HOLD: Duration = Duration::from_millis(350);
const SMOOTH_SCROLL: Duration = Duration::from_millis(150);

struct NavigationHighlight {
    selection: Range<usize>,
    range: Range<usize>,
    version: u64,
    started: Instant,
    require_focus: bool,
}

impl NavigationHighlight {
    fn opacity(&self, selection: Range<usize>, version: u64, now: Instant) -> Option<f32> {
        if self.selection != selection || self.version != version {
            return None;
        }
        anim::exit_progress(now.saturating_duration_since(self.started), NAVIGATION_HIGHLIGHT).map(|alpha| alpha * alpha)
    }
}

/// Matches sorted and non-overlapping. The second flag says the search wrapped around the end.
fn next_match(matches: &[Range<usize>], selection: &Range<usize>, forward: bool) -> Option<(Range<usize>, bool)> {
    let adjacent = if forward {
        let index = matches.partition_point(|m| m.start < selection.end);
        matches[index..].iter().find(|m| *m != selection)
    } else {
        let index = matches.partition_point(|m| m.start < selection.start);
        matches[..index].last()
    };
    let edge = if forward { matches.first() } else { matches.last() };
    adjacent.map(|m| (m.clone(), false)).or_else(|| edge.map(|m| (m.clone(), true)))
}

/// Maximum vertical scroll for `rows` display rows of height `lh` in a viewport of height
/// `viewport`; `beyond` = may scroll until the last line is at the very top.
fn max_scroll(lh: Pixels, rows: usize, viewport: Pixels, beyond: bool) -> Pixels {
    match beyond {
        true => lh * rows.saturating_sub(1) as f32,
        false => (lh * rows as f32 - viewport).max(px(0.)),
    }
}

/// Position (from the top of the track) and height of the scrollbar thumb, or `None` if the content (`content`
/// px) fits in the viewport. Scrollable length = `max_scroll + viewport`.
pub(crate) fn scrollbar_thumb(viewport: f32, content: f32, max_scroll: f32, scroll: f32) -> Option<(f32, f32)> {
    if content <= viewport || max_scroll <= 0. {
        return None;
    }
    let height = (viewport * viewport / (max_scroll + viewport)).max(MIN_THUMB.min(viewport));
    Some(((scroll / max_scroll).clamp(0., 1.) * (viewport - height), height))
}

/// Minimap width and the height of one line/width of one character in it (px).
const MINIMAP_WIDTH: f32 = 96.;
const MINIMAP_ROW: f32 = 2.;
const MINIMAP_CHAR: f32 = 1.;
/// Editors narrower than this don't show the minimap.
const MINIMAP_MIN_EDITOR_WIDTH: f32 = 480.;

/// First minimap line (fractional) and ratio `k`, for a document of `rows` lines scrolled
/// to line `scroll` (fractional) in a minimap holding `capacity` lines.
///
/// The minimap scrolls proportionally to the scroll: `first = scroll * (1 - k)`, so the slider
/// (viewport marker) sits at `scroll * k` minimap lines from the top. If the whole document
/// fits, `k = 1` and the minimap doesn't scroll.
fn minimap_scroll(rows: usize, capacity: f32, scroll: f32) -> (f32, f32) {
    let k = if rows <= 1 { 1. } else { ((capacity - 1.) / (rows - 1) as f32).clamp(0., 1.) };
    (scroll * (1. - k), k)
}

#[derive(Clone, Copy)]
struct Minimap {
    bounds: Bounds<Pixels>,
    /// Marker for the part of the document currently shown in the editor.
    slider: Bounds<Pixels>,
    k: f32,
    first: f32,
    viewport_rows: f32,
    max_row: f32,
}

/// The part that can be dragged to scroll.
#[derive(Clone, Copy, PartialEq)]
enum ScrollZone {
    Scrollbar,
    HScrollbar,
    Minimap,
}

#[derive(Clone, Copy)]
struct Scrollbar {
    track: Bounds<Pixels>,
    thumb: Bounds<Pixels>,
    max_scroll: Pixels,
}

fn diagnostic_marker_at(
    markers: &[(Bounds<Pixels>, Range<usize>)],
    scrollbar: Option<Scrollbar>,
    position: Point<Pixels>,
) -> Option<Range<usize>> {
    if scrollbar.is_some_and(|bar| bar.thumb.contains(&position)) {
        return None;
    }
    markers.iter().rev().find(|(bounds, _)| bounds.contains(&position)).map(|(_, range)| range.clone())
}

#[derive(Clone, Copy)]
struct Colors {
    background: Hsla,
    foreground: Hsla,
    cursor: Hsla,
    selection: Hsla,
    line_highlight: Hsla,
    /// Temporary range highlights: the just-changed part, jump target lines.
    range_highlight: Hsla,
    gutter: Hsla,
    gutter_active: Hsla,
    find_match: Hsla,
    bracket_background: Hsla,
    bracket_border: Hsla,
    /// Bracket pair colors per level (`editorBracketHighlight.foreground1..6`
    /// that are not transparent) and their count; further levels repeat from the start.
    bracket_levels: ([Hsla; 6], usize),
    bracket_unexpected: Hsla,
    fold_background: Hsla,
    fold_control: Hsla,
    indent_guide: Hsla,
    ruler: Hsla,
    whitespace: Hsla,
    cursor_text: Hsla,
    scrollbar: Hsla,
    scrollbar_hover: Hsla,
    scrollbar_active: Hsla,
    ruler_match: Hsla,
    ruler_cursor: Hsla,
    minimap_background: Hsla,
    minimap_slider: Hsla,
    minimap_slider_hover: Hsla,
    minimap_slider_active: Hsla,
    error: Hsla,
    warning: Hsla,
    info: Hsla,
    widget_background: Hsla,
    widget_border: Hsla,
    list_selected: Hsla,
    list_highlight: Hsla,
    focus: Hsla,
    description: Hsla,
    symbol_method: Hsla,
    symbol_field: Hsla,
    symbol_variable: Hsla,
    symbol_class: Hsla,
    symbol_keyword: Hsla,
    diff_added: Hsla,
    diff_modified: Hsla,
    diff_deleted: Hsla,
    blame: Hsla,
    word_highlight: Hsla,
    word_highlight_strong: Hsla,
    linked_editing: Hsla,
    sticky_background: Hsla,
    sticky_hover: Hsla,
    sticky_shadow: Hsla,
    inlay_foreground: Hsla,
    inlay_background: Hsla,
    /// `editorUnnecessaryCode.opacity`: alpha for unused code text.
    unnecessary_opacity: f32,
    breakpoint: Hsla,
    breakpoint_unverified: Hsla,
    lightbulb: Hsla,
    code_lens: Hsla,
    stack_frame: Hsla,
    stack_frame_arrow: Hsla,
    /// Merge conflict block backgrounds: (header, content) for current, base, incoming.
    merge_current: (Hsla, Hsla),
    merge_common: (Hsla, Hsla),
    merge_incoming: (Hsla, Hsla),
    /// Diff backgrounds: (line, text) added and removed, and the filler row content.
    diff_inserted: (Hsla, Hsla),
    diff_removed: (Hsla, Hsla),
    diagonal_fill: Hsla,
}

/// `editorBracketHighlight.foreground1..6` without the transparent ones, like VS Code (VS Code's
/// built-in themes only fill three).
fn bracket_level_colors(theme: &Theme) -> ([Hsla; 6], usize) {
    let mut colors = [Hsla::default(); 6];
    let mut count = 0;
    for i in 1..=6 {
        let color = theme.color(&format!("editorBracketHighlight.foreground{i}"));
        if color & 0xff != 0 {
            colors[count] = rgba(color).into();
            count += 1;
        }
    }
    (colors, count)
}

impl Colors {
    /// Bracket color at `level` (`None`: unpaired); `None` if the theme has no color for it.
    fn bracket(&self, level: Option<u32>) -> Option<Hsla> {
        let (colors, count) = self.bracket_levels;
        match level {
            None => Some(self.bracket_unexpected),
            Some(level) => (count > 0).then(|| colors[level as usize % count]),
        }
    }

    fn severity(&self, severity: Severity) -> Hsla {
        match severity {
            Severity::Error => self.error,
            Severity::Warning => self.warning,
            Severity::Info | Severity::Hint => self.info,
        }
    }

    fn new(theme: &Theme) -> Self {
        let c = |key| rgba(theme.color(key)).into();
        Self {
            background: c("editor.background"),
            foreground: c("editor.foreground"),
            cursor: c("editorCursor.foreground"),
            selection: c("editor.selectionBackground"),
            line_highlight: c("editor.lineHighlightBackground"),
            range_highlight: c("editor.rangeHighlightBackground"),
            gutter: c("editorLineNumber.foreground"),
            gutter_active: c("editorLineNumber.activeForeground"),
            find_match: c("editor.findMatchHighlightBackground"),
            bracket_background: c("editorBracketMatch.background"),
            bracket_border: c("editorBracketMatch.border"),
            bracket_levels: bracket_level_colors(theme),
            bracket_unexpected: c("editorBracketHighlight.unexpectedBracket.foreground"),
            fold_background: c("editor.foldBackground"),
            fold_control: c("editorGutter.foldingControlForeground"),
            indent_guide: c("editorIndentGuide.background1"),
            ruler: c("editorRuler.foreground"),
            whitespace: c("editorWhitespace.foreground"),
            cursor_text: c("editorCursor.background"),
            scrollbar: c("scrollbarSlider.background"),
            scrollbar_hover: c("scrollbarSlider.hoverBackground"),
            scrollbar_active: c("scrollbarSlider.activeBackground"),
            ruler_match: c("editorOverviewRuler.findMatchForeground"),
            ruler_cursor: c("editorOverviewRuler.cursorForeground"),
            minimap_background: c("minimap.background"),
            minimap_slider: c("minimapSlider.background"),
            minimap_slider_hover: c("minimapSlider.hoverBackground"),
            minimap_slider_active: c("minimapSlider.activeBackground"),
            error: c("editorError.foreground"),
            warning: c("editorWarning.foreground"),
            info: c("editorInfo.foreground"),
            widget_background: c("editorWidget.background"),
            widget_border: c("widget.border"),
            list_selected: c("list.activeSelectionBackground"),
            list_highlight: c("list.highlightForeground"),
            focus: c("focusBorder"),
            description: c("descriptionForeground"),
            symbol_method: c("symbolIcon.methodForeground"),
            symbol_field: c("symbolIcon.fieldForeground"),
            symbol_variable: c("symbolIcon.variableForeground"),
            symbol_class: c("symbolIcon.classForeground"),
            symbol_keyword: c("symbolIcon.keywordForeground"),
            diff_added: c("editorGutter.addedBackground"),
            diff_modified: c("editorGutter.modifiedBackground"),
            diff_deleted: c("editorGutter.deletedBackground"),
            blame: c("git.blame.editorDecorationForeground"),
            word_highlight: c("editor.wordHighlightBackground"),
            word_highlight_strong: c("editor.wordHighlightStrongBackground"),
            linked_editing: c("editor.linkedEditingBackground"),
            sticky_background: c("editorStickyScroll.background"),
            sticky_hover: c("editorStickyScrollHover.background"),
            sticky_shadow: c("editorStickyScroll.shadow"),
            inlay_foreground: c("editorInlayHint.foreground"),
            inlay_background: c("editorInlayHint.background"),
            unnecessary_opacity: (theme.color("editorUnnecessaryCode.opacity") & 0xff) as f32 / 255.,
            breakpoint: c("debugIcon.breakpointForeground"),
            breakpoint_unverified: c("debugIcon.breakpointUnverifiedForeground"),
            lightbulb: c("editorLightBulb.foreground"),
            code_lens: c("editorCodeLens.foreground"),
            stack_frame: c("editor.stackFrameHighlightBackground"),
            stack_frame_arrow: c("debugIcon.breakpointCurrentStackframeForeground"),
            merge_current: (c("merge.currentHeaderBackground"), c("merge.currentContentBackground")),
            merge_common: (c("merge.commonHeaderBackground"), c("merge.commonContentBackground")),
            merge_incoming: (c("merge.incomingHeaderBackground"), c("merge.incomingContentBackground")),
            diff_inserted: (c("diffEditor.insertedLineBackground"), c("diffEditor.insertedTextBackground")),
            diff_removed: (c("diffEditor.removedLineBackground"), c("diffEditor.removedTextBackground")),
            diagonal_fill: c("diffEditor.diagonalFill"),
        }
    }
}

/// A line prepared for display: tabs replaced with spaces up to the next tab stop,
/// plus a column (char) → byte map into the display text.
pub(crate) struct DisplayLine {
    text: String,
    col_byte: Vec<usize>,
}

impl DisplayLine {
    pub(crate) fn new(line: &str, tab_size: usize) -> Self {
        Self::with_inlays(line, tab_size, &[]).0
    }

    /// Like `new`, plus inlay hints `(column, text, attach_left)` (sorted by column) inserted
    /// into the display text; the byte range of each hint is returned for styling. A column with
    /// hints points before the hints if all of them are `attach_left`, otherwise after them.
    // ponytail: one column map for both cursors and characters, so a selection/character line right
    // after an `attach_left` hint becomes as wide as the hint; split the maps if that gets in the way.
    pub(crate) fn with_inlays(line: &str, tab_size: usize, inlays: &[(usize, &str, bool)]) -> (Self, Vec<Range<usize>>) {
        let tab_size = tab_size.max(1);
        let mut text = String::with_capacity(line.len());
        let mut col_byte = Vec::with_capacity(line.len() + 1);
        let mut hints = Vec::new();
        let mut next = inlays.iter().peekable();
        let mut visual = 0;
        let mut col = 0;
        let mut chars = line.chars();
        loop {
            let before = text.len();
            let mut left = true;
            while let Some((_, hint, attach_left)) = next.next_if(|(c, ..)| *c <= col) {
                hints.push(text.len()..text.len() + hint.len());
                text.push_str(hint);
                left &= *attach_left;
            }
            col_byte.push(if left { before } else { text.len() });
            let Some(c) = chars.next() else { break };
            if c == '\t' {
                let n = tab_size - visual % tab_size;
                text.extend(std::iter::repeat_n(' ', n));
                visual += n;
            } else {
                text.push(c);
                visual += 1;
            }
            col += 1;
        }
        (Self { text, col_byte }, hints)
    }

    pub(crate) fn col_to_byte(&self, col: usize) -> usize {
        self.col_byte[col.min(self.col_byte.len() - 1)]
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    fn byte_to_col(&self, byte: usize) -> usize {
        match self.col_byte.binary_search(&byte) {
            Ok(i) => i,
            Err(i) => i.min(self.col_byte.len() - 1),
        }
    }

    /// First column starting at byte `byte` or later (word wrap break points in the
    /// middle of a tab or inlay hint are moved to the next column).
    fn col_at_or_after(&self, byte: usize) -> usize {
        self.col_byte.partition_point(|&b| b < byte).min(self.col_byte.len() - 1)
    }
}

type Spans = Rc<Vec<(Range<usize>, &'static str)>>;

/// Lines per block of the highlight cache.
const SPAN_BLOCK: usize = 64;
/// Blocks kept before the ones no longer on screen are dropped.
const SPAN_BLOCKS_KEPT: usize = 64;

/// Highlight cache (`EditorView::spans`): spans per block of `SPAN_BLOCK` lines, so scrolling only
/// queries tree-sitter for blocks that come into view, and the text, the minimap, and sticky
/// headers share them. A span crossing a block edge comes back as two spans of the same scope.
#[derive(Default)]
struct SpanCache {
    /// What the blocks were computed for: text version, language, and whether the tree was still being
    /// parsed on another thread (empty highlight: not reused once the tree is installed).
    key: Option<(u64, Option<&'static str>, bool)>,
    blocks: HashMap<usize, Spans>,
    /// The joined blocks last asked for, per user (`TEXT_SPANS`, ...): a frame that needs the same
    /// blocks again copies nothing.
    joined: [Option<(Vec<usize>, Spans)>; 3],
}

const TEXT_SPANS: usize = 0;
const MINIMAP_SPANS: usize = 1;
const STICKY_SPANS: usize = 2;

impl SpanCache {
    /// Spans of the blocks containing `lines` (ascending), in order.
    fn get(&mut self, editor: &Editor, lines: &[usize], user: usize) -> Spans {
        let key = (editor.version(), editor.language().map(|l| l.name), editor.parse_pending());
        if self.key != Some(key) {
            *self = Self { key: Some(key), ..Self::default() };
        }
        let mut blocks: Vec<usize> = lines.iter().map(|line| line / SPAN_BLOCK).collect();
        blocks.dedup();
        if let Some((b, spans)) = &self.joined[user]
            && *b == blocks
        {
            return spans.clone();
        }
        let buffer = editor.buffer();
        let last = buffer.len_lines().saturating_sub(1);
        let mut joined = Vec::new();
        for &block in &blocks {
            let spans = self.blocks.entry(block).or_insert_with(|| {
                // Up to the start of the next block, so the blocks leave no gap at the line break.
                let next = (block + 1) * SPAN_BLOCK;
                let end = if next <= last { buffer.line_start(next) } else { buffer.len_chars() };
                Rc::new(editor.highlights(buffer.line_start(block * SPAN_BLOCK)..end))
            });
            joined.extend_from_slice(spans);
        }
        let joined = Rc::new(joined);
        self.joined[user] = Some((blocks, joined.clone()));
        if self.blocks.len() > SPAN_BLOCKS_KEPT {
            let used: HashSet<usize> = self.joined.iter().flatten().flat_map(|(b, _)| b.iter().copied()).collect();
            self.blocks.retain(|block, _| used.contains(block));
        }
        joined
    }
}

struct VisibleLine {
    index: usize,
    /// First display row of this line (segment 0, after skipping folded lines), even if
    /// that row is off screen.
    row: usize,
    display: DisplayLine,
    /// Start byte of each segment (word wrap row) in the display text; the first is always 0.
    starts: Vec<usize>,
    /// The visible segments, in order.
    segs: Vec<Segment>,
    /// Byte ranges of inlay hints in the display text, and their color if they are color swatches.
    inlays: Vec<Range<usize>>,
    inlay_colors: Vec<Option<Hsla>>,
}

/// One display row of a visible line. Without word wrap one line = one segment.
struct Segment {
    /// Index of the segment within its line: its row is `VisibleLine::row + k`.
    k: usize,
    /// Indentation of continuation rows (`editor.wrappingIndent`) from the text's left edge.
    x: Pixels,
    /// Segment text; byte indices relative to the segment start.
    shaped: LineShape,
}

impl VisibleLine {
    fn rows(&self) -> usize {
        self.starts.len()
    }

    fn last_row(&self) -> usize {
        self.row + self.starts.len() - 1
    }

    /// Byte range of segment `k` in the display text.
    fn seg_range(&self, k: usize) -> Range<usize> {
        self.starts[k]..self.starts.get(k + 1).copied().unwrap_or(self.display.text.len())
    }

    /// Segment containing byte `byte`; exactly at a segment start with `upstream` = the end of the previous
    /// segment (see `editor::Selection::upstream`).
    fn seg_of(&self, byte: usize, upstream: bool) -> usize {
        let k = self.starts.partition_point(|&s| s <= byte).saturating_sub(1);
        if upstream && k > 0 && self.starts[k] == byte { k - 1 } else { k }
    }

    fn seg(&self, k: usize) -> Option<&Segment> {
        self.segs.iter().find(|s| s.k == k)
    }

    /// x (from the text's left edge, before scrolling) of byte `byte` in segment `s`, clamped to its segment.
    fn x_in(&self, s: &Segment, byte: usize) -> Pixels {
        let r = self.seg_range(s.k);
        s.x + s.shaped.x_for_index(byte.clamp(r.start, r.end) - r.start)
    }

    /// Row and x of byte `byte`, if its row is visible.
    fn pos(&self, byte: usize, upstream: bool) -> Option<(usize, Pixels)> {
        let s = self.seg(self.seg_of(byte, upstream))?;
        Some((self.row + s.k, self.x_in(s, byte)))
    }

    /// Right end of the text of segment `s`.
    fn right(&self, s: &Segment) -> Pixels {
        s.x + s.shaped.width()
    }

    /// Byte closest to `x` in segment `k`, and whether it is the end of the row (not the start of the
    /// next row).
    fn closest(&self, k: usize, x: Pixels) -> Option<(usize, bool)> {
        let s = self.seg(k)?;
        let r = self.seg_range(k);
        let byte = r.start + s.shaped.closest_index_for_x((x - s.x).max(px(0.))).min(r.len());
        Some((byte, k + 1 < self.rows() && byte == r.end))
    }

    /// Byte of the glyph exactly at `x` in segment `k`.
    fn index_at(&self, k: usize, x: Pixels) -> Option<usize> {
        let s = self.seg(k).filter(|s| x >= s.x)?;
        s.shaped.index_for_x(x - s.x).map(|i| self.starts[k] + i)
    }
}

/// One text cursor: its box, drawn as an outline only (`block-outline`), and the
/// character under a block cursor redrawn in the `editorCursor.background` color.
struct Caret {
    bounds: Bounds<Pixels>,
    outline: bool,
    glyph: Option<ShapedLine>,
}

/// Layout result of the last frame; used for mouse hit testing and the IME window position.
struct LayoutCache {
    bounds: Bounds<Pixels>,
    /// Area of each code lens command and its `Command`.
    lens_hits: Vec<(Bounds<Pixels>, serde_json::Value)>,
    text_origin_x: Pixels,
    /// Width of the text area and width of one column (digit): basis for the word wrap width.
    text_width: Pixels,
    char_width: Pixels,
    lines: Vec<VisibleLine>,
    scrollbar: Option<Scrollbar>,
    diagnostic_markers: Vec<(Bounds<Pixels>, Range<usize>)>,
    hscrollbar: Option<Scrollbar>,
    minimap: Option<Minimap>,
    /// Sticky scroll: (slot, header line, its line area).
    sticky: Vec<(usize, usize, Bounds<Pixels>)>,
}

pub struct EditorView {
    pub editor: Editor,
    /// Workspace project folder; suggestion memory (`editor.suggestSelection`) is kept per folder.
    pub(crate) project: Option<std::path::PathBuf>,
    focus_handle: FocusHandle,
    font: Font,
    font_size: Pixels,
    /// UI font replacing the editor font (`use_ui_font`).
    ui_font: Option<(gpui::SharedString, Pixels)>,
    /// Effective indentation: from settings, or guessed from the file contents (`editor.detectIndentation`).
    tab_size: usize,
    insert_spaces: bool,
    /// Last global settings (`set_settings`), before language overrides.
    base: Settings,
    /// Effective settings of this document (`base` + `"[language]"`) for display and typing options
    /// (`editor.*`, `scm.diffDecorations`), and the language used to compute them.
    opts: Settings,
    opts_language: Option<String>,
    colors: Colors,
    scroll: Point<Pixels>,
    autoscroll: bool,
    selecting: bool,
    /// Shift+Alt+drag: start point of the column selection while the left button is held.
    column_drag: Option<editor::ColumnPoint>,
    /// Sticky scroll slot under the mouse.
    sticky_hover: Option<usize>,
    color_picker: Option<color_picker::ColorPicker>,
    /// Color range and document version of a just-closed picker: presentations from the server
    /// arriving afterwards (Enter in the hex box, a click outside right after dragging) are still applied.
    color_closed: Option<(Range<usize>, u64)>,
    /// Range of the IME composition text (char offset).
    marked: Option<Range<usize>>,
    layout: Option<LayoutCache>,
    /// Single-line input (find bar, picker): no gutter, Enter/↑/↓/Esc/Tab are not handled
    /// here so they bubble up to the parent element.
    single_line: bool,
    /// Input that may contain newlines (Shift+Enter, paste); ↑/↓ move the cursor.
    multiline: bool,
    /// Highlighted search query with its match cache for `matches_version`.
    search: Option<Query>,
    matches: Vec<Range<usize>>,
    matches_version: Option<u64>,
    /// Color & font per TextMate scope (`source.rust keyword`), from the theme's `tokenColors`; filled
    /// when a scope first appears (see `token`), because language roots × scopes are too many.
    tokens: RefCell<HashMap<&'static str, (Hsla, Font)>>,
    theme: Theme,
    /// Semantic token scope styles, and whether the theme underlines `markup.underline`.
    semantic_styles: HashMap<&'static str, SemanticStyle>,
    mutable_underline: bool,
    /// Semantic tokens sorted by offset, non-overlapping.
    semantic: Vec<SemanticToken>,
    /// Code lenses sorted by offset, and the command just clicked (a lens, or an inlay hint link via
    /// Ctrl+click), picked up by the workspace via `RunCodeLens`.
    lenses: Vec<CodeLens>,
    clicked_lens: Option<serde_json::Value>,
    /// Mouse over the gutter: fold chevrons are shown.
    gutter_hover: bool,
    /// Scrollbar/minimap under the mouse.
    scroll_hover: Option<ScrollZone>,
    diagnostic_hover: bool,
    /// Scrollbar thumb or minimap slider being dragged; distance of the grab point from its top.
    scroll_drag: Option<(ScrollZone, Pixels)>,
    /// Position of the primary cursor (content coordinates: x from line start, y from the first line) that is
    /// gliding. `Cell` because it is computed in prepaint, which only borrows the view.
    caret: Cell<Option<(Tween, Tween)>>,
    /// Last typing/movement: the cursor stays fully lit briefly before blinking again.
    last_activity: Instant,
    /// Next render for the cursor blink (time, its timer task).
    blink_wake: Option<(Instant, Task<()>)>,
    /// Ember edge tick of the completion popup while it is open.
    ember_tick: anim::Ticker,
    /// Empty child view for cosmetic ticks (cursor blink, caret glide, fading highlights,
    /// squiggles, completion embers): notifying it redraws this editor as its parent
    /// without notifying the editor entity, so `Workspace` observers don't re-render the whole
    /// window (all panes without cache) several times per second while idle.
    pulse: Entity<crate::agent_view::Pulse>,
    /// Mouse wheel scroll currently being smoothed (scroll y).
    scroll_anim: Cell<Option<Tween>>,
    /// Length of the longest line (chars) for that text version: the horizontal scrollbar length.
    longest: Cell<Option<(u64, usize)>>,
    /// Highlights of the lines on screen (text, minimap, sticky headers): cursor blinks, cursor movement, and
    /// hover don't query tree-sitter again (±3 ms per 60 lines).
    spans: RefCell<SpanCache>,
    /// Word wrap break points per line (`RefCell`: measured in prepaint, which only borrows the view).
    wrap: RefCell<wrap::WrapCache>,
    /// Top line (fractional) waiting to be restored at the next layout, once the word wrap break
    /// points have been measured (folder session opened before the editor was ever drawn).
    pending_top: Cell<Option<f32>>,
    /// Language server diagnostics, sorted by position.
    diagnostics: Vec<Diagnostic>,
    /// Usages of the symbol at the cursor (`documentHighlight`): ranges and whether written, for
    /// text version `highlights_version` (other versions = stale, not drawn).
    highlights: Vec<(Range<usize>, bool)>,
    highlights_version: u64,
    /// Inlay hints sorted by offset.
    inlays: Vec<Inlay>,
    /// The text (and its version) that the inlay hint and diagnostic offsets last aligned with; the basis
    /// for shifting when the text is edited before the server sends new ones.
    decor_base: Option<(Buffer, u64)>,
    hover: Option<HoverPopup>,
    /// The Inspect Editor Tokens and Scopes panel is shown, following the cursor.
    inspect: bool,
    /// Offset whose hover is being awaited/shown, plus its delay timer.
    hover_wait: Option<(usize, Task<()>)>,
    completion: Option<Completion>,
    /// Signature help and the cursor line when shown; closed if the cursor moves to another line.
    signature: Option<(Signature, usize)>,
    /// File contents in the git index (gutter diff base) and line changes against it for
    /// `diff_version`.
    diff_base: Option<String>,
    /// Bumped every time `diff_base` is replaced (a cheap marker for diff views following it).
    diff_base_gen: u64,
    line_changes: Vec<git::LineChange>,
    diff_version: Option<u64>,
    /// Merge conflict blocks in the text of version `conflict_version`, and their Accept code lenses.
    conflicts: Vec<editor::conflict::Conflict>,
    conflict_lenses: Vec<CodeLens>,
    conflict_version: Option<u64>,
    /// Git blame for one line: (line, text), shown at the end of that line while the cursor is there.
    blame: Option<(usize, String)>,
    /// Faint text when the input is empty.
    placeholder: Option<String>,
    /// Password input: every character is shown as `•`.
    masked: bool,
    /// Editor on one side of a diff tab: no word wrap, folds, minimap, code lens, or
    /// git markers in the gutter, so its rows stay aligned with the other side.
    diff_side: bool,
    /// Text can't be changed (old side of a diff); selection and copy still work.
    read_only: bool,
    diff_decor: DiffDecor,
    /// Breakpoints of this document: (0-based line, verified by the adapter, shape), sorted by line.
    breakpoints: Vec<(usize, bool, BreakpointKind)>,
    /// Lightbulb line (a code action is available at the cursor), drawn in the breakpoint column.
    lightbulb: Option<usize>,
    /// Line whose breakpoint column has the mouse in it (faint dot).
    breakpoint_hover: Option<usize>,
    /// Word under the mouse while Ctrl (Cmd on macOS) is held: underlined and the cursor
    /// becomes a hand, signaling that Ctrl+click goes to its definition.
    link: Option<Range<usize>>,
    /// Line of the debug frame currently stopped: highlighted and given an arrow in the gutter.
    debug_line: Option<usize>,
    /// y position (content coordinates) of the debug frame highlight gliding between lines.
    debug_glide: Cell<Option<Tween>>,
    /// Ranges just changed by a command (undo/redo, paste, format, reload from disk) in the text of
    /// that version, and when: lit then fading. Another version (typed again) = done.
    flash: Option<(Vec<Range<usize>>, u64, Instant)>,
    /// Jump target line and when: highlighted across the editor width then fading.
    landing: Option<(usize, Instant)>,
    navigation_highlight: Cell<Option<NavigationHighlight>>,
    fold_transition: Cell<Option<FoldTransition>>,
    bracket_seen: Cell<Option<BracketSeen>>,
    /// Breakpoints appearing (`true`) or leaving: (line, verified, shape, appearing, since).
    breakpoint_anim: Vec<(usize, bool, BreakpointKind, bool, Instant)>,
    /// Appearance time of the squiggle per diagnostic (severity + message): new ones draw from
    /// left to right; ones resent by the server are not animated again.
    squiggle_born: HashMap<u64, Instant>,
    /// Until when some squiggle is still drawing; after that `squiggle_born` isn't read.
    squiggle_until: Instant,
}

/// Key for a diagnostic squiggle's appearance time: severity + message, unchanged when its
/// range shifts due to typing.
fn squiggle_key(d: &Diagnostic) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (d.severity, &d.message).hash(&mut h);
    h.finish()
}

/// Editor font from `editor.fontFamily` and `editor.fontWeight`.
/// VS Code language id for `path`: `files.associations`, then from the file name/extension.
pub(crate) fn language_id(path: &std::path::Path) -> String {
    syntax::associated_language(path).unwrap_or_else(|| lsp::language_id(path))
}

fn editor_font(settings: &Settings) -> Font {
    let mut f = font(settings.primary_font().to_string());
    f.weight = FontWeight(settings.font_weight());
    f.features = FontFeatures(Arc::new(settings.font_features()));
    f
}

fn token_style(theme: &Theme, scope: &str, base: &Font, foreground: Hsla) -> (Hsla, Font) {
    let style = theme.token_style(scope);
    let mut font = base.clone();
    if style.italic {
        font.style = FontStyle::Italic;
    }
    if style.bold {
        font.weight = FontWeight::BOLD;
    }
    (style.foreground.map_or(foreground, |c| rgba(c).into()), font)
}

impl EditorView {
    /// Color & font for `scope`, computed from the theme on first request.
    fn token(&self, scope: &'static str) -> Ref<'_, (Hsla, Font)> {
        if !self.tokens.borrow().contains_key(scope) {
            let style = token_style(&self.theme, scope, &self.font, self.colors.foreground);
            self.tokens.borrow_mut().insert(scope, style);
        }
        Ref::map(self.tokens.borrow(), |t| &t[scope])
    }

    pub fn new(editor: Editor, settings: &Settings, theme: &Theme, cx: &mut Context<Self>) -> Self {
        let colors = Colors::new(theme);
        let font = editor_font(settings);
        let mut view = Self {
            editor,
            project: None,
            focus_handle: cx.focus_handle(),
            tokens: RefCell::default(),
            theme: theme.clone(),
            semantic_styles: semantic_styles(theme),
            mutable_underline: theme.token_style("markup.underline").underline,
            semantic: Vec::new(),
            lenses: Vec::new(),
            clicked_lens: None,
            gutter_hover: false,
            scroll_hover: None,
            diagnostic_hover: false,
            scroll_drag: None,
            caret: Cell::new(None),
            last_activity: Instant::now(),
            blink_wake: None,
            ember_tick: anim::Ticker::default(),
            pulse: cx.new(|_| crate::agent_view::Pulse),
            scroll_anim: Cell::new(None),
            longest: Cell::new(None),
            spans: Default::default(),
            wrap: RefCell::default(),
            pending_top: Cell::new(None),
            diagnostics: Vec::new(),
            highlights: Vec::new(),
            highlights_version: 0,
            inlays: Vec::new(),
            decor_base: None,
            hover: None,
            inspect: false,
            hover_wait: None,
            completion: None,
            signature: None,
            diff_base: None,
            diff_base_gen: 0,
            line_changes: Vec::new(),
            diff_version: None,
            conflicts: Vec::new(),
            conflict_lenses: Vec::new(),
            conflict_version: None,
            blame: None,
            placeholder: None,
            masked: false,
            diff_side: false,
            read_only: false,
            diff_decor: DiffDecor::default(),
            breakpoints: Vec::new(),
            lightbulb: None,
            breakpoint_hover: None,
            link: None,
            debug_line: None,
            debug_glide: Cell::new(None),
            flash: None,
            landing: None,
            navigation_highlight: Cell::new(None),
            fold_transition: Cell::new(None),
            bracket_seen: Cell::new(None),
            breakpoint_anim: Vec::new(),
            squiggle_born: HashMap::new(),
            squiggle_until: Instant::now(),
            font,
            font_size: px(settings.font_size),
            ui_font: None,
            tab_size: settings.tab_size,
            insert_spaces: settings.insert_spaces,
            base: settings.clone(),
            opts: settings.clone(),
            opts_language: None,
            colors,
            scroll: Point::default(),
            autoscroll: true,
            selecting: false,
            column_drag: None,
            sticky_hover: None,
            color_picker: None,
            color_closed: None,
            marked: None,
            layout: None,
            single_line: false,
            multiline: false,
            search: None,
            matches: Vec::new(),
            matches_version: None,
        };
        view.apply_settings();
        view
    }

    /// Effective indentation from settings, overridden by the guess from file contents if `editor.detectIndentation`,
    /// then `.editorconfig` (wins over both, like the VS Code EditorConfig extension).
    fn detect_indentation(&mut self) {
        (self.insert_spaces, self.tab_size) = (self.opts.insert_spaces, self.opts.tab_size);
        if self.opts.detect_indentation
            && let Some(found) = self.editor.detect_indentation()
        {
            self.insert_spaces = found.insert_spaces;
            self.tab_size = found.size.unwrap_or(self.opts.tab_size);
        }
        if self.opts.editorconfig
            && let Some(path) = self.editor.path()
        {
            let config = settings::editorconfig(&path);
            self.insert_spaces = config.insert_spaces.unwrap_or(self.insert_spaces);
            self.tab_size = config.tab_size.unwrap_or(self.tab_size);
        }
    }

    /// Effective indentation: (use spaces, tab width), for the status bar and document formatting.
    pub(crate) fn indentation(&self) -> (bool, usize) {
        (self.insert_spaces, self.tab_size)
    }

    /// Typing options from `editor.autoClosing*` and `editor.autoSurround`.
    fn typing_options(&self) -> TypingOptions {
        let mode = |v: &str| match v {
            "always" => AutoClose::Always,
            "beforeWhitespace" => AutoClose::BeforeWhitespace,
            "never" => AutoClose::Never,
            _ => AutoClose::LanguageDefined,
        };
        let o = &self.opts;
        TypingOptions {
            brackets: mode(&o.auto_closing_brackets),
            quotes: mode(&o.auto_closing_quotes),
            overtype: o.auto_closing_overtype != "never",
            delete_pair: o.auto_closing_delete != "never",
            surround_brackets: matches!(o.auto_surround.as_str(), "languageDefined" | "brackets"),
            surround_quotes: matches!(o.auto_surround.as_str(), "languageDefined" | "quotes"),
        }
    }

    /// Single-line input box.
    pub fn input(settings: &Settings, theme: &Theme, cx: &mut Context<Self>) -> Self {
        let mut view = Self::new(Editor::from_text(""), settings, theme, cx);
        view.single_line = true;
        view.set_theme(theme, cx);
        view
    }

    /// Input box like `input`, but the text may span several lines. Enter still bubbles up to the parent.
    pub(crate) fn multiline_input(settings: &Settings, theme: &Theme, cx: &mut Context<Self>) -> Self {
        let mut view = Self::input(settings, theme, cx);
        view.multiline = true;
        view
    }

    /// Position of the primary cursor (char offset).
    pub(crate) fn cursor(&self) -> usize {
        self.editor.primary().head
    }

    /// Replace char range `range` with `text` (undoable); cursor at the end of the new text.
    pub(crate) fn replace_range(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.run(cx, |e| {
            e.select(range.start, range.end);
            e.insert(text);
        });
    }

    /// Replace token colors and styles according to the new theme.
    pub fn set_theme(&mut self, theme: &Theme, cx: &mut Context<Self>) {
        self.colors = Colors::new(theme);
        if self.single_line {
            self.colors.background = rgba(theme.color("input.background")).into();
        }
        self.theme = theme.clone();
        self.tokens.get_mut().clear();
        self.semantic_styles = semantic_styles(theme);
        self.mutable_underline = theme.token_style("markup.underline").underline;
        cx.notify();
    }

    /// Apply freshly read settings: font, indentation, and display/typing options.
    pub fn set_settings(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        self.base = settings.clone();
        self.apply_settings();
        cx.notify();
    }

    /// Effective settings of this document: global settings overridden by `"[language]"` (see
    /// `Settings::for_language`).
    pub(crate) fn settings(&self) -> &Settings {
        &self.opts
    }

    /// VS Code language id of this document; `None` for documents without a file and inputs.
    pub(crate) fn language_id(&self) -> Option<String> {
        self.editor.path().map(|p| language_id(&p))
    }

    /// Recompute `opts` from `base` for the current document language, then font and indentation.
    fn apply_settings(&mut self) {
        self.opts_language = self.language_id();
        self.opts = match &self.opts_language {
            Some(language) => self.base.for_language(language),
            None => self.base.clone(),
        };
        if self.diff_side {
            (self.opts.minimap, self.opts.folding, self.opts.code_lens) = (false, false, false);
        }
        self.font = editor_font(&self.opts);
        // Token styles keep a copy of the font: recompute when used.
        self.tokens.get_mut().clear();
        self.font_size = px(self.opts.font_size);
        if let Some((family, size)) = self.ui_font.clone() {
            (self.font.family, self.font.weight, self.font_size) = (family, FontWeight::NORMAL, size);
        }
        if !self.opts.folding {
            self.editor.unfold_all();
        }
        self.detect_indentation();
    }

    /// The document language changed (Save As, rename, `files.associations`): use the new language
    /// override.
    fn refresh_language(&mut self) {
        if self.opts_language != self.language_id() {
            self.apply_settings();
        }
    }

    /// UI-styled input (not the editor font), kept when settings are re-read.
    pub(crate) fn use_ui_font(&mut self, family: gpui::SharedString, size: f32, cx: &mut Context<Self>) {
        self.ui_font = Some((family.clone(), px(size)));
        (self.font.family, self.font.weight, self.font_size) = (family, FontWeight::NORMAL, px(size));
        cx.notify();
    }

    pub fn text(&self) -> String {
        self.editor.text()
    }

    /// Replace the whole content (for inputs) and select all of it.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.editor = Editor::from_text(text);
        // A new editor's version starts from scratch again: per-version wrap/highlight caches could get mixed up.
        *self.wrap.borrow_mut() = Default::default();
        self.spans = Default::default();
        self.run(cx, |e| e.select_all());
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.run(cx, |e| e.select_all());
    }

    /// Select a char range and scroll it into view. Jumps of more than one line in a document
    /// editor briefly highlight the target line so the eye doesn't lose its place.
    pub fn select_range(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let line = |v: &Self| v.editor.buffer().char_to_line(v.editor.primary().range().start);
        let before = line(self);
        self.run(cx, |e| e.select(range.start, range.end));
        let after = line(self);
        if !self.is_input() && after.abs_diff(before) > 1 {
            self.landing = Some((after, Instant::now()));
        }
    }

    /// Move the selection and highlight the target range, which may also be a cursor position.
    pub(crate) fn select_with_highlight(&mut self, selection: Range<usize>, range: Range<usize>, cx: &mut Context<Self>) {
        self.run(cx, |e| e.select(selection.start, selection.end));
        self.landing = None;
        self.highlight(range, true, cx);
    }

    /// Peek holds its own focus. Highlight the target line in the preview without taking that focus.
    pub(crate) fn select_peek_target(&mut self, target: Range<usize>, cx: &mut Context<Self>) {
        let line = self.editor.buffer().char_to_line(target.start);
        let start = self.editor.buffer().line_start(line);
        self.run(cx, |e| e.select(target.start, target.end));
        self.highlight(start..start, false, cx);
    }

    fn highlight(&self, range: Range<usize>, require_focus: bool, cx: &Context<Self>) {
        if !cx.reduce_motion() {
            self.navigation_highlight.set(Some(NavigationHighlight {
                selection: self.editor.primary().range(),
                range,
                version: self.editor.version(),
                started: Instant::now(),
                require_focus,
            }));
        }
    }

    /// An input (find bar, picker, commit message), not a document editor: no highlight effects.
    fn is_input(&self) -> bool {
        self.single_line || self.multiline
    }

    /// Highlight `ranges` (offsets in the current text) briefly, then fade.
    fn flash(&mut self, ranges: Vec<Range<usize>>) {
        if !self.is_input() && !ranges.is_empty() {
            self.flash = Some((ranges, self.editor.version(), Instant::now()));
        }
    }

    /// Highlight the part changed since `before` (one range from the start to the end of the change).
    fn flash_changes(&mut self, before: &Buffer) {
        let changed = self.editor.buffer().changed_range(before).map(|(_, new)| new);
        self.flash(changed.into_iter().collect());
    }

    /// `run` for commands that change text other than typing (undo, redo, paste): the changed part
    /// is highlighted briefly.
    fn run_flashing(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Editor)) {
        if self.is_input() {
            return self.run(cx, f);
        }
        // The rope shares nodes: this copy is O(1).
        let before = self.editor.buffer().clone();
        self.run(cx, f);
        self.flash_changes(&before);
    }

    /// The file contents changed on disk (Claude, an external formatter, git): reload and highlight the changed
    /// part.
    pub(crate) fn reload_from_disk(&mut self, text: &str, cx: &mut Context<Self>) {
        let before = self.editor.buffer().clone();
        self.editor.reload(text);
        self.flash_changes(&before);
        cx.notify();
    }

    /// Highlight all matches of `query` (or clear the highlight with `None`).
    pub fn set_search(&mut self, query: Option<Query>, cx: &mut Context<Self>) {
        self.search = query;
        self.matches_version = None;
        self.refresh_matches();
        cx.notify();
    }

    fn refresh_matches(&mut self) {
        let version = self.editor.version();
        match &self.search {
            Some(query) if self.matches_version != Some(version) => {
                self.matches = self.editor.find_all(query);
                self.matches_version = Some(version);
            }
            Some(_) => {}
            None => self.matches.clear(),
        }
    }

    /// Base version contents (git index) for the change markers in the gutter; `None` turns them off.
    pub(crate) fn set_diff_base(&mut self, base: Option<String>, cx: &mut Context<Self>) {
        if base != self.diff_base {
            self.diff_base = base;
            self.diff_base_gen += 1;
            self.diff_version = None;
            self.refresh_diff();
            cx.notify();
        }
    }

    /// Git diff hunk containing line `line` (removed lines: right below it).
    pub(crate) fn hunk_at(&self, line: usize) -> Option<git::LineChange> {
        self.line_changes
            .iter()
            .find(|c| c.lines.contains(&line) || (c.lines.is_empty() && (c.lines.start == line || c.lines.start == line + 1)))
            .cloned()
    }

    /// Hunks intersecting the selection (or containing the cursor line), sorted by line.
    pub(crate) fn selected_hunks(&self) -> Vec<git::LineChange> {
        let buffer = self.editor.buffer();
        let ranges: Vec<Range<usize>> = self
            .editor
            .selections()
            .iter()
            .map(|s| {
                let r = s.range();
                buffer.char_to_line(r.start)..buffer.char_to_line(r.end) + 1
            })
            .collect();
        self.line_changes
            .iter()
            .filter(|c| {
                // A removal hunk (empty range) also counts as occupying the line right above it.
                let lines = c.lines.start.saturating_sub(usize::from(c.lines.is_empty()))..c.lines.end.max(c.lines.start + 1);
                ranges.iter().any(|r| r.start < lines.end && lines.start < r.end)
            })
            .cloned()
            .collect()
    }

    /// Git index contents (gutter diff base), if any.
    pub(crate) fn diff_base(&self) -> Option<&str> {
        self.diff_base.as_deref()
    }

    /// (document version, diff base generation): changes if the contents or the diff base change.
    pub(crate) fn diff_key(&self) -> (u64, u64) {
        (self.editor.version(), self.diff_base_gen)
    }

    /// Revert `hunks` to the index contents as one undo step.
    pub(crate) fn revert_hunks(&mut self, hunks: &[git::LineChange], cx: &mut Context<Self>) {
        let Some(base) = self.diff_base.clone() else { return };
        let text = self.editor.text();
        let edits = hunks
            .iter()
            .map(|c| {
                let (range, new) = git::splice_lines(&base, &c.base, &text, &c.lines);
                (text[..range.start].chars().count()..text[..range.end].chars().count(), new)
            })
            .collect();
        self.apply_edits_in_place(edits, cx);
    }

    /// Move the cursor to the start of the next hunk (`forward`) or the previous one, wrapping around.
    pub(crate) fn go_to_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        let buffer = self.editor.buffer();
        let line = buffer.char_to_line(self.editor.primary().head);
        let starts: Vec<usize> = self.line_changes.iter().map(|c| c.lines.start.min(buffer.len_lines() - 1)).collect();
        let target = match forward {
            true => starts.iter().find(|&&s| s > line).or(starts.first()),
            false => starts.iter().rev().find(|&&s| s < line).or(starts.last()),
        };
        let offset = target.map(|&t| buffer.line_start(t));
        drop(buffer);
        if let Some(offset) = offset {
            self.select_range(offset..offset, cx);
        }
    }

    /// Resolve the conflict block starting at line `start`.
    fn resolve_conflict(&mut self, start: usize, resolution: editor::conflict::Resolution, cx: &mut Context<Self>) {
        let Some(conflict) = self.conflicts.iter().find(|c| c.start == start) else { return };
        let edit = conflict.resolve(&self.editor.buffer(), resolution);
        self.replace_ranges(vec![edit], cx);
    }

    fn refresh_conflicts(&mut self) {
        let version = self.editor.version();
        if self.conflict_version == Some(version) || self.single_line {
            return;
        }
        self.conflict_version = Some(version);
        let buffer = self.editor.buffer();
        self.conflicts = editor::conflict::conflicts(&buffer);
        // Titles and command names match VS Code's built-in merge-conflict extension.
        self.conflict_lenses = self
            .conflicts
            .iter()
            .map(|c| {
                let item = |title: &str, command: &str| (title.to_string(), serde_json::json!({"command": command, "arguments": [c.start]}));
                CodeLens {
                    offset: buffer.line_start(c.start),
                    items: vec![
                        item("Accept Current Change", "merge-conflict.accept.current"),
                        item("Accept Incoming Change", "merge-conflict.accept.incoming"),
                        item("Accept Both Changes", "merge-conflict.accept.both"),
                    ],
                }
            })
            .collect();
    }

    pub(crate) fn refresh_diff(&mut self) {
        self.refresh_conflicts();
        let version = self.editor.version();
        match &self.diff_base {
            Some(base) if self.diff_version != Some(version) => {
                self.line_changes = git::line_changes(base, &self.editor.text());
                self.diff_version = Some(version);
            }
            Some(_) => {}
            None => self.line_changes.clear(),
        }
    }

    /// Show the content as `•` (password input).
    /// Make this editor one side of a diff tab (see `diff_side`).
    pub(crate) fn set_diff_side(&mut self, read_only: bool) {
        (self.diff_side, self.read_only) = (true, read_only);
        self.apply_settings();
    }

    pub(crate) fn set_diff_decor(&mut self, decor: DiffDecor, cx: &mut Context<Self>) {
        if self.diff_decor != decor {
            self.diff_decor = decor;
            cx.notify();
        }
    }

    /// Vertical scroll position (synced between the sides of a diff tab).
    pub(crate) fn scroll_y(&self) -> Pixels {
        self.scroll.y
    }

    pub(crate) fn set_scroll_y(&mut self, y: Pixels, cx: &mut Context<Self>) {
        if self.scroll.y != y {
            self.scroll.y = y;
            self.autoscroll = false;
            self.scroll_anim.set(None);
            cx.notify();
        }
    }

    pub(crate) fn row_height(&self) -> Pixels {
        self.line_height()
    }

    pub(crate) fn set_masked(&mut self, masked: bool) {
        self.masked = masked;
    }

    pub(crate) fn set_placeholder(&mut self, text: String, cx: &mut Context<Self>) {
        if self.placeholder.as_ref() != Some(&text) {
            self.placeholder = Some(text);
            cx.notify();
        }
    }

    pub(crate) fn set_blame(&mut self, blame: Option<(usize, String)>, cx: &mut Context<Self>) {
        if blame != self.blame {
            self.blame = blame;
            cx.notify();
        }
    }

    /// Breakpoints drawn in the gutter: (0-based line, verified, shape).
    // ponytail: breakpoint lines don't shift when text above them is edited; upgrade with
    // anchors adjusted in `Editor::edit` if this becomes a problem.
    pub(crate) fn set_breakpoints(&mut self, mut breakpoints: Vec<(usize, bool, BreakpointKind)>, cx: &mut Context<Self>) {
        breakpoints.sort();
        if breakpoints != self.breakpoints {
            let now = Instant::now();
            let missing = |b: &(usize, bool, BreakpointKind), from: &[(usize, bool, BreakpointKind)]| !from.iter().any(|o| o.0 == b.0);
            let added = breakpoints.iter().filter(|b| missing(b, &self.breakpoints)).map(|b| (b.0, b.1, b.2, true, now));
            let removed = self.breakpoints.iter().filter(|b| missing(b, &breakpoints)).map(|b| (b.0, b.1, b.2, false, now));
            let changed: Vec<_> = added.chain(removed).collect();
            self.breakpoint_anim.retain(|a| now - a.4 < BREAKPOINT_IN && !changed.iter().any(|c| c.0 == a.0));
            if !cx.reduce_motion() {
                self.breakpoint_anim.extend(changed);
            }
            self.breakpoints = breakpoints;
            cx.notify();
        }
    }

    /// Line of the stopped debug frame (`None` = none); the cursor is moved there.
    pub(crate) fn set_debug_line(&mut self, line: Option<usize>, cx: &mut Context<Self>) {
        if line == self.debug_line {
            return;
        }
        self.debug_line = line;
        if line.is_none() {
            self.debug_glide.set(None);
        }
        if let Some(line) = line {
            let offset = self.editor.buffer().point_to_offset(line, 0);
            self.editor.set_cursor(offset);
            self.autoscroll = true;
        }
        cx.notify();
    }

    pub(crate) fn lightbulb(&self) -> Option<usize> {
        self.lightbulb
    }

    pub(crate) fn set_lightbulb(&mut self, line: Option<usize>, cx: &mut Context<Self>) {
        if line != self.lightbulb {
            self.lightbulb = line;
            cx.notify();
        }
    }

    /// The lightbulb is shown on this line: present, and not covered by a breakpoint or debug arrow.
    fn lightbulb_line(&self) -> Option<usize> {
        self.lightbulb.filter(|l| !self.breakpoints.iter().any(|b| b.0 == *l) && self.debug_line != Some(*l))
    }

    /// The line pointed at by `x`/`y` if that position is in the breakpoint column.
    /// The git hunk line under `position` if the position is on a gutter change bar.
    fn diff_mark_at(&self, position: Point<Pixels>) -> Option<usize> {
        let layout = self.layout.as_ref().filter(|_| !self.single_line && !self.line_changes.is_empty())?;
        let fold_w = if self.opts.folding { FOLD_COLUMN } else { 0. };
        let x = layout.text_origin_x - px(fold_w + 9.);
        // Up to just before the fold chevron column.
        if !(x - px(3.)..x + px(5.)).contains(&position.x) {
            return None;
        }
        let (line, _, false) = self.line_at_y(position.y)? else { return None };
        self.hunk_at(line.index).map(|_| line.index)
    }

    fn breakpoint_line_at(&self, position: Point<Pixels>) -> Option<usize> {
        let layout = self.layout.as_ref().filter(|_| !self.single_line && self.opts.glyph_margin)?;
        let column = layout.bounds.left()..layout.bounds.left() + px(BREAKPOINT_COLUMN + 4.);
        if !column.contains(&position.x) {
            return None;
        }
        match self.line_at_y(position.y)? {
            (line, _, false) => Some(line.index),
            _ => None,
        }
    }

    /// (index of the currently selected match, number of matches).
    pub fn match_status(&self) -> (Option<usize>, usize) {
        let sel = self.editor.primary().range();
        // Matches are sorted and non-overlapping; called every find bar render.
        let i = self.matches.binary_search_by_key(&sel.start, |m| m.start).ok().filter(|&i| self.matches[i] == sel);
        (i, self.matches.len())
    }

    /// Select the next/previous match from the current selection, wrapping at the ends.
    pub fn select_match(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        self.step_match(forward, true, cx)
    }

    fn step_match(&mut self, forward: bool, highlight: bool, cx: &mut Context<Self>) -> bool {
        self.refresh_matches();
        let sel = self.editor.primary().range();
        let Some((m, wrapped)) = next_match(&self.matches, &sel, forward) else { return false };
        self.run(cx, |e| e.select(m.start, m.end));
        self.landing = None;
        if highlight {
            self.highlight(m, false, cx);
        }
        wrapped
    }

    /// Replace the currently selected match (if any), then select the next match.
    pub fn replace_one(&mut self, query: &Query, replace: &str, cx: &mut Context<Self>) {
        self.refresh_matches();
        let sel = self.editor.primary().range();
        let changed = if self.matches.contains(&sel) {
            let matched = self.editor.buffer().slice(sel.start, sel.end);
            let text = query.replacement(&matched, replace);
            let count = text.chars().count();
            let changed = text != matched;
            let version = self.editor.version();
            self.run(cx, |e| e.replace_ranges(vec![(sel, text)]));
            (changed && self.editor.version() != version && !self.read_only).then(|| {
                let end = self.editor.primary().head;
                end.saturating_sub(count)..end
            })
        } else {
            None
        };
        self.step_match(true, changed.is_none(), cx);
        if let Some(range) = changed {
            self.highlight(range, false, cx);
        }
    }

    pub fn replace_all(&mut self, query: &Query, replace: &str, cx: &mut Context<Self>) -> usize {
        let mut n = 0;
        let version = self.editor.version();
        self.run(cx, |e| n = e.replace_all(query, replace));
        if !self.read_only && self.editor.version() != version { n } else { 0 }
    }

    /// File name for the tab and window title.
    /// Keybinding context: `Editor`, plus `markdown` for Markdown documents (Ctrl+B there
    /// makes text bold instead of closing the sidebar).
    fn key_context(&self) -> &'static str {
        match !self.single_line && self.editor.language().is_some_and(|l| l.name == "Markdown") {
            true => "Editor markdown",
            false => "Editor",
        }
    }

    pub fn title(&self) -> String {
        self.editor
            .path()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| match self.editor.untitled_number() {
                0 => "Untitled".into(),
                n => format!("Untitled-{n}"),
            })
    }

    /// Cursor offset and top visible line (fractional), for folder sessions.
    pub(crate) fn view_state(&self) -> (usize, f32) {
        let head = self.editor.primary().head;
        if let Some(top) = self.pending_top.get() {
            return (head, top);
        }
        let rows = self.rows();
        let row = (self.scroll.y / self.line_height()).max(0.);
        let (line, ..) = rows.row_to_line(row as usize);
        // The fraction is spread evenly over the rows of a wrapped line (inverse of `scroll_to_line`).
        let fraction = (row - rows.line_to_row(line) as f32) / rows.map.wraps.rows(line) as f32;
        (head, line as f32 + fraction.clamp(0., 0.99))
    }

    /// Restore [`Self::view_state`]; no autoscroll so the scroll isn't pulled to the cursor.
    /// Its scroll position is only computed at the next layout, after word wrap is measured.
    pub(crate) fn restore_view_state(&mut self, cursor: usize, top_line: f32, cx: &mut Context<Self>) {
        let len = self.editor.buffer().len_chars();
        self.editor.set_cursor(cursor.min(len));
        self.pending_top.set(Some(top_line.max(0.)));
        self.autoscroll = false;
        cx.notify();
    }

    /// Scroll so line `line` (may be fractional) is at the very top, without moving the cursor (scroll
    /// Markdown Preview → editor). The fraction on a wrapped line is spread evenly over its rows.
    pub(crate) fn scroll_to_line(&mut self, line: f32, cx: &mut Context<Self>) {
        let rows = self.rows();
        let whole = line.max(0.).floor();
        let n = rows.map.wraps.rows(whole as usize) as f32;
        self.scroll.y = self.line_height() * (rows.line_to_row(whole as usize) as f32 + (line - whole) * n);
        self.autoscroll = false;
        self.scroll_anim.set(None);
        cx.notify();
    }

    // ---------- word wrap ----------

    /// The `editor.wordWrap` in effect: single-line inputs aren't wrapped, the composer is always
    /// wrapped, document editors follow settings unless overridden by View: Toggle Word Wrap.
    fn word_wrap(&self) -> &str {
        match (self.multiline, self.single_line, self.editor.word_wrap_override()) {
            _ if self.diff_side => "off",
            (true, ..) => "on",
            (false, true, _) => "off",
            (false, false, Some(false)) => "off",
            (false, false, Some(true)) if self.opts.word_wrap == "off" => "on",
            _ => self.opts.word_wrap.as_str(),
        }
    }

    /// Alt+Z: like VS Code, the first toggle flips word wrap for this document, the second toggle
    /// goes back to settings.
    fn toggle_word_wrap(&mut self, cx: &mut Context<Self>) {
        let next = match self.editor.word_wrap_override() {
            Some(_) => None,
            None => Some(self.word_wrap() == "off"),
        };
        self.editor.set_word_wrap_override(next);
        self.autoscroll = true;
        cx.notify();
    }

    /// Inlay hint font and size (`editor.inlayHints.fontFamily` / `fontSize`).
    fn inlay_style(&self) -> (Font, Pixels) {
        let font = Font { family: self.opts.inlay_hints_font().to_string().into(), ..self.font.clone() };
        let size = if self.ui_font.is_some() { self.font_size } else { px(self.opts.inlay_hints_font_size()) };
        (font, size)
    }

    /// Word wrap cache key for a text area `text_width` wide with `char_width` per
    /// column; `None` = not wrapped.
    fn wrap_key(&self, text_width: Pixels, char_width: Pixels) -> Option<wrap::WrapKey> {
        let width = wrap::wrap_width(self.word_wrap(), self.opts.word_wrap_column, text_width, char_width)?;
        let (inlay_font, inlay_size) = self.inlay_style();
        Some(wrap::WrapKey {
            width,
            font: self.font.clone(),
            font_size: self.font_size,
            tab_size: self.tab_size,
            indent: wrap::WrapIndent::parse(&self.opts.wrapping_indent),
            inlay_font,
            inlay_size,
        })
    }

    /// Word wrap break points for the current text, with the text area width of the last layout
    /// (never drawn yet: not wrapped).
    fn current_wraps(&self, cx: &App) -> Rc<WrapMap> {
        let key = self.layout.as_ref().and_then(|l| self.wrap_key(l.text_width, l.char_width));
        self.wrap.borrow_mut().map(key.as_ref(), &self.editor.buffer(), self.editor.version(), &self.inlays, cx)
    }

    /// Hand the latest break points to `Editor` so ↑/↓/Home/End move per display row,
    /// also for text edited after the last frame.
    fn sync_wraps(&mut self, cx: &App) {
        self.refresh_decorations();
        let map = self.current_wraps(cx);
        self.editor.set_wrap_map(map);
    }

    /// Number of display rows (wrapped lines counted per row), at least 1: composer height.
    pub(crate) fn row_count(&self, cx: &App) -> usize {
        let map = DisplayMap { folds: self.editor.fold_map(), wraps: self.current_wraps(cx) };
        self.rows_from(map).row_count().max(1)
    }

    fn line_height(&self) -> Pixels {
        match self.single_line {
            // Inputs follow their box height (`Workspace::input_box`), not `editor.lineHeight`.
            true => (self.font_size * 1.5).round(),
            false => px(self.opts.line_height_px()),
        }
    }

    /// Ctrl+↑/↓: scroll `rows` rows without moving the cursor.
    // ponytail: the cursor may go off screen (VS Code pulls it to the viewport edge); the next cursor
    // action scrolls back to the cursor.
    fn scroll_rows(&mut self, rows: f32, cx: &mut Context<Self>) {
        self.scroll.y = (self.scroll.y + self.line_height() * rows).max(px(0.)).min(self.max_scroll_y());
        self.autoscroll = false;
        self.scroll_anim.set(None);
        cx.notify();
    }

    /// One indentation level (Tab and automatic indentation).
    pub(crate) fn indent_unit(&self) -> String {
        if self.insert_spaces { " ".repeat(self.tab_size) } else { "\t".into() }
    }

    fn run(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Editor)) {
        self.navigation_highlight.set(None);
        self.sync_wraps(cx);
        let version = self.editor.version();
        f(&mut self.editor);
        // Read-only editor with no other history: undo reverts exactly the edit just made.
        if self.read_only && self.editor.version() != version {
            self.editor.undo();
        }
        self.hover = None;
        self.hover_wait = None;
        self.filter_completion(cx);
        self.resolve_selected(cx);
        if let Some((_, line)) = self.signature
            && self.editor.buffer().char_to_line(self.editor.primary().head) != line
        {
            self.signature = None;
        }
        self.marked = None;
        self.autoscroll = true;
        self.last_activity = Instant::now();
        self.scroll_anim.set(None);
        self.refresh_matches();
        cx.notify();
    }

    fn run_fold(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Self, &mut Context<Self>)) {
        let before = (!cx.reduce_motion()).then(|| self.editor.fold_map());
        f(self, cx);
        if let Some(before) = before.filter(|before| *before != self.editor.fold_map()) {
            let rows = |l: &VisibleLine| l.segs.iter().map(|s| GhostRow { line: l.index, row: l.row + s.k, x: s.x, shaped: s.shaped.clone() }).collect::<Vec<_>>();
            let ghosts = self.layout.iter().flat_map(|layout| layout.lines.iter().flat_map(rows)).collect();
            self.fold_transition.set(Some(FoldTransition { before, version: self.editor.version(), start: Instant::now(), ghosts: Rc::new(ghosts) }));
        }
    }

    fn move_tabstop(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        if !self.editor.next_tabstop(forward) {
            return false;
        }
        self.run(cx, |_| {});
        self.highlight(self.editor.primary().range(), true, cx);
        true
    }

    // ---------- language server ----------

    /// Diagnostics with ranges in the current text.
    pub(crate) fn set_diagnostics(&mut self, mut diagnostics: Vec<Diagnostic>, cx: &mut Context<Self>) {
        self.refresh_decorations();
        diagnostics.sort_by_key(|d| (d.range.start, d.severity));
        if diagnostics != self.diagnostics {
            let now = Instant::now();
            let old = std::mem::take(&mut self.squiggle_born);
            self.squiggle_born = diagnostics.iter().map(|d| (squiggle_key(d), now)).collect();
            for (key, born) in &mut self.squiggle_born {
                if let Some(t) = old.get(key) {
                    *born = *t;
                }
            }
            self.squiggle_until = self.squiggle_born.values().max().map_or(now, |t| *t + SQUIGGLE_DRAW);
            self.diagnostics = diagnostics;
            cx.notify();
        }
    }

    /// Symbol usage highlights for text version `version`.
    pub(crate) fn set_highlights(&mut self, highlights: Vec<(Range<usize>, bool)>, version: u64, cx: &mut Context<Self>) {
        if (&highlights, version) != (&self.highlights, self.highlights_version) {
            (self.highlights, self.highlights_version) = (highlights, version);
            cx.notify();
        }
    }

    /// `offset` is inside one of the still-valid usage highlights.
    pub(crate) fn highlight_contains(&self, offset: usize) -> bool {
        self.highlights_version == self.editor.version() && self.highlights.iter().any(|(r, _)| r.start <= offset && offset <= r.end)
    }

    /// Inlay hints with offsets in `base` (the text of version `version` the server saw when
    /// requested).
    pub(crate) fn set_inlays(&mut self, inlays: Vec<Inlay>, base: Buffer, version: u64, cx: &mut Context<Self>) {
        self.replace_inlays(false, inlays, base, version, cx);
    }

    /// Color swatches (`Inlay::color`), with offsets in `base` like `set_inlays`.
    pub(crate) fn set_colors(&mut self, colors: Vec<Inlay>, base: Buffer, version: u64, cx: &mut Context<Self>) {
        self.replace_inlays(true, colors, base, version, cx);
    }

    /// Replace inlay hints (`colors` = false) or only the color swatches; the others stay.
    fn replace_inlays(&mut self, colors: bool, mut inlays: Vec<Inlay>, base: Buffer, version: u64, cx: &mut Context<Self>) {
        if inlays.is_empty() && !self.inlays.iter().any(|i| i.color.is_some() == colors) {
            return;
        }
        self.refresh_decorations();
        if version != self.editor.version()
            && let Some((old, new)) = self.editor.buffer().changed_range(&base)
        {
            shift_inlays(&mut inlays, &old, &new);
        }
        inlays.extend(self.inlays.drain(..).filter(|i| i.color.is_some() != colors));
        inlays.sort_by_key(|i| (i.offset, !i.attach_left));
        // Lines whose inlays changed are re-measured for word wrap.
        let buffer = self.editor.buffer().clone();
        let mut lines: Vec<usize> = self.inlays.iter().chain(&inlays).map(|i| buffer.char_to_line(i.offset.min(buffer.len_chars()))).collect();
        lines.dedup();
        self.wrap.get_mut().invalidate(&buffer, self.editor.version(), lines);
        self.inlays = inlays;
        cx.notify();
    }

    /// Semantic tokens with offsets in `base` (the text of version `version` when requested).
    pub(crate) fn set_semantic(&mut self, mut tokens: Vec<SemanticToken>, base: Buffer, version: u64, cx: &mut Context<Self>) {
        if tokens.is_empty() && self.semantic.is_empty() {
            return;
        }
        self.refresh_decorations();
        if version != self.editor.version()
            && let Some((old, new)) = self.editor.buffer().changed_range(&base)
        {
            shift_tokens(&mut tokens, &old, &new);
        }
        tokens.sort_by_key(|t| t.range.start);
        self.semantic = tokens;
        cx.notify();
    }

    /// Code lenses with offsets in `base` (the text of version `version` when requested).
    pub(crate) fn set_code_lenses(&mut self, mut lenses: Vec<CodeLens>, base: Buffer, version: u64, cx: &mut Context<Self>) {
        if lenses == self.lenses {
            return;
        }
        self.refresh_decorations();
        if version != self.editor.version()
            && let Some((old, new)) = self.editor.buffer().changed_range(&base)
        {
            lenses.retain_mut(|l| shift_offset(l.offset, false, &old, &new).map(|o| l.offset = o).is_some());
        }
        lenses.sort_by_key(|l| l.offset);
        self.lenses = lenses;
        cx.notify();
    }

    /// The code lens command just clicked (taken once).
    pub(crate) fn take_clicked_lens(&mut self) -> Option<serde_json::Value> {
        self.clicked_lens.take()
    }

    /// Display rows: this editor's folds, the last layout's word wrap, plus code lens rows.
    fn rows(&self) -> Rows {
        self.rows_from(self.editor.display_map())
    }

    fn rows_from(&self, map: DisplayMap) -> Rows {
        let buffer = self.editor.buffer();
        let lens_lines = self.lenses.iter().chain(&self.conflict_lenses).map(|l| buffer.char_to_line(l.offset.min(buffer.len_chars())));
        let zones: Vec<(usize, usize)> = self.diff_decor.zones.iter().map(|(l, rows)| (*l, rows.len())).collect();
        Rows::new(map, lens_lines.collect(), &zones, buffer.len_lines())
    }

    /// Document lines that are roughly visible (from the scroll position; before the first draw
    /// assumed to be 80 lines tall). Word wrap is taken for the current text: `Editor` drops its break
    /// points on every edit until the next render, and without them display rows would be read as lines.
    pub(crate) fn visible_lines(&self, cx: &App) -> Range<usize> {
        let lh = self.line_height();
        let height = self.layout.as_ref().map_or(lh * 80., |l| l.bounds.size.height);
        let map = self.rows_from(DisplayMap { folds: self.editor.fold_map(), wraps: self.current_wraps(cx) });
        let total = self.editor.buffer().len_lines();
        let first = (self.scroll.y / lh).floor().max(0.) as usize;
        let rows = (height / lh).ceil() as usize + 1;
        let a = map.row_to_line(first).0.min(total);
        a..(map.row_to_line(first + rows).0 + 1).clamp(a, total)
    }

    /// Shift inlay hints and diagnostics along with the edits since `decor_base`, then make the current text
    /// the base. Those inside replaced text disappear until the server resends them.
    fn refresh_decorations(&mut self) {
        let version = self.editor.version();
        if self.decor_base.as_ref().is_some_and(|(_, v)| *v == version) {
            return;
        }
        let buffer = self.editor.buffer().clone();
        let empty = self.inlays.is_empty() && self.diagnostics.is_empty() && self.semantic.is_empty() && self.lenses.is_empty();
        if let Some((base, _)) = self.decor_base.as_ref().filter(|_| !empty)
            && let Some((old, new)) = buffer.changed_range(base)
        {
            shift_inlays(&mut self.inlays, &old, &new);
            shift_tokens(&mut self.semantic, &old, &new);
            self.lenses.retain_mut(|l| shift_offset(l.offset, false, &old, &new).map(|o| l.offset = o).is_some());
            // Typing at the edge of a range doesn't widen it.
            self.diagnostics.retain_mut(|d| match (shift_offset(d.range.start, true, &old, &new), shift_offset(d.range.end, false, &old, &new)) {
                (Some(a), Some(b)) => {
                    d.range = a..b.max(a);
                    true
                }
                _ => false,
            });
        }
        self.decor_base = Some((buffer, version));
    }

    /// Range of the word (letters, digits, `_`) around `offset`; empty if none.
    pub(crate) fn word_range(&self, offset: usize) -> Range<usize> {
        let buffer = self.editor.buffer();
        let rope = buffer.rope();
        let offset = offset.min(rope.len_chars());
        let start = offset - rope.chars_at(offset).reversed().take_while(|c| is_word_char(*c)).count();
        let end = offset + rope.chars_at(offset).take_while(|c| is_word_char(*c)).count();
        start..end
    }

    /// Edits from a language server (format, rename) as one undo step.
    pub(crate) fn apply_lsp_edits(&mut self, edits: Vec<(Range<usize>, String)>, cx: &mut Context<Self>) {
        if edits.is_empty() {
            return;
        }
        // One edit (Local History, an external formatter) may replace the whole file: only the part
        // that actually changed is highlighted.
        let before = (edits.len() == 1).then(|| self.editor.buffer().clone());
        let mut ranges = Vec::new();
        self.run(cx, |e| ranges = e.apply_edits(edits));
        match before {
            Some(before) => self.flash_changes(&before),
            None => self.flash(ranges),
        }
    }

    /// Edits from another view (Markdown Preview checkbox): one undo step, selection kept and
    /// no autoscroll.
    pub(crate) fn apply_edits_in_place(&mut self, edits: Vec<(Range<usize>, String)>, cx: &mut Context<Self>) {
        let ranges = self.editor.apply_edits(edits);
        self.flash(ranges);
        self.refresh_matches();
        cx.notify();
    }

    /// Replace ranges (sorted, non-overlapping) as one undo step; cursor to the end of the
    /// replacement text and scrolled into view.
    pub(crate) fn replace_ranges(&mut self, edits: Vec<(Range<usize>, String)>, cx: &mut Context<Self>) {
        self.run(cx, |e| e.replace_ranges(edits));
    }

    /// The first line has scrolled up out of view (breadcrumb shadow).
    pub(crate) fn scrolled(&self) -> bool {
        self.scroll.y > px(0.)
    }

    /// `None` if the completion menu is closed, otherwise whether its list is incomplete.
    pub(crate) fn completion_state(&self) -> Option<bool> {
        self.completion.as_ref().map(|c| c.incomplete)
    }

    /// Show suggestions for the word starting at `start` (if the cursor is still there).
    pub(crate) fn set_completion(&mut self, start: usize, items: Vec<CompletionItem>, incomplete: bool, cx: &mut Context<Self>) {
        // A re-requested list (still open) doesn't glow from the start again.
        let opened = self.completion.as_ref().map_or_else(Instant::now, |c| c.opened);
        self.completion = (!items.is_empty()).then_some(Completion { start, items, matches: Vec::new(), selected: 0, glide: Default::default(), opened, incomplete });
        self.filter_completion(cx);
        self.resolve_selected(cx);
        cx.notify();
    }

    /// Re-filter suggestions. Like VS Code, suggestions carrying a `textEdit` are matched against the text
    /// from the start of their range up to the cursor (may contain `-`, `$`, `@`, `.`: `font-`, `--var`);
    /// other suggestions against the text from the word start. The menu closes if nothing matches.
    fn filter_completion(&mut self, cx: &mut App) {
        let Some(c) = &mut self.completion else { return };
        let head = self.editor.primary().head;
        let buffer = self.editor.buffer();
        if head > buffer.len_chars() {
            self.completion = None;
            return;
        }
        let after_space = c.start == 0 || buffer.rope().char(c.start - 1).is_whitespace();
        let word = item_prefix(&buffer, c.start, head).filter(|p| p.chars().all(is_word_char));
        {
            let mut own: Option<(usize, Option<String>)> = None;
            let mut scored: Vec<(i64, &str, usize)> = Vec::new();
            for (i, item) in c.items.iter().enumerate() {
                let p = match item.replace_tail {
                    Some(_) => {
                        if own.as_ref().is_none_or(|(s, _)| *s != item.start) {
                            own = Some((item.start, item_prefix(&buffer, item.start, head)));
                        }
                        own.as_ref().and_then(|(_, p)| p.as_deref())
                    }
                    None => word.as_deref(),
                };
                if let Some(s) = p.and_then(|p| project::fuzzy_score(p, &item.filter)) {
                    scored.push((s, item.sort.as_str(), i));
                }
            }
            let prefix = word.unwrap_or_default();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
            let candidates: Vec<Candidate> = scored
                .iter()
                .map(|&(score, _, i)| {
                    let item = &c.items[i];
                    Candidate { label: &item.label, kind: item.kind, preselect: item.preselect, score }
                })
                .collect();
            let scope = suggest_memory::scope(self.project.as_deref(), self.editor.language().map_or("", |l| l.name));
            let selected = memory(cx).select(&self.opts.suggest_selection, &scope, &prefix, prefix.is_empty() && after_space, &candidates);
            c.matches = scored.into_iter().map(|(.., i)| i).collect();
            c.selected = selected;
            c.glide.reset();
            if !c.matches.is_empty() {
                return;
            }
        }
        self.completion = None;
    }

    fn move_completion(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(c) = &mut self.completion {
            c.selected = (c.selected as isize + delta).rem_euclid(c.matches.len() as isize) as usize;
            cx.notify();
        }
        self.resolve_selected(cx);
    }

    /// The highlighted suggestion isn't resolved by the server yet: ask the workspace to resolve it (once).
    fn resolve_selected(&mut self, cx: &mut Context<Self>) {
        let Some(c) = &mut self.completion else { return };
        let Some(item) = c.matches.get(c.selected).map(|&i| (i, &mut c.items[i])) else { return };
        let (i, item) = item;
        if item.resolve == Resolve::Unresolved {
            item.resolve = Resolve::Pending;
            cx.emit(EditorEvent::ResolveCompletion(i, item.raw.clone()));
        }
    }

    /// Result of `completionItem/resolve` for suggestion `index` whose raw item is `raw` (ignored
    /// if the list has changed).
    pub(crate) fn completion_resolved(&mut self, index: usize, raw: &serde_json::Value, docs: String, additional: Vec<(Range<usize>, String)>, cx: &mut Context<Self>) {
        let Some(item) = self.completion.as_mut().and_then(|c| c.items.get_mut(index)).filter(|item| item.raw == *raw) else { return };
        if !docs.is_empty() {
            item.docs = docs;
        }
        if !additional.is_empty() {
            item.additional = additional;
        }
        item.resolve = Resolve::Done;
        cx.notify();
    }

    /// Accept the highlighted suggestion at all cursors. `alternative` (Shift+Enter, Shift+Tab): use
    /// the opposite of `editor.suggest.insertMode`.
    fn accept_completion(&mut self, alternative: bool, cx: &mut Context<Self>) {
        let Some(c) = self.completion.take() else { return };
        let Some(item) = c.matches.get(c.selected).map(|&i| &c.items[i]) else { return };
        // No resolve response yet: its additional edits are requested afterwards.
        if item.resolve != Resolve::Done && item.additional.is_empty() {
            cx.emit(EditorEvent::CompletionAccepted(item.raw.clone()));
        }
        let head = self.editor.primary().head;
        let start = item.start.min(head);
        let tail = match ((self.opts.suggest_insert_mode == "replace") != alternative, item.replace_tail) {
            (false, _) => 0,
            (true, Some(tail)) => tail,
            (true, None) => self.word_range(head).end.saturating_sub(head),
        };
        let (prefix, mut edits) = {
            let buffer = self.editor.buffer();
            let ranges: Vec<_> = self.editor.selections().iter().map(|s| s.range()).collect();
            (buffer.slice(start, head), completion_edits(&buffer, &ranges, start..head, tail, &item.text))
        };
        let scope = suggest_memory::scope(self.project.as_deref(), self.editor.language().map_or("", |l| l.name));
        suggest_memory::memorize(cx, &scope, &prefix, &item.label, item.kind);
        let cursors = edits.len();
        edits.extend(item.additional.iter().cloned());
        let stops = item.tabstops.clone();
        let mut inserted = Vec::new();
        self.run(cx, |e| {
            inserted = e.apply_edits(edits);
            inserted.truncate(cursors);
            e.start_snippet(
                stops.into_iter().map(|s| inserted.iter().flat_map(|b| s.iter().map(move |r| b.start + r.start..b.start + r.end)).collect()).collect(),
            );
        });
        inserted.retain(|r| !r.is_empty());
        if !self.read_only {
            self.flash(inserted);
        }
    }

    pub(crate) fn signature_open(&self) -> bool {
        self.signature.is_some()
    }

    /// Show (or close, with `None`) signature help on the cursor line.
    pub(crate) fn set_signature(&mut self, signature: Option<Signature>, cx: &mut Context<Self>) {
        let line = self.editor.buffer().char_to_line(self.editor.primary().head);
        let signature = signature.map(|s| (s, line));
        if signature != self.signature {
            self.signature = signature;
            cx.notify();
        }
    }

    /// Start a hover at `offset` (from the keyboard or a resting mouse): diagnostics show
    /// immediately, the language server content follows via `show_hover`.
    pub(crate) fn begin_hover(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.hover_wait = Some((offset, Task::ready(())));
        self.show_hover(offset, None, cx);
    }

    /// The offset whose hover is being awaited; server responses for other offsets are ignored.
    pub(crate) fn hover_target(&self) -> Option<usize> {
        self.hover_wait.as_ref().map(|(o, _)| *o)
    }

    /// Hover popup at `offset`: the diagnostic messages there, plus content from the language server.
    pub(crate) fn show_hover(&mut self, offset: usize, lsp: Option<(Option<Range<usize>>, String)>, cx: &mut Context<Self>) {
        if self.color_picker.is_some() {
            return;
        }
        let word = self.word_range(offset);
        let mut range = if word.is_empty() { offset..offset + 1 } else { word };
        let mut parts = Vec::new();
        for d in self.diagnostics.iter().filter(|d| d.range.contains(&offset) || d.range.start == offset) {
            parts.push(d.message.clone());
            range = range.start.min(d.range.start)..range.end.max(d.range.end);
        }
        if let Some((lsp_range, text)) = lsp {
            if let Some(r) = lsp_range {
                range = range.start.min(r.start)..range.end.max(r.end);
            }
            parts.push(text);
        }
        if !parts.is_empty() {
            self.hover = Some(HoverPopup { range, text: parts.join("\n\n") });
            cx.notify();
        }
    }

    /// The mouse moves over text: close a hover no longer pointed at, and wait a moment
    /// before requesting a hover at the new position.
    fn track_hover(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let over_text = self.layout.as_ref().is_some_and(|l| position.x >= l.text_origin_x)
            && self.scroll_zone_at(position).is_none()
            && !self.on_lens_row(position.y);
        // No hover while the color picker is open (both attach to the same text).
        let offset = self.offset_for_position(position).filter(|_| over_text && !self.single_line && self.opts.hover_enabled && self.color_picker.is_none());
        // Over an inlay hint with a tooltip: its tooltip is shown, not the language server hover.
        if offset.is_some()
            && let Some((hint, _)) = self.inlay_at(position).filter(|(h, _)| !h.tooltip.is_empty())
        {
            let (o, text) = (hint.offset, hint.tooltip.clone());
            if self.hover.as_ref().is_none_or(|h| h.text != text) {
                self.hover = Some(HoverPopup { range: o..o, text });
                cx.notify();
            }
            self.hover_wait = None;
            return;
        }
        if let (Some(o), Some(h)) = (offset, &self.hover)
            && (h.range.contains(&o) || h.range.end == o)
        {
            return;
        }
        if self.hover.take().is_some() {
            cx.notify();
        }
        let Some(offset) = offset else {
            self.hover_wait = None;
            return;
        };
        if self.hover_target() == Some(offset) {
            return;
        }
        let delay = Duration::from_millis(self.opts.hover_delay);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                if this.hover_target() == Some(offset) {
                    this.show_hover(offset, None, cx);
                    cx.emit(EditorEvent::Hover(offset));
                }
            })
            .ok();
        });
        self.hover_wait = Some((offset, task));
    }

    /// Top-left corner of the character at `offset` (window coordinates), if its row is visible. The primary
    /// cursor at a word wrap break point uses the row where that cursor is drawn.
    fn point_for_offset(&self, offset: usize) -> Option<Point<Pixels>> {
        let layout = self.layout.as_ref()?;
        let (line, col) = self.editor.buffer().offset_to_point(offset.min(self.editor.buffer().len_chars()));
        let primary = self.editor.primary();
        let visible = layout.lines.iter().find(|l| l.index == line)?;
        let (row, x) = visible.pos(visible.display.col_to_byte(col), primary.head == offset && primary.upstream())?;
        let y = layout.bounds.top() + self.line_height() * row as f32 - self.scroll.y;
        Some(point(layout.text_origin_x - self.scroll.x + x, y))
    }

    /// Position of the primary cursor (window coordinates), if its line is visible.
    pub(crate) fn caret_point(&self) -> Option<Point<Pixels>> {
        self.point_for_offset(self.editor.primary().head)
    }

    /// Left point right below the primary cursor's line (or the editor's top edge if the line isn't
    /// visible) and the editor width: where the peek panel goes.
    pub(crate) fn peek_anchor(&self) -> Option<(Point<Pixels>, Pixels)> {
        let layout = self.layout.as_ref()?;
        let y = self.point_for_offset(self.editor.primary().head).map_or(layout.bounds.top(), |p| p.y + self.line_height());
        Some((point(layout.bounds.left(), y), layout.bounds.size.width))
    }

    fn render_completion(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = self.completion.as_ref()?;
        let origin = self.point_for_offset(c.start)?;
        let lh = self.line_height();
        let colors = self.colors;
        let prefix = self.editor.buffer().slice(c.start, self.editor.primary().head.max(c.start));
        let highlight = HighlightStyle { color: Some(colors.list_highlight), font_weight: Some(FontWeight::BOLD), ..Default::default() };
        let first = c.selected.saturating_sub(COMPLETION_ROWS - 1);
        let glide = c.glide.span(Some(c.selected), cx.reduce_motion(), window);
        let rows = c.matches.iter().enumerate().skip(first).take(COMPLETION_ROWS).map(|(row, &i)| {
            let item = &c.items[i];
            let label = StyledText::new(item.label.clone()).with_highlights(
                crate::workspace::match_ranges(&prefix, &item.label).into_iter().map(|r| (r, highlight)),
            );
            // The selection highlight is separate from the row content so it can glide.
            let slice = anim::glide_highlight(glide, row, f32::from(lh), 0., 4., colors.list_selected.into(), colors.focus.into());
            div()
                .id(row)
                .relative()
                .overflow_hidden()
                .flex()
                .items_center()
                .gap_2()
                .h(lh)
                .px_2()
                .rounded(px(4.))
                .cursor_pointer()
                .whitespace_nowrap()
                .children(slice)
                .child(kind_icon(item.kind, &colors))
                .child(div().flex_none().when(item.deprecated, |d| d.line_through().opacity(0.66)).child(label))
                .when(!item.signature.is_empty(), |d| {
                    d.child(div().flex_none().ml(px(-6.)).text_color(colors.description).child(item.signature.clone()))
                })
                .child(div().flex_1().min_w_0().truncate().text_right().text_color(colors.description).child(item.detail.clone()))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(c) = &mut this.completion {
                            c.selected = row;
                        }
                        this.accept_completion(false, cx);
                    }),
                )
                // The selected item's content is nudged slightly to the right, bouncing gently.
                .map(|d| gpui::AnimationExt::with_spring(d, ("completion-nudge", row), gpui::SpringAnimation::new(anim::SPRING).to(row == c.selected), |d, v| {
                    d.pl(px(8. + 3. * v.0))
                }))
        });
        let list = div()
            .id("completion")
            .occlude()
            .relative()
            .child(crate::pets::solid("completion"))
            .w(px(460.))
            .p_1()
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(colors.widget_border)
            .bg(colors.widget_background)
            .shadow_lg()
            .font(self.font.clone())
            .text_size(self.font_size * 0.9)
            .text_color(colors.foreground)
            .relative()
            .children(rows)
            .child(crate::agent_view::ember_border(colors.focus.into(), 6., c.opened, cx.reduce_motion()));
        // Documentation of the highlighted suggestion beside the list (filled by `completionItem/resolve`).
        let docs = c.matches.get(c.selected).map(|&i| &c.items[i].docs).filter(|d| !d.trim().is_empty()).map(|docs| {
            div()
                .id("completion-docs")
                .occlude()
                .w(px(360.))
                .max_h(lh * COMPLETION_ROWS as f32 + px(10.))
                .overflow_y_scroll()
                .px_3()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(colors.widget_border)
                .bg(colors.widget_background)
                .shadow_lg()
                .text_size(px(13.))
                .text_color(colors.description)
                .children(self.doc_lines(docs))
        });
        // The documentation can scroll: the solid body goes on its wrapper, not on its content.
        let docs = docs.map(|d| div().relative().child(d).child(crate::pets::solid("completion-docs")));
        let at = point(origin.x - px(8.), origin.y + lh);
        let popup = div().flex().items_start().gap_1().child(list).children(docs);
        Some(deferred(anchored().position(at).snap_to_window().child(popup)).with_priority(2).into_any_element())
    }

    fn render_signature(&self) -> Option<AnyElement> {
        let (sig, _) = self.signature.as_ref().filter(|_| self.hover.is_none())?;
        let origin = self.point_for_offset(self.editor.primary().head)?;
        let colors = self.colors;
        let highlight = HighlightStyle {
            color: Some(colors.list_highlight),
            font_weight: Some(FontWeight::BOLD),
            underline: Some(UnderlineStyle { thickness: px(1.), color: Some(colors.list_highlight), wavy: false }),
            ..Default::default()
        };
        let label = StyledText::new(sig.label.clone()).with_highlights(sig.active.clone().map(|r| (r, highlight)));
        let popup = div()
            .id("signature")
            .occlude()
            .max_w(px(640.))
            .max_h(px(240.))
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(colors.widget_border)
            .bg(colors.widget_background)
            .shadow_lg()
            .text_size(px(13.))
            .text_color(colors.foreground)
            .cursor_default()
            .child(div().font(self.font.clone()).child(label))
            .when(!sig.doc.is_empty(), |d| d.child(div().text_color(colors.description).child(sig.doc.clone())));
        let at = point(origin.x - px(8.), origin.y - px(2.));
        let popup = div().relative().child(popup).child(crate::pets::solid("signature"));
        Some(deferred(anchored().position(at).anchor(Anchor::BottomLeft).child(popup)).with_priority(2).into_any_element())
    }

    fn render_hover(&self) -> Option<AnyElement> {
        let h = self.hover.as_ref()?;
        let origin = self.point_for_offset(h.range.start)?;
        let colors = self.colors;
        let lines = self.doc_lines(&h.text);
        let popup = div()
            .id("hover")
            .occlude()
            .max_w(px(560.))
            .max_h(px(320.))
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(colors.widget_border)
            .bg(colors.widget_background)
            .shadow_lg()
            .text_size(px(13.))
            .text_color(colors.foreground)
            .cursor_default()
            .children(lines);
        let popup = div().relative().child(popup).child(crate::pets::solid("hover"));
        Some(deferred(anchored().position(origin).anchor(Anchor::BottomLeft).child(popup)).with_priority(2).into_any_element())
    }

    /// Inspect Editor Tokens and Scopes panel below the cursor: the token at the cursor, its TextMate scopes,
    /// the winning theme rule, and its semantic token.
    fn render_inspect(&self) -> Option<AnyElement> {
        if !self.inspect {
            return None;
        }
        let head = self.editor.primary().head;
        let origin = self.point_for_offset(head)?;
        let buffer = self.editor.buffer();
        let line = buffer.offset_to_point(head).0;
        let spans = self.editor.highlights(buffer.line_start(line)..buffer.line_start(line) + buffer.line_len(line));
        // The token containing the cursor, or the one ending exactly at the cursor (cursor at the end of a word).
        let at = |r: &Range<usize>| r.contains(&head);
        let before = |r: &Range<usize>| r.end == head && r.start < head;
        let span = spans.iter().find(|(r, _)| at(r)).or_else(|| spans.iter().find(|(r, _)| before(r)));
        let range = span.map(|(r, _)| r.clone()).unwrap_or_else(|| self.word_range(head));
        let semantic = self.semantic.iter().find(|t| at(&t.range)).or_else(|| self.semantic.iter().find(|t| before(&t.range)));
        let language = self.editor.language().map_or("Plain Text", |l| l.name);
        let rows = inspect_rows(&self.theme, language, span.map(|(_, s)| *s), semantic);

        let colors = self.colors;
        let text: String = buffer.slice(range.start, range.end.min(range.start + 60)).chars().map(|c| if c == '\n' { '⏎' } else { c }).collect();
        let title = div()
            .flex()
            .items_baseline()
            .gap_2()
            .child(div().font(self.font.clone()).text_color(colors.foreground).child(if text.is_empty() { " ".to_string() } else { text }))
            .child(div().text_color(colors.description).child(format!("{} chars", range.len())));
        let body = rows.into_iter().map(|row| match row {
            None => div().h(px(1.)).my_1().bg(colors.widget_border),
            Some((label, value)) => div()
                .flex()
                .gap_3()
                .child(div().flex_none().w(px(110.)).text_color(colors.description).child(label))
                .child(div().flex().flex_col().font(self.font.clone()).text_color(colors.foreground).children(value.lines().map(|l| l.to_string()))),
        });
        let popup = div()
            .id("inspect-tokens")
            .occlude()
            .min_w(px(320.))
            .max_w(px(640.))
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(colors.widget_border)
            .bg(colors.widget_background)
            .shadow_lg()
            .text_size(px(12.))
            .cursor_default()
            .child(title)
            .child(div().h(px(1.)).my_1().bg(colors.widget_border))
            .children(body);
        let at = point(origin.x - px(8.), origin.y + self.line_height());
        Some(deferred(anchored().position(at).snap_to_window().child(popup)).with_priority(2).into_any_element())
    }

    /// Documentation lines (hover, completion) from markdown.
    // ponytail: markdown only distinguishes its code blocks (monospace font); emphasis, links, and
    // `\` escapes are shown as is.
    fn doc_lines(&self, text: &str) -> Vec<gpui::Div> {
        let mut in_code = false;
        let mut lines = Vec::new();
        for line in text.lines() {
            if line.trim_start().starts_with("```") {
                in_code = !in_code;
                continue;
            }
            let text = if line.is_empty() { " ".to_string() } else { line.to_string() };
            lines.push(div().when(in_code, |d| d.font(self.font.clone()).text_color(self.colors.foreground)).child(text));
        }
        lines
    }

    fn column_select_by(&mut self, lines: isize, cols: isize, cx: &mut Context<Self>) {
        let tab = self.tab_size;
        self.run(cx, |e| e.column_select_move(lines, cols, tab));
    }

    fn page_lines(&self) -> usize {
        self.layout.as_ref().map_or(20, |l| ((l.bounds.size.height / self.line_height()) as usize).saturating_sub(1).max(1))
    }

    /// Without a selection, `editor.emptySelectionClipboard` copies/cuts the cursor line.
    // ponytail: a line copied without a selection is pasted at the cursor position, not above the
    // line like VS Code; tag its clipboard item if that behavior is needed.
    fn whole_line_clipboard(&self) -> bool {
        self.opts.empty_selection_clipboard && !self.single_line
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if self.masked {
            return;
        }
        let text = self.editor.copy_text(self.whole_line_clipboard());
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            cx.emit(EditorEvent::Copied);
        }
    }

    fn cut(&mut self, _: &Cut, _: &mut Window, cx: &mut Context<Self>) {
        if self.masked {
            return;
        }
        let whole = self.whole_line_clipboard();
        if self.editor.copy_text(whole).is_empty() {
            return;
        }
        let mut text = String::new();
        self.run(cx, |e| text = e.cut_text(whole));
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let mut text = text.replace("\r\n", "\n");
            if self.single_line && !self.multiline {
                text = text.replace('\n', " ");
            }
            self.run_flashing(cx, |e| e.insert(&text));
        }
    }

    // ---------- mouse ----------

    /// The visible line at height `y`, its segment (word wrap row), and whether `y` is already past
    /// the last line.
    fn line_at_y(&self, y: Pixels) -> Option<(&VisibleLine, usize, bool)> {
        let layout = self.layout.as_ref()?;
        let row = ((y - layout.bounds.top() + self.scroll.y) / self.line_height()).floor().max(0.) as usize;
        // Lens rows map to the line below them.
        let i = layout.lines.partition_point(|l| l.last_row() < row).min(layout.lines.len().checked_sub(1)?);
        let line = &layout.lines[i];
        Some((line, row.clamp(line.row, line.last_row()) - line.row, row > line.last_row()))
    }

    /// Inlay hint under the mouse, and the byte position within its hint text.
    fn inlay_at(&self, position: Point<Pixels>) -> Option<(&Inlay, usize)> {
        let layout = self.layout.as_ref()?;
        let (line, k, beyond) = self.line_at_y(position.y)?;
        if beyond || self.on_lens_row(position.y) {
            return None;
        }
        let byte = line.index_at(k, position.x - layout.text_origin_x + self.scroll.x)?;
        let k = line.inlays.iter().position(|r| r.contains(&byte))?;
        let buffer = self.editor.buffer();
        let start = buffer.line_start(line.index);
        let end = start + buffer.line_len(line.index);
        // Same order as when the line was shaped (see prepaint).
        let first = self.inlays.partition_point(|i| i.offset < start);
        let hint = self.inlays[first..].iter().take_while(|i| i.offset <= end).nth(k)?;
        Some((hint, byte - line.inlays[k].start))
    }

    /// `y` falls on a code lens row (not a text line).
    fn on_lens_row(&self, y: Pixels) -> bool {
        let Some(layout) = &self.layout else { return false };
        let row = ((y - layout.bounds.top() + self.scroll.y) / self.line_height()).floor().max(0.) as usize;
        !layout.lines.iter().any(|l| (l.row..=l.last_row()).contains(&row)) && layout.lines.last().is_some_and(|l| row < l.row)
    }

    /// Update `link`: the word whose glyph is exactly under `position` if `ctrl` is held
    /// (not merely the nearest, so the empty area after the end of a line doesn't count).
    fn update_link(&mut self, position: Point<Pixels>, ctrl: bool, cx: &mut Context<Self>) {
        let link = (ctrl && !self.single_line && self.scroll_zone_at(position).is_none() && !self.on_lens_row(position.y))
            .then(|| {
                let layout = self.layout.as_ref()?;
                let (line, k, beyond) = self.line_at_y(position.y)?;
                let byte = line.index_at(k, position.x - layout.text_origin_x + self.scroll.x).filter(|_| !beyond && position.x >= layout.text_origin_x)?;
                let offset = self.editor.buffer().point_to_offset(line.index, line.display.byte_to_col(byte));
                let c = self.editor.buffer().rope().get_char(offset)?;
                is_word_char(c).then(|| self.word_range(offset))
            })
            .flatten();
        if link != self.link {
            self.link = link;
            cx.notify();
        }
    }

    /// Sticky scroll slot and header line under `position`.
    fn sticky_at(&self, position: Point<Pixels>) -> Option<(usize, usize)> {
        let layout = self.layout.as_ref()?;
        layout.sticky.iter().rev().find(|(_, _, b)| b.contains(&position)).map(|&(slot, line, _)| (slot, line))
    }

    /// Line and display column under `position` for column selection; the column may go past
    /// the end of the line.
    fn column_point_at(&self, position: Point<Pixels>) -> Option<editor::ColumnPoint> {
        let layout = self.layout.as_ref()?;
        let (line, _, _) = self.line_at_y(position.y)?;
        let x = (position.x - layout.text_origin_x + self.scroll.x).max(px(0.));
        Some(editor::ColumnPoint { line: line.index, visible: (x / layout.char_width).round() as usize })
    }

    fn offset_for_position(&self, position: Point<Pixels>) -> Option<usize> {
        self.hit_for_position(position).map(|(offset, _)| offset)
    }

    /// Offset nearest to `position`, and whether it is the end of a word wrap row (a click right of the text
    /// of a wrapped row: the cursor is drawn there, not at the start of the next row).
    fn hit_for_position(&self, position: Point<Pixels>) -> Option<(usize, bool)> {
        let layout = self.layout.as_ref()?;
        let buffer = self.editor.buffer();
        let (line, k, beyond) = self.line_at_y(position.y)?;
        // Past the last line → end of line. `point_to_offset` clamps, so a stale
        // layout (document just edited by another view) doesn't cause a panic.
        if beyond {
            return Some((buffer.point_to_offset(line.index, usize::MAX), false));
        }
        let (byte, upstream) = line.closest(k, position.x - layout.text_origin_x + self.scroll.x)?;
        Some((buffer.point_to_offset(line.index, line.display.byte_to_col(byte)), upstream))
    }

    /// Scroll so the dragged scrollbar thumb / minimap slider sits under the mouse,
    /// keeping its grab point (distance from the top edge, or the left edge for the horizontal scrollbar).
    fn drag_scroll(&mut self, position: Point<Pixels>) {
        let Some((zone, grab)) = self.scroll_drag else { return };
        let Some(layout) = &self.layout else { return };
        let (bar, hbar, minimap) = (layout.scrollbar, layout.hscrollbar, layout.minimap);
        let y = position.y;
        match zone {
            ScrollZone::Scrollbar => {
                let Some(bar) = bar else { return };
                let room = bar.track.size.height - bar.thumb.size.height;
                if room <= px(0.) {
                    return;
                }
                self.scroll.y = bar.max_scroll * ((y - grab - bar.track.top()) / room).clamp(0., 1.);
            }
            ScrollZone::HScrollbar => {
                let Some(bar) = hbar else { return };
                let room = bar.track.size.width - bar.thumb.size.width;
                if room <= px(0.) {
                    return;
                }
                self.scroll.x = bar.max_scroll * ((position.x - grab - bar.track.left()) / room).clamp(0., 1.);
            }
            ScrollZone::Minimap => {
                let Some(m) = minimap.filter(|m| m.k > 0.) else { return };
                let row = ((y - grab - m.bounds.top()) / px(MINIMAP_ROW) / m.k).clamp(0., m.max_row);
                self.scroll.y = self.line_height() * row;
            }
        }
        self.autoscroll = false;
        self.scroll_anim.set(None);
    }

    fn scroll_zone_at(&self, position: Point<Pixels>) -> Option<ScrollZone> {
        let layout = self.layout.as_ref()?;
        if layout.minimap.is_some_and(|m| m.bounds.contains(&position)) {
            Some(ScrollZone::Minimap)
        } else if layout.scrollbar.is_some_and(|b| b.track.contains(&position)) {
            Some(ScrollZone::Scrollbar)
        } else if layout.hscrollbar.is_some_and(|b| b.track.contains(&position)) {
            Some(ScrollZone::HScrollbar)
        } else {
            None
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        let y = event.position.y;
        if let Some(range) = self.layout.as_ref().and_then(|l| diagnostic_marker_at(&l.diagnostic_markers, l.scrollbar, event.position)) {
            return self.select_with_highlight(range.start..range.start, range, cx);
        }
        // Click on the scrollbar/minimap: grab the thumb/slider, or jump to the click position.
        if let Some(zone) = self.scroll_zone_at(event.position)
            && let Some(layout) = &self.layout
        {
            let (x, hbar) = (event.position.x, layout.hscrollbar);
            let grab = match (zone, layout.scrollbar, layout.minimap) {
                (ScrollZone::Scrollbar, Some(bar), _) if bar.thumb.contains(&event.position) => y - bar.thumb.top(),
                (ScrollZone::Scrollbar, Some(bar), _) => bar.thumb.size.height / 2.,
                (ScrollZone::HScrollbar, ..) => match hbar {
                    Some(bar) if bar.thumb.contains(&event.position) => x - bar.thumb.left(),
                    Some(bar) => bar.thumb.size.width / 2.,
                    None => return,
                },
                (ScrollZone::Minimap, _, Some(m)) if m.slider.contains(&event.position) => y - m.slider.top(),
                (ScrollZone::Minimap, _, Some(m)) => {
                    // Center the viewport on the clicked minimap line.
                    let row = m.first + (y - m.bounds.top()) / px(MINIMAP_ROW);
                    let scroll = (row - m.viewport_rows / 2.).clamp(0., m.max_row);
                    y - (m.bounds.top() + px(MINIMAP_ROW * scroll * m.k))
                }
                _ => return,
            };
            self.scroll_drag = Some((zone, grab));
            self.drag_scroll(event.position);
            return cx.notify();
        }
        // Click on a sticky scroll line: jump to its header, right below its outer header.
        if let Some((slot, line)) = self.sticky_at(event.position) {
            self.sticky_hover = None;
            self.pending_top.set(Some(line.saturating_sub(slot) as f32));
            self.scroll_anim.set(None);
            let start = self.editor.buffer().line_start(line);
            self.editor.set_cursor(start);
            return cx.notify();
        }
        // Click on a code lens command: the workspace runs it.
        if let Some(command) = self.layout.as_ref().and_then(|l| l.lens_hits.iter().find(|(b, _)| b.contains(&event.position))).map(|(_, c)| c.clone()) {
            // Merge conflict lenses are resolved here; the rest are language server commands.
            use editor::conflict::Resolution;
            let resolution = match command["command"].as_str() {
                Some("merge-conflict.accept.current") => Some(Resolution::Current),
                Some("merge-conflict.accept.incoming") => Some(Resolution::Incoming),
                Some("merge-conflict.accept.both") => Some(Resolution::Both),
                _ => None,
            };
            if let (Some(resolution), Some(start)) = (resolution, command["arguments"][0].as_u64()) {
                return self.resolve_conflict(start as usize, resolution, cx);
            }
            self.clicked_lens = Some(command);
            return window.dispatch_action(Box::new(RunCodeLens), cx);
        }
        // Click in the breakpoint column: the workspace stores it and sends it to the debugger.
        // Click on a git change bar: Stage/Revert menu for that hunk.
        if let Some(line) = self.diff_mark_at(event.position) {
            return cx.emit(EditorEvent::DiffMarkClicked(event.position, line));
        }
        if let Some(line) = self.breakpoint_line_at(event.position) {
            // The lightbulb occupies the same column: clicking it opens the code action list.
            if self.lightbulb_line() == Some(line) {
                return window.dispatch_action(Box::new(QuickFix), cx);
            }
            return cx.emit(EditorEvent::ToggleBreakpoint(line));
        }
        // Click in the chevron column: fold/unfold that line.
        if let Some(layout) = &self.layout
            && !self.single_line
            && self.opts.folding
            && (layout.text_origin_x - px(FOLD_COLUMN + 4.)..layout.text_origin_x).contains(&event.position.x)
            && let Some((line, 0, false)) = self.line_at_y(event.position.y)
        {
            // Not via `run`: that scrolls to the cursor (which may be far off screen) and
            // cancels the scroll animation. The clicked line is already visible, so the scroll stays.
            let index = line.index;
            self.run_fold(cx, |this, _| this.editor.toggle_fold(index));
            self.hover = None;
            return cx.notify();
        }
        self.completion = None;
        // Click on a color swatch: open the color picker (the workspace finds its color range).
        if let Some((hint, _)) = self.inlay_at(event.position).filter(|(h, _)| h.color.is_some()) {
            let offset = hint.offset;
            cx.emit(EditorEvent::ColorBoxClicked(offset));
            return;
        }
        // Ctrl+click on an inlay hint part pointing at a location (e.g. a type): open its location.
        if event.modifiers.secondary(cx)
            && let Some((_, path, range)) =
                self.inlay_at(event.position).and_then(|(h, byte)| h.links.iter().find(|(r, _, _)| r.contains(&byte)).cloned())
        {
            self.clicked_lens = Some(serde_json::json!({"command": "editor.action.goToLocation", "arguments": [lsp::path_to_uri(&path), range]}));
            return window.dispatch_action(Box::new(RunCodeLens), cx);
        }
        let Some((offset, upstream)) = self.hit_for_position(event.position) else { return };
        // Ctrl+click (Cmd+click on macOS): go to the definition of the symbol under the mouse.
        if event.modifiers.secondary(cx) && !self.single_line {
            self.link = None;
            self.run(cx, |e| e.set_cursor(offset));
            return window.dispatch_action(Box::new(GoToDefinition), cx);
        }
        // ponytail: dragging after a double/triple click doesn't extend by word/line; add a selection
        // mode (word/line) to `selecting` if needed.
        self.selecting = event.click_count < 2;
        self.column_drag = None;
        if event.click_count < 2 && event.modifiers.shift && event.modifiers.alt && !self.single_line
            && let Some(point) = self.column_point_at(event.position)
        {
            self.column_drag = Some(point);
            let tab = self.tab_size;
            return self.run(cx, |e| e.column_select(point, point, tab));
        }
        self.run(cx, |e| {
            if event.click_count == 2 {
                e.select_word_at(offset);
            } else if event.click_count >= 3 {
                e.select_line_at(offset);
            } else if event.modifiers.alt {
                e.add_cursor(offset);
            } else if event.modifiers.shift {
                e.extend_to(offset);
                e.set_upstream(upstream);
            } else {
                e.set_cursor(offset);
                e.set_upstream(upstream);
            }
        });
    }

    /// Right-click: in text, the cursor moves to the click point unless that point is inside the selection
    /// (the selection is used by Cut/Copy/Format Selection); in the gutter, the breakpoint menu for that line.
    fn right_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.completion = None;
        self.hover = None;
        if self.scroll_zone_at(event.position).is_some() {
            return;
        }
        let gutter = self
            .layout
            .as_ref()
            .filter(|l| !self.single_line && event.position.x < l.text_origin_x)
            .and_then(|_| match self.line_at_y(event.position.y)? {
                (line, _, false) => Some(line.index),
                _ => None,
            });
        if gutter.is_none()
            && let Some(offset) = self.offset_for_position(event.position)
            && !self.editor.selections().iter().any(|s| !s.is_empty() && (s.range().start..=s.range().end).contains(&offset))
        {
            self.run(cx, |e| e.set_cursor(offset));
        }
        match self.single_line {
            true => window.dispatch_action(Box::new(InputContextMenu), cx),
            false => cx.emit(EditorEvent::ContextMenu(event.position, gutter)),
        }
        cx.notify();
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.scroll_drag.is_some() {
            if event.pressed_button == Some(MouseButton::Left) {
                self.drag_scroll(event.position);
                return cx.notify();
            }
            self.scroll_drag = None;
            cx.notify();
        }
        let zone = self.scroll_zone_at(event.position);
        let diagnostic = zone == Some(ScrollZone::Scrollbar) && self.layout.as_ref().is_some_and(|l| {
            diagnostic_marker_at(&l.diagnostic_markers, l.scrollbar, event.position).is_some()
        });
        if zone != self.scroll_hover || diagnostic != self.diagnostic_hover {
            self.scroll_hover = zone;
            self.diagnostic_hover = diagnostic;
            cx.notify();
        }
        let hover = self.layout.as_ref().is_some_and(|l| event.position.x < l.text_origin_x);
        if hover != self.gutter_hover {
            self.gutter_hover = hover;
            cx.notify();
        }
        let sticky = self.sticky_at(event.position).filter(|_| event.pressed_button.is_none()).map(|(slot, _)| slot);
        if sticky != self.sticky_hover {
            self.sticky_hover = sticky;
            cx.notify();
        }
        let breakpoint = self.breakpoint_line_at(event.position).filter(|_| event.pressed_button.is_none());
        if breakpoint != self.breakpoint_hover {
            self.breakpoint_hover = breakpoint;
            cx.notify();
        }
        if let Some(from) = self.column_drag.filter(|_| event.pressed_button == Some(MouseButton::Left))
            && let Some(to) = self.column_point_at(event.position)
        {
            let tab = self.tab_size;
            self.run(cx, |e| e.column_select(from, to, tab));
        } else if self.selecting && event.pressed_button == Some(MouseButton::Left)
            && let Some((offset, upstream)) = self.hit_for_position(event.position)
        {
            self.run(cx, |e| {
                e.extend_to(offset);
                e.set_upstream(upstream);
            });
        } else if event.pressed_button.is_none() {
            self.track_hover(event.position, cx);
        }
        let ctrl = event.modifiers.secondary(cx) && event.pressed_button.is_none();
        self.update_link(event.position, ctrl, cx);
    }

    fn mouse_up(&mut self, cx: &mut Context<Self>) {
        self.selecting = false;
        self.column_drag = None;
        if self.scroll_drag.take().is_some() {
            cx.notify();
        }
    }

    fn scroll_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mut delta = event.delta.pixel_delta(self.line_height());
        if event.modifiers.shift && delta.x == px(0.) {
            delta = point(delta.y, px(0.));
        }
        let mut speed = self.opts.mouse_wheel_scroll_sensitivity;
        if event.modifiers.alt {
            speed *= self.opts.fast_scroll_sensitivity;
        }
        delta = point(delta.x * speed, delta.y * speed);
        self.scroll.x = (self.scroll.x - delta.x).max(px(0.));
        // The mouse wheel (per line) is smoothed; a touchpad (per pixel) is already smooth at the source.
        let smooth = self.opts.smooth_scrolling
            && matches!(event.delta, ScrollDelta::Lines(_))
            && !cx.reduce_motion()
            && delta.y != px(0.);
        if smooth {
            let now = Instant::now();
            let mut tween = self.scroll_anim.get().unwrap_or_else(|| Tween::new(f32::from(self.scroll.y), SMOOTH_SCROLL));
            let target = (tween.target() - f32::from(delta.y)).clamp(0., f32::from(self.max_scroll_y()));
            tween.set(target, now);
            self.scroll_anim.set(Some(tween));
        } else {
            self.scroll.y -= delta.y;
            self.scroll_anim.set(None);
        }
        self.autoscroll = false;
        cx.notify();
    }

    /// Maximum vertical scroll: the last line at the very top, or at the bottom of the viewport if
    /// `editor.scrollBeyondLastLine` is off.
    fn max_scroll_y(&self) -> Pixels {
        let rows = self.rows().row_count();
        let viewport = self.layout.as_ref().map_or(px(0.), |l| l.bounds.size.height);
        max_scroll(self.line_height(), rows, viewport, self.opts.scroll_beyond_last_line)
    }

    /// Replacement for `window.request_animation_frame()` for cosmetic animations: the next frame
    /// redraws this editor via `pulse`, without notifying its entity (see `pulse`).
    /// Scroll tweens still use `request_animation_frame`: `DiffView` syncs the other side's scroll
    /// via the editor's observer.
    fn animate(&self, window: &Window) {
        let pulse = self.pulse.entity_id();
        window.on_next_frame(move |_, cx| cx.notify(pulse));
    }

    /// Schedule a re-render for the next blink phase (`None` = stop blinking).
    fn schedule_blink(&mut self, at: Option<Instant>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = at else {
            self.blink_wake = None;
            return;
        };
        if self.blink_wake.as_ref().is_some_and(|(due, _)| *due == at) {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            // A timer may fire slightly early; a render before its time changes nothing.
            loop {
                let wait = at.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    break;
                }
                cx.background_executor().timer(wait).await;
            }
            this.update(cx, |this, cx| this.pulse.update(cx, |_, cx| cx.notify())).ok();
        });
        self.blink_wake = Some((at, task));
    }

    fn utf16_to_char(&self, offset: usize) -> usize {
        let buffer = self.editor.buffer();
        let rope = buffer.rope();
        rope.utf16_cu_to_char(offset.min(rope.len_utf16_cu()))
    }

    fn char_to_utf16(&self, offset: usize) -> usize {
        self.editor.buffer().rope().char_to_utf16_cu(offset)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.utf16_to_char(range.start)..self.utf16_to_char(range.end)
    }
}

impl Focusable for EditorView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for EditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.completion.is_some() && !cx.reduce_motion() {
            true => self.ember_tick.schedule_to(anim::AMBIENT_FRAME, self.pulse.downgrade(), window, cx),
            false => self.ember_tick.stop(),
        }
        // The document was edited some other way (not via the picker): its color range is stale.
        if self.color_picker.as_ref().is_some_and(|p| p.version != self.editor.version()) {
            self.color_picker = None;
        }
        self.refresh_language();
        self.refresh_matches();
        self.refresh_decorations();
        self.refresh_diff();
        macro_rules! bind {
            ($div:expr, $($action:ident => |$e:ident| $body:expr),* $(,)?) => {
                $div$(.on_action(cx.listener(|this, _: &$action, _, cx| this.run(cx, |$e| $body))))*
            };
        }
        macro_rules! bind_fold {
            ($div:expr, $($action:ident => |$e:ident| $body:expr),* $(,)?) => {
                $div$(.on_action(cx.listener(|this, _: &$action, _, cx| this.run_fold(cx, |this, cx| this.run(cx, |$e| $body)))))*
            };
        }
        let root = div()
            .id("editor")
            .key_context(self.key_context())
            .track_focus(&self.focus_handle)
            .size_full()
            // A single-line input in a container without a height (rename in the explorer) stays one line tall.
            .when(self.single_line, |d| d.min_h(self.line_height()))
            .cursor(if self.link.is_some() { CursorStyle::PointingHand } else { CursorStyle::IBeam })
            .on_modifiers_changed(cx.listener(|this, e: &gpui::ModifiersChangedEvent, window, cx| {
                this.update_link(window.mouse_position(), e.modifiers.secondary(cx), cx)
            }))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::right_mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.mouse_up(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| this.mouse_up(cx)))
            .on_scroll(cx.listener(Self::scroll_wheel))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                // The hover popup stays open when the mouse moves onto it (the popup covers the editor).
                if !hovered && this.hover.is_none() {
                    this.hover_wait = None;
                }
                if !hovered && this.link.take().is_some() {
                    cx.notify();
                }
                if !hovered && (this.gutter_hover || this.scroll_hover.is_some() || this.breakpoint_hover.is_some()) {
                    this.gutter_hover = false;
                    this.scroll_hover = None;
                    this.diagnostic_hover = false;
                    this.breakpoint_hover = None;
                    cx.notify();
                }
            }));
        // Language server features are only for code editors. In inputs (Settings search, picker, find bar,
        // Claude composer) the action is swallowed here; if it bubbled up, `Workspace` would run it in the
        // active editor behind the input (e.g. the suggestion list appearing over the Settings dialog).
        let root = match self.single_line {
            true => root
                .on_action(|_: &GoToDefinition, _, _| {})
                .on_action(|_: &GoToDeclaration, _, _| {})
                .on_action(|_: &GoToTypeDefinition, _, _| {})
                .on_action(|_: &GoToImplementation, _, _| {})
                .on_action(|_: &ShowHover, _, _| {})
                .on_action(|_: &TriggerSuggest, _, _| {})
                .on_action(|_: &RenameSymbol, _, _| {})
                .on_action(|_: &FormatDocument, _, _| {})
                .on_action(|_: &FormatSelection, _, _| {})
                .on_action(|_: &FindReferences, _, _| {})
                .on_action(|_: &TriggerParameterHints, _, _| {})
                .on_action(|_: &QuickFix, _, _| {}),
            false => root,
        };
        // Single-line inputs let this action bubble up to their parent (find bar, picker).
        let root = if self.multiline {
            root.on_action(cx.listener(|this, _: &LineBreak, _, cx| this.run(cx, |e| e.insert("\n"))))
                .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.run(cx, |e| e.move_up(false))))
                .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.run(cx, |e| e.move_down(false))))
        } else if self.single_line {
            root
        } else {
            let root = root
            .on_action(cx.listener(|this, _: &Tab, _, cx| {
                if this.completion.is_some() {
                    return this.accept_completion(false, cx);
                }
                // Filling in a snippet: go to the next tabstop.
                if this.move_tabstop(true, cx) {
                    return;
                }
                // `emmet.triggerExpansionOnTab`: expand the abbreviation at the cursor (one cursor without a selection).
                let primary = this.editor.primary();
                if this.editor.selections().len() == 1 && primary.is_empty()
                    && let Some(crate::emmet::Snippet { start, text, tabstops: stops, .. }) = crate::emmet::snippet_at(this, primary.head, true)
                {
                    let head = primary.head;
                    let mut inserted = Vec::new();
                    this.run(cx, |e| {
                        inserted = e.apply_edits(vec![(start..head, text)]);
                        e.start_snippet(stops.into_iter().map(|s| s.into_iter().map(|r| start + r.start..start + r.end).collect()).collect());
                    });
                    if !this.read_only {
                        this.flash(inserted);
                    }
                    return;
                }
                let unit = this.indent_unit();
                // Multi-line selection: indent its lines, don't replace the selected text with a tab.
                let buffer = this.editor.buffer().clone();
                let multiline = this.editor.selections().iter().any(|s| buffer.char_to_line(s.range().start) != buffer.char_to_line(s.range().end));
                match multiline {
                    true => this.run(cx, |e| e.indent_lines(&unit)),
                    false => this.run(cx, |e| e.insert(&unit)),
                }
            }))
            .on_action(cx.listener(|this, _: &IndentLines, _, cx| {
                let unit = this.indent_unit();
                this.run(cx, |e| e.indent_lines(&unit));
            }))
            .on_action(cx.listener(|this, _: &OutdentLines, _, cx| {
                let tab = this.tab_size;
                this.run(cx, |e| e.outdent(tab));
            }))
            .on_action(cx.listener(|this, _: &InsertLineAfter, _, cx| {
                let unit = this.indent_unit();
                this.run(cx, |e| e.insert_line_after(&unit));
            }))
            .on_action(cx.listener(|this, _: &ScrollLineUp, _, cx| this.scroll_rows(-1., cx)))
            .on_action(cx.listener(|this, _: &ScrollLineDown, _, cx| this.scroll_rows(1., cx)))
            .on_action(cx.listener(|this, _: &Outdent, _, cx| {
                if this.completion.is_some() {
                    return this.accept_completion(true, cx);
                }
                if this.move_tabstop(false, cx) {
                    return;
                }
                let tab = this.tab_size;
                this.run(cx, |e| e.outdent(tab));
            }))
            .on_action(cx.listener(|this, _: &Newline, _, cx| {
                if let Some(c) = &this.completion {
                    // `smart`: Enter only accepts suggestions that change the text; a word already
                    // typed in full (`foo` with suggestion `foo`) gets a new line.
                    let accept = match this.opts.accept_suggestion_on_enter.as_str() {
                        "off" => false,
                        "smart" => c.matches.get(c.selected).is_some_and(|&i| {
                            let item = &c.items[i];
                            let head = this.editor.primary().head;
                            completion_changes_text(&this.editor.buffer(), item.start.min(head)..head, &item.text)
                        }),
                        _ => true,
                    };
                    if accept {
                        return this.accept_completion(false, cx);
                    }
                    this.completion = None;
                }
                let unit = this.indent_unit();
                this.run(cx, |e| e.newline(&unit));
            }))
            .on_action(cx.listener(|this, _: &LineBreak, _, cx| {
                if this.completion.is_some() {
                    return this.accept_completion(true, cx);
                }
                let unit = this.indent_unit();
                this.run(cx, |e| e.newline(&unit));
            }))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| {
                let n = this.page_lines();
                this.run(cx, |e| (0..n).for_each(|_| e.move_up(false)));
            }))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                let n = this.page_lines();
                this.run(cx, |e| (0..n).for_each(|_| e.move_down(false)));
            }))
            .on_action(cx.listener(|this, _: &ColumnSelectUp, _, cx| this.column_select_by(-1, 0, cx)))
            .on_action(cx.listener(|this, _: &ColumnSelectDown, _, cx| this.column_select_by(1, 0, cx)))
            .on_action(cx.listener(|this, _: &ColumnSelectLeft, _, cx| this.column_select_by(0, -1, cx)))
            .on_action(cx.listener(|this, _: &ColumnSelectRight, _, cx| this.column_select_by(0, 1, cx)))
            .on_action(cx.listener(|this, _: &ColumnSelectPageUp, _, cx| this.column_select_by(-(this.page_lines() as isize), 0, cx)))
            .on_action(cx.listener(|this, _: &ColumnSelectPageDown, _, cx| this.column_select_by(this.page_lines() as isize, 0, cx)))
            .on_action(cx.listener(|this, _: &ToggleBold, _, cx| this.run(cx, |e| e.toggle_markdown("**"))))
            .on_action(cx.listener(|this, _: &ToggleItalic, _, cx| this.run(cx, |e| e.toggle_markdown("*"))))
            .on_action(cx.listener(|this, _: &ToggleStrikethrough, _, cx| this.run(cx, |e| e.toggle_markdown("~~"))))
            .on_action(cx.listener(|this, _: &ToggleLineComment, _, cx| this.run(cx, |e| e.toggle_line_comment())))
            .on_action(cx.listener(|this, _: &ToggleWordWrap, _, cx| this.toggle_word_wrap(cx)))
            .on_action(cx.listener(|this, _: &InspectTokens, _, cx| {
                this.inspect = !this.inspect;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CollapseCursors, _, cx| {
                this.editor.end_snippet();
                if this.completion.take().is_some()
                    || this.hover.take().is_some()
                    || this.signature.take().is_some()
                    || this.close_color_picker(cx)
                    || std::mem::take(&mut this.inspect)
                {
                    return cx.notify();
                }
                let head = this.editor.primary().head;
                this.run(cx, |e| e.set_cursor(head));
            }));
            let root = root
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| match this.completion.is_some() {
                true => this.move_completion(-1, cx),
                false => this.run(cx, |e| e.move_up(false)),
            }))
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| match this.completion.is_some() {
                true => this.move_completion(1, cx),
                false => this.run(cx, |e| e.move_down(false)),
            }));
            let root = bind!(root,
                AddCursorAbove => |e| e.add_cursor_above(),
                AddCursorBelow => |e| e.add_cursor_below(),
                AddSelectionToNextMatch => |e| e.add_selection_to_next_match(),
                SelectAllMatches => |e| e.select_all_matches(),
                MoveLinesUp => |e| e.move_lines(true),
                MoveLinesDown => |e| e.move_lines(false),
                CopyLinesUp => |e| e.copy_lines(true),
                CopyLinesDown => |e| e.copy_lines(false),
                DeleteLines => |e| e.delete_lines(),
                ExpandLineSelection => |e| e.expand_line_selection(),
                InsertLineBefore => |e| e.insert_line_before(),
                ToggleBlockComment => |e| e.toggle_block_comment(),
                TransformToUppercase => |e| e.transform(str::to_uppercase),
                TransformToLowercase => |e| e.transform(str::to_lowercase),
                TransformToTitlecase => |e| e.transform(editor::title_case),
                TransformToSnakecase => |e| e.transform(editor::snake_case),
                TransformToCamelcase => |e| e.transform(editor::camel_case),
                TransformToPascalcase => |e| e.transform(editor::pascal_case),
                TransformToKebabcase => |e| e.transform(editor::kebab_case),
                ReverseLines => |e| e.reverse_lines(),
                DeleteDuplicateLines => |e| e.delete_duplicate_lines(),
                DuplicateSelection => |e| e.duplicate_selection(),
                SortLinesAscending => |e| e.sort_lines(false),
                SortLinesDescending => |e| e.sort_lines(true),
                JoinLines => |e| e.join_lines(),
                TrimTrailingWhitespace => |e| {
                    e.apply_save_edits(&editor::SaveOptions { trim_trailing_whitespace: true, ..Default::default() });
                },
                CursorUndo => |e| e.cursor_undo(),
                JumpToBracket => |e| e.jump_to_bracket(),
                ExpandSelection => |e| e.expand_selection(),
                ShrinkSelection => |e| e.shrink_selection(),
            );
            bind_fold!(root,
                Fold => |e| e.fold(),
                Unfold => |e| e.unfold(),
                FoldAll => |e| e.fold_all(),
                UnfoldAll => |e| e.unfold_all(),
                ToggleFold => |e| e.toggle_fold_at_cursor(),
                FoldRecursively => |e| e.fold(),
                UnfoldRecursively => |e| e.unfold_recursively(),
                FoldLevel1 => |e| e.fold_level(1),
                FoldLevel2 => |e| e.fold_level(2),
                FoldLevel3 => |e| e.fold_level(3),
                FoldLevel4 => |e| e.fold_level(4),
                FoldLevel5 => |e| e.fold_level(5),
                FoldLevel6 => |e| e.fold_level(6),
                FoldLevel7 => |e| e.fold_level(7),
                FoldAllBlockComments => |e| e.fold_kind(editor::FoldKind::Comment),
                FoldAllMarkerRegions => |e| e.fold_kind(editor::FoldKind::Region),
                UnfoldAllMarkerRegions => |e| e.unfold_kind(editor::FoldKind::Region),
                FoldAllExcept => |e| e.fold_all_except_selected(),
                UnfoldAllExcept => |e| e.unfold_all_except_selected(),
            )
        };
        let editor = bind!(root,
            MoveLeft => |e| e.move_left(false),
            MoveRight => |e| e.move_right(false),
            MoveWordLeft => |e| e.move_word_left(false),
            MoveWordRight => |e| e.move_word_right(false),
            MoveLineStart => |e| e.move_line_start(false),
            MoveLineEnd => |e| e.move_line_end(false),
            MoveDocStart => |e| e.move_doc_start(false),
            MoveDocEnd => |e| e.move_doc_end(false),
            SelectLeft => |e| e.move_left(true),
            SelectRight => |e| e.move_right(true),
            SelectUp => |e| e.move_up(true),
            SelectDown => |e| e.move_down(true),
            SelectWordLeft => |e| e.move_word_left(true),
            SelectWordRight => |e| e.move_word_right(true),
            SelectLineStart => |e| e.move_line_start(true),
            SelectLineEnd => |e| e.move_line_end(true),
            SelectDocStart => |e| e.move_doc_start(true),
            SelectDocEnd => |e| e.move_doc_end(true),
            SelectAll => |e| e.select_all(),
            Delete => |e| e.delete(),
            DeleteWordLeft => |e| e.delete_word_left(),
            DeleteWordRight => |e| e.delete_word_right(),
            DeleteAllLeft => |e| e.delete_all_left(),
            DeleteAllRight => |e| e.delete_all_right(),
        )
        .on_action(cx.listener(|this, _: &Undo, _, cx| this.run_flashing(cx, |e| e.undo())))
        .on_action(cx.listener(|this, _: &Redo, _, cx| this.run_flashing(cx, |e| e.redo())))
        .on_action(cx.listener(|this, _: &Backspace, _, cx| {
            // Single-line inputs have no pairing rules.
            let opts = match this.single_line {
                true => TypingOptions { delete_pair: false, ..TypingOptions::default() },
                false => this.typing_options(),
            };
            this.run(cx, |e| e.backspace_with(&opts));
        }))
        .child(EditorElement { view: cx.entity() })
        .child(div().absolute().child(self.pulse.clone()))
        .children(self.render_completion(window, cx))
        .children(self.render_signature())
        .children(self.render_hover())
        .children(self.render_inspect());
        // The color picker is outside the editor element (a sibling, not a child): actions from its hex box (Tab,
        // Ctrl+/, Alt+↑, ...) that the single-line input lets bubble up don't reach the editor's
        // handlers, so they don't change the document behind it.
        div()
            .size_full()
            .when(self.single_line, |d| d.min_h(self.line_height()))
            .child(editor)
            .children(self.render_color_picker(window, cx))
    }
}

impl EntityInputHandler for EditorView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.char_to_utf16(range.start)..self.char_to_utf16(range.end));
        Some(self.editor.buffer().slice(range.start, range.end))
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let s = self.editor.primary();
        let r = s.range();
        Some(UTF16Selection {
            range: self.char_to_utf16(r.start)..self.char_to_utf16(r.end),
            reversed: s.head < s.anchor,
        })
    }

    fn set_selected_text_range(&mut self, range_utf16: Range<usize>, _: &mut Window, cx: &mut Context<Self>) {
        let r = self.range_from_utf16(&range_utf16);
        self.run(cx, |e| e.select(r.start, r.end));
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.editor.buffer().rope().len_utf16_cu())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|r| self.char_to_utf16(r.start)..self.char_to_utf16(r.end))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // No explicit range/composition: type at all cursors (multi-cursor).
        let target = range_utf16.map(|r| self.range_from_utf16(&r)).or(self.marked.clone());
        let mut text = text.replace("\r\n", "\n").replace('\r', "\n");
        if self.single_line && !self.multiline {
            if text.chars().all(|c| c == '\n') {
                return;
            }
            text = text.replace('\n', " ");
        }
        let unit = self.indent_unit();
        let typed = (target.is_none() && !self.single_line).then(|| text.chars().collect::<Vec<_>>());
        // Commit character of the highlighted suggestion (`.`, `(`, `;`, ...): accept that suggestion, then type.
        if let Some(&[c]) = typed.as_deref()
            && self.opts.accept_suggestion_on_commit_character
            && self.completion.as_ref().is_some_and(|m| m.matches.get(m.selected).is_some_and(|&i| m.items[i].commit.contains(&c)))
        {
            self.accept_completion(false, cx);
        }
        let opts = self.typing_options();
        self.run(cx, |e| {
            if let Some(r) = target {
                e.select(r.start, r.end);
            }
            match typed.as_deref() {
                _ if text == "\n" => e.newline(&unit),
                Some(&[c]) => e.type_char(c, &opts),
                _ => e.insert(&text),
            }
        });
        if let Some(&[c]) = typed.as_deref()
            && c != '\n'
        {
            cx.emit(EditorEvent::Typed(c));
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = range_utf16
            .map(|r| self.range_from_utf16(&r))
            .or(self.marked.clone())
            .unwrap_or_else(|| self.editor.primary().range());
        let len = text.chars().count();
        self.run(cx, |e| {
            e.select(target.start, target.end);
            e.insert(text);
        });
        self.marked = (len > 0).then(|| target.start..target.start + len);
        if let Some(sel) = new_selected_range_utf16 {
            let base = self.char_to_utf16(target.start);
            let r = self.range_from_utf16(&(base + sel.start..base + sel.end));
            self.editor.select(r.start, r.end);
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let origin = self.point_for_offset(self.utf16_to_char(range_utf16.start))?;
        Some(Bounds::new(origin, size(px(2.), self.line_height())))
    }

    fn character_index_for_point(&mut self, point: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        self.offset_for_position(point).map(|o| self.char_to_utf16(o))
    }
}

struct EditorElement {
    view: Entity<EditorView>,
}

struct Prepaint {
    /// Fold/unfold in progress, and the rows from before it still drawn: (y, index into `ghost_rows`).
    slide: Option<FoldSlide>,
    ghosts: Vec<(Pixels, usize)>,
    ghost_rows: Rc<Vec<GhostRow>>,
    /// 1 → 0 while the bracket pair lights up.
    bracket_flash: f32,
    gutter_width: Pixels,
    text_origin_x: Pixels,
    scroll: Point<Pixels>,
    lines: Vec<VisibleLine>,
    /// Line numbers: (y, text); their right edge at `numbers_right`.
    line_numbers: Vec<(Pixels, ShapedLine)>,
    numbers_right: Pixels,
    /// Fold chevrons: (y, already folded, accent opacity).
    fold_controls: Vec<(Pixels, bool, f32)>,
    /// Folded header lines: background of each of their rows and the position of the `⋯` marker.
    folded: Vec<Bounds<Pixels>>,
    ellipses: Vec<Point<Pixels>>,
    glyphs: Option<FoldGlyphs>,
    selections: Vec<Bounds<Pixels>>,
    matches: Vec<Bounds<Pixels>>,
    active_match: Vec<Bounds<Pixels>>,
    /// Symbol usage highlights (`documentHighlight`) and their colors (read/write).
    word_highlights: Vec<(Bounds<Pixels>, Hsla)>,
    /// Inlay hint backgrounds.
    inlay_boxes: Vec<(Bounds<Pixels>, Option<Hsla>)>,
    brackets: Vec<Bounds<Pixels>>,
    cursors: Vec<Caret>,
    /// Cursor line highlight (`editor.renderLineHighlight`): gutter and/or text area.
    line_highlight: Vec<Bounds<Pixels>>,
    /// Merge conflict block line backgrounds.
    conflict_bands: Vec<(Bounds<Pixels>, Hsla)>,
    indent_guides: Vec<Bounds<Pixels>>,
    rulers: Vec<Bounds<Pixels>>,
    /// Whitespace markers (`editor.renderWhitespace`): space dots and tab lines.
    whitespace: Vec<Bounds<Pixels>>,
    scrollbar: Option<Scrollbar>,
    scrollbar_hitbox: Option<Hitbox>,
    hscrollbar: Option<Scrollbar>,
    hscrollbar_hitbox: Option<Hitbox>,
    /// Line number area (arrow cursor) and each fold chevron (hand cursor).
    gutter_hitbox: Option<Hitbox>,
    fold_hitboxes: Vec<Hitbox>,
    /// Breakpoint column (hand cursor).
    breakpoint_hitbox: Option<Hitbox>,
    minimap: Option<Minimap>,
    /// Colored blocks in the minimap, one per piece of text.
    minimap_blocks: Vec<(Bounds<Pixels>, Hsla)>,
    text_area: Bounds<Pixels>,
    /// Markers on the scrollbar track (search results, diagnostics, cursors).
    markers: Vec<(Bounds<Pixels>, Hsla)>,
    diagnostic_markers: Vec<(Bounds<Pixels>, Range<usize>)>,
    /// Diagnostic squiggles: (start point, width, color).
    squiggles: Vec<(Point<Pixels>, Pixels, Hsla)>,
    /// Git change markers in the gutter.
    diff_marks: Vec<(Bounds<Pixels>, Hsla)>,
    /// Breakpoint dots in the gutter.
    breakpoint_dots: Vec<(Bounds<Pixels>, Hsla, BreakpointKind)>,
    /// Lightbulb icon in the breakpoint column.
    lightbulb: Option<Bounds<Pixels>>,
    /// Debug frame line: line background and the top-left point of the arrow in the gutter (if its
    /// first row is visible).
    debug_line: Option<(Bounds<Pixels>, Option<Point<Pixels>>)>,
    /// Temporary highlights currently fading: boxes of just-changed parts, backgrounds of jump
    /// target lines; each with its opacity.
    flashes: (Vec<Bounds<Pixels>>, f32),
    landing: Option<(Bounds<Pixels>, f32)>,
    navigation_highlight: Option<(Vec<Bounds<Pixels>>, f32)>,
    /// Blame text at the end of the cursor line.
    blame: Option<(Point<Pixels>, ShapedLine)>,
    /// Code lens text pieces and their command areas (hand cursor, click).
    code_lenses: Vec<(Point<Pixels>, ShapedLine)>,
    lens_hits: Vec<(Bounds<Pixels>, serde_json::Value)>,
    lens_hitboxes: Vec<Hitbox>,
    /// Empty input placeholder.
    placeholder: Option<ShapedLine>,
    /// The word wrap used by this layout, for `Editor` (cursor movement per row).
    wraps: Rc<WrapMap>,
    text_width: Pixels,
    char_width: Pixels,
    /// Sticky scroll, from outer to inner.
    sticky: Vec<StickyLine>,
}

/// Breakpoint shape in the gutter, like VS Code: a plain dot, a dot marked `=` (has a condition
/// or hit count), or a diamond (logpoint).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BreakpointKind {
    Plain,
    Conditional,
    Log,
}

/// Breakpoint `kind` in box `b`; `background` is the gutter color for the `=` mark.
fn paint_breakpoint(b: Bounds<Pixels>, color: Hsla, kind: BreakpointKind, background: Hsla, window: &mut Window) {
    if kind == BreakpointKind::Log {
        let (c, r) = (b.center(), b.size.width / 2. + px(1.));
        let mut path = gpui::PathBuilder::fill();
        path.add_polygon(&[point(c.x, c.y - r), point(c.x + r, c.y), point(c.x, c.y + r), point(c.x - r, c.y)], true);
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
        return;
    }
    window.paint_quad(quad(b, b.size.width / 2., color, px(0.), color, BorderStyle::Solid));
    if kind == BreakpointKind::Conditional {
        let (w, h) = (b.size.width * 0.6, px(1.));
        let x = b.center().x - w / 2.;
        for dy in [px(-1.5), px(1.5)] {
            window.paint_quad(fill(Bounds::new(point(x, b.center().y + dy - h / 2.), size(w, h)), background));
        }
    }
}

/// Debug frame arrow (tag shape pointing right) as wide as the breakpoint column, its height
/// following the line starting at `origin`.
fn paint_frame_arrow(origin: Point<Pixels>, lh: Pixels, color: Hsla, window: &mut Window) {
    let (w, h) = (px(BREAKPOINT_COLUMN), (lh * 0.6).min(px(12.)));
    let top = origin.y + (lh - h) / 2.;
    let mut path = gpui::PathBuilder::fill();
    path.add_polygon(
        &[
            point(origin.x, top),
            point(origin.x + w * 0.6, top),
            point(origin.x + w, top + h / 2.),
            point(origin.x + w * 0.6, top + h),
            point(origin.x, top + h),
        ],
        true,
    );
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

struct FoldGlyphs {
    open: ShapedLine,
    closed: ShapedLine,
    ellipsis: ShapedLine,
}

impl Element for EditorElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        let view = self.view.read(cx);
        if view.single_line {
            style.min_size.height = view.line_height().into();
        }
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let view = self.view.read(cx);
        let buffer = view.editor.buffer();
        let lh = view.line_height();
        let foreground = view.colors.foreground;
        let run = |len: usize, color: Hsla, font: &Font| TextRun {
            len,
            font: font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shape = |text: String, color: Hsla, window: &mut Window| {
            let len = text.len();
            window.text_system().shape_line(text.into(), view.font_size, &[run(len, color, &view.font)], None)
        };

        let total_lines = buffer.len_lines();
        let digits = total_lines.to_string().len().max(3);
        let digit_width = shape("0".into(), view.colors.gutter, window).width();
        let o = &view.opts;
        let numbers = !view.single_line && o.line_numbers != "off";
        let folding = !view.single_line && o.folding;
        let glyph_margin = !view.single_line && o.glyph_margin;
        let fold_w = if folding { FOLD_COLUMN } else { 0. };
        let numbers_w = if numbers { digit_width * digits as f32 + px(14.) } else { px(0.) };
        let gutter_width = match view.single_line {
            true => px(4.),
            false => numbers_w + px(14. + fold_w + if glyph_margin { BREAKPOINT_COLUMN } else { 0. }),
        };
        let numbers_right = bounds.left() + gutter_width - px(14. + fold_w);
        let text_origin_x = bounds.left() + gutter_width;
        let show_minimap = o.minimap && !view.single_line && bounds.size.width >= px(MINIMAP_MIN_EDITOR_WIDTH);
        // A small `editor.minimap.maxColumn` narrows the minimap.
        let mm_width = MINIMAP_WIDTH.min(o.minimap_max_column as f32 * MINIMAP_CHAR + 8.);
        let reserved = match (view.single_line, show_minimap) {
            (true, _) => px(0.),
            (false, false) => px(SCROLLBAR_WIDTH),
            (false, true) => px(SCROLLBAR_WIDTH + mm_width),
        };
        let text_width = (bounds.size.width - gutter_width - reserved).max(px(0.));

        // Word wrap: break points of each line for this text area width.
        let wrap_key = view.wrap_key(text_width, digit_width);
        let wrap_width = wrap_key.as_ref().map(|k| k.width);
        let wraps = view.wrap.borrow_mut().map(wrap_key.as_ref(), &buffer, view.editor.version(), &view.inlays, cx);
        let folds = view.rows_from(DisplayMap { folds: view.editor.fold_map(), wraps: wraps.clone() });
        let total_rows = folds.row_count();
        let space_width = shape(" ".into(), foreground, window).width();

        // Vertical scroll: may go past the end of the file until the last line is at the top.
        let primary = view.editor.primary();
        let head = primary.head;
        let (head_line, head_col) = buffer.offset_to_point(head);
        let head_row = folds.offset_row(&buffer, head, primary.upstream());
        let mut scroll = view.scroll;
        if let Some(top) = view.pending_top.take() {
            let whole = top.floor();
            let n = wraps.rows(whole as usize) as f32;
            scroll.y = lh * (folds.line_to_row(whole as usize) as f32 + (top - whole) * n);
        }
        let now = Instant::now();
        let reduce = cx.reduce_motion();
        if let Some(tween) = view.scroll_anim.get() {
            scroll.y = px(tween.value_at(now));
            if tween.is_running(now) {
                window.request_animation_frame();
            } else {
                view.scroll_anim.set(None);
            }
        }
        if view.autoscroll {
            // `editor.cursorSurroundingLines`: minimum distance of the cursor from the top/bottom edge.
            let viewport_rows = (bounds.size.height / lh).floor() as usize;
            let margin = lh * o.cursor_surrounding_lines.min(viewport_rows.saturating_sub(1) / 2) as f32;
            let top = lh * head_row as f32;
            if top - margin < scroll.y {
                scroll.y = top - margin;
            } else if top + lh + margin > scroll.y + bounds.size.height {
                scroll.y = top + lh + margin - bounds.size.height;
            }
        }
        let max_y = max_scroll(lh, total_rows, bounds.size.height, o.scroll_beyond_last_line);
        scroll.y = scroll.y.clamp(px(0.), max_y);

        let first_row = (scroll.y / lh).floor() as usize;
        let screen = (bounds.size.height / lh).ceil() as usize + 1;
        // Fold/unfold in progress: lines below the region glide to their new place.
        let fold_transition = view.fold_transition.take().filter(|t| !reduce && t.version == view.editor.version());
        let sliding = fold_transition.as_ref().and_then(|t| {
            let progress = now.saturating_duration_since(t.start).as_secs_f32() / FOLD_SLIDE.as_secs_f32();
            let (_, last, folding) = fold_change(&t.before, &folds.map.folds).filter(|_| progress < 1.)?;
            let old = view.rows_from(DisplayMap { folds: t.before.clone(), wraps: wraps.clone() }).line_top(last + 1);
            let slide = FoldSlide::new(folding, last, old, folds.line_top(last + 1), screen, anim::ease_out_cubic(progress))?;
            // Lines on their way down are drawn above their final row, so that many more fit on the screen. The
            // same number in every frame: the highlighting of the visible lines stays cached.
            Some((slide, if folding || slide.push.is_some() { 0 } else { slide.after - old }))
        });
        let (slide, coming) = sliding.map_or((None, 0), |(slide, coming)| (Some(slide), coming));
        let last_row = (first_row + screen + coming).min(total_rows);
        let row_shown = |row: usize| (first_row..last_row).contains(&row);
        // Code lens rows (row, line below it), and the visible text lines: (line, its first
        // row, visible segments).
        let mut lens_rows = Vec::new();
        let mut zone_rows = Vec::new();
        let mut text_rows: Vec<(usize, usize, Vec<usize>)> = Vec::new();
        for row in first_row..last_row {
            match folds.row_to_line(row) {
                (line, _, Some(Extra::Lens)) => lens_rows.push((row, line)),
                (_, _, Some(Extra::Zone(z, k))) => zone_rows.push((row, z, k)),
                (line, k, None) => match text_rows.last_mut() {
                    Some((l, _, ks)) if *l == line => ks.push(k),
                    _ => text_rows.push((line, row - k, vec![k])),
                },
            }
        }
        let indices: Vec<usize> = text_rows.iter().map(|(line, ..)| *line).collect();
        let line_end = |line: usize| buffer.line_start(line) + buffer.line_len(line);

        // Highlights of the blocks the lines are in, so the contents of a long fold aren't queried too.
        let spans_for = |indices: &[usize], user: usize| -> Spans { view.spans.borrow_mut().get(&view.editor, indices, user) };
        let spans = spans_for(&indices, TEXT_SPANS);
        let mut next_span = 0;
        let (inlay_font, inlay_size) = view.inlay_style();
        // Filtered once per frame, not per visible line (large files can have thousands of diagnostics).
        let tagged: Vec<&Diagnostic> = view.diagnostics.iter().filter(|d| d.unnecessary || d.deprecated).collect();
        let lines: Vec<VisibleLine> = text_rows
            .iter()
            .map(|(index, row, ks)| {
                let index = *index;
                let (start, end) = (buffer.line_start(index), line_end(index));
                let first = view.inlays.partition_point(|i| i.offset < start);
                let in_line = || view.inlays[first..].iter().take_while(|i| i.offset <= end);
                let inlays: Vec<(usize, &str, bool)> = in_line().map(|i| (i.offset - start, i.text.as_str(), i.attach_left)).collect();
                let inlay_colors: Vec<Option<Hsla>> = in_line().map(|i| i.color).collect();
                let line = buffer.line(index);
                // Password input: the display text is replaced with `•` per character; the `DisplayLine`
                // column → byte map follows that text, so cursors and selections stay exact.
                let line = if view.masked { "•".repeat(line.chars().count()) } else { line };
                let (display, hints) = DisplayLine::with_inlays(&line, view.tab_size, &inlays);
                while spans.get(next_span).is_some_and(|(r, _): &(Range<usize>, _)| r.end <= start) {
                    next_span += 1;
                }
                // Word wrap segments; only the visible ones are shaped. Very long segments (single-line minified
                // JSON/JS) only up to `MAX_SHAPED_BYTES`: DirectWrite shaping 100 KB
                // per frame = frozen UI.
                let breaks = wraps.breaks(index);
                let mut starts = vec![0];
                starts.extend(breaks.iter().map(|b| display.col_to_byte(b.col)));
                let end_byte = |k: usize| starts.get(k + 1).copied().unwrap_or(display.text.len());
                let shown = |k: usize| starts[k]..display.text.floor_char_boundary(end_byte(k).min(starts[k] + MAX_SHAPED_BYTES));
                let visible_ks: Vec<usize> = ks.iter().copied().filter(|&k| k < starts.len()).collect();
                // Colors are only computed for the shaped bytes; the rest is one plain run, so giant
                // lines don't walk tens of thousands of tokens every frame.
                let lo = visible_ks.iter().map(|&k| starts[k]).min().unwrap_or(0);
                let hi = visible_ks.iter().map(|&k| shown(k).end).max().unwrap_or(0).max(lo);
                let (lo_col, hi_col) = (start + display.byte_to_col(lo), start + display.byte_to_col(hi));
                // Pieces without a scope use the plain text color.
                let mut runs = Vec::new();
                if lo > 0 {
                    runs.push(run(lo, foreground, &view.font));
                }
                let mut pos = lo;
                let from = next_span + spans[next_span..].partition_point(|(r, _)| r.end <= lo_col);
                for (r, scope) in spans[from..].iter().take_while(|(r, _)| r.start < hi_col.min(end)) {
                    let a = display.col_to_byte(r.start.max(lo_col) - start).max(pos);
                    let b = display.col_to_byte(r.end.min(hi_col).min(end) - start);
                    if a > pos {
                        runs.push(run(a - pos, foreground, &view.font));
                    }
                    if b > a {
                        let token = view.token(scope);
                        runs.push(run(b - a, token.0, &token.1));
                        pos = b;
                    }
                }
                if display.text.len() > pos {
                    runs.push(run(display.text.len() - pos, foreground, &view.font));
                }
                // Semantic tokens over the tree-sitter colors.
                let first_token = view.semantic.partition_point(|t| t.range.end <= start);
                let tokens = view.semantic[first_token..]
                    .iter()
                    .take_while(|t| t.range.start < end)
                    .filter_map(|t| {
                        let style = t.scope.and_then(|s| view.semantic_styles.get(s)).filter(|s| s.color.is_some() || s.italic || s.bold);
                        let underline = t.mutable && view.mutable_underline;
                        let range = display.col_to_byte(t.range.start.max(start) - start)..display.col_to_byte(t.range.end.min(end) - start);
                        (style.is_some() || underline).then_some((range, (style, underline)))
                    })
                    .collect();
                restyle_each(&mut runs, tokens, |r, &(style, underline)| {
                    if let Some(s) = style {
                        r.color = s.color.unwrap_or(r.color);
                        if s.italic {
                            r.font.style = FontStyle::Italic;
                        }
                        if s.bold {
                            r.font.weight = FontWeight::BOLD;
                        }
                    }
                    if underline {
                        r.underline = Some(UnderlineStyle { thickness: px(1.), color: Some(r.color), wavy: false });
                    }
                });
                // `editor.bracketPairColorization.enabled`: bracket colors per level, over the token colors.
                if view.opts.bracket_pair_colorization {
                    let brackets = view
                        .editor
                        .bracket_levels(lo_col..hi_col)
                        .into_iter()
                        .filter_map(|(at, level)| Some((display.col_to_byte(at - start)..display.col_to_byte(at + 1 - start), view.colors.bracket(level)?)))
                        .collect();
                    restyle_each(&mut runs, brackets, |r, &color| r.color = color);
                }
                if let Some(link) = view.link.as_ref().filter(|l| l.start < end && l.end > start) {
                    let a = display.col_to_byte(link.start.max(start) - start);
                    let b = display.col_to_byte(link.end.min(end) - start);
                    let color = view.colors.list_highlight;
                    restyle(&mut runs, a..b, |r| {
                        r.color = color;
                        r.underline = Some(UnderlineStyle { thickness: px(1.), color: Some(color), wavy: false });
                    });
                }
                for h in &hints {
                    restyle(&mut runs, h.clone(), |r| {
                        (r.color, r.font, r.strikethrough) = (view.colors.inlay_foreground, inlay_font.clone(), None);
                    });
                }
                // Diagnostic tags: unused code is faded, deprecated code struck through.
                for d in tagged.iter().filter(|d| d.range.start < end && d.range.end > start) {
                    let a = display.col_to_byte(d.range.start.max(start) - start);
                    let b = display.col_to_byte(d.range.end.min(end) - start);
                    let opacity = view.colors.unnecessary_opacity;
                    restyle(&mut runs, a..b, |r| {
                        if d.unnecessary {
                            r.color = r.color.opacity(opacity);
                        }
                        if d.deprecated {
                            r.strikethrough = Some(StrikethroughStyle { thickness: px(1.), color: Some(r.color) });
                        }
                    });
                }
                let segs = visible_ks
                    .iter()
                    .map(|&k| {
                        let r = shown(k);
                        let seg_hints: Vec<Range<usize>> =
                            hints.iter().filter(|h| h.start >= r.start && h.end <= r.end).map(|h| h.start - r.start..h.end - r.start).collect();
                        let shaped = LineShape::new(window, &display.text[r.clone()], view.font_size, &slice_runs(&runs, &r), &seg_hints, inlay_size);
                        let x = match k.checked_sub(1) {
                            Some(i) => space_width * breaks[i].indent as f32,
                            None => px(0.),
                        };
                        Segment { k, x, shaped }
                    })
                    .collect();
                VisibleLine { index, row: *row, display, starts, segs, inlays: hints, inlay_colors }
            })
            .collect();
        let visible = |line: usize| lines.iter().find(|l| l.index == line);
        // Row and x of column `col` of line `line`, if its row is visible.
        let pos_of = |line: usize, col: usize, upstream: bool| -> Option<(usize, Pixels)> {
            let l = visible(line)?;
            l.pos(l.display.col_to_byte(col), upstream)
        };

        // Room left/right of the cursor when scrolling horizontally: 4 characters, but no more than
        // a quarter of the text area width (narrow input boxes like the hex color picker).
        let margin = (digit_width * 4.).min(text_width / 4.);
        if view.autoscroll
            && let Some((_, x)) = pos_of(head_line, head_col, primary.upstream())
        {
            if x < scroll.x + margin {
                scroll.x = (x - margin).max(px(0.));
            } else if x > scroll.x + text_width - margin {
                scroll.x = x - text_width + margin;
            }
        }
        // Right limit of horizontal scroll: the longest line of the whole document (computed once per
        // text version), plus room for a cursor at its end (same as the autoscroll margin).
        // ponytail: the width is estimated as char count × digit width; tabs and wide letters (CJK) not
        // yet shown aren't counted, the shown ones are measured from the shaping result (`seen`).
        // Only computed when used: with word wrap at viewport width, this O(n) scan on every
        // keystroke isn't needed.
        let longest = || {
            let version = view.editor.version();
            match view.longest.get() {
                Some((v, n)) if v == version => n,
                _ => {
                    let n = buffer.longest_line();
                    view.longest.set(Some((version, n)));
                    n
                }
            }
        };
        let seen = lines.iter().flat_map(|l| l.segs.iter().map(|s| l.right(s))).fold(px(0.), Pixels::max);
        let widest = match wrap_width {
            // Wrapped at the viewport width (`on`, `bounded`): no horizontal scroll.
            Some(w) if w <= text_width => px(0.),
            // `wordWrapColumn` wider than the viewport: up to the wrap column.
            Some(w) => seen.max((digit_width * longest() as f32).min(w)),
            None => seen.max(digit_width * longest() as f32),
        };
        let max_x = match widest > px(0.) {
            // A single-line input whose text fits (plus the cursor) is never scrolled.
            true if view.single_line && widest + px(2.) <= text_width => px(0.),
            true => (widest + margin - text_width).max(px(0.)),
            false => px(0.),
        };
        scroll.x = scroll.x.min(max_x);

        let row_y = |row: usize| bounds.top() + lh * slid(slide, row) - scroll.y;
        let text_x = |x: Pixels| text_origin_x + x - scroll.x;
        // Box per visible row for char range `r` (selections, search results). Lines that
        // continue to the next line get an extra digit width (the `\n` marker).
        let range_rects = |r: Range<usize>, out: &mut Vec<Bounds<Pixels>>| {
            let (start_line, start_col) = buffer.offset_to_point(r.start);
            let (end_line, end_col) = buffer.offset_to_point(r.end);
            if r.is_empty() {
                if let Some((row, x)) = pos_of(start_line, start_col, false) {
                    out.push(Bounds::new(point(text_x(x), row_y(row)), size(px(0.), lh)));
                }
                return;
            }
            for l in lines.iter().filter(|l| (start_line..=end_line).contains(&l.index)) {
                let a = if l.index == start_line { l.display.col_to_byte(start_col) } else { 0 };
                let (b, newline) = match l.index == end_line {
                    true => (l.display.col_to_byte(end_col), false),
                    false => (l.display.text.len(), true),
                };
                for s in &l.segs {
                    let seg = l.seg_range(s.k);
                    let last = s.k + 1 == l.rows();
                    let (x0, x1) = (a.max(seg.start), b.min(seg.end));
                    // A range starting exactly at the end of a row belongs to the next row, except `\n` at
                    // the end of the line.
                    if x0 > x1 || (x0 == x1 && !(last && newline)) {
                        continue;
                    }
                    let extra = if last && newline { digit_width } else { px(0.) };
                    let (x0, x1) = (l.x_in(s, x0), l.x_in(s, x1));
                    out.push(Bounds::new(point(text_x(x0), row_y(l.row + s.k)), size(x1 - x0 + extra, lh)));
                }
            }
        };
        let (visible_start, visible_end) = match (lines.first(), lines.last()) {
            (Some(first), Some(last)) => (buffer.line_start(first.index), line_end(last.index)),
            _ => (0, 0),
        };
        let mut matches = Vec::new();
        let mut active_match = Vec::new();
        let selection = primary.range();
        let i = view.matches.partition_point(|m| m.end <= visible_start);
        for m in view.matches[i..].iter().take_while(|m| m.start < visible_end) {
            let rects = if *m == selection { &mut active_match } else { &mut matches };
            range_rects(m.clone(), rects);
        }
        // Usages of the symbol at the cursor; only while its text hasn't changed since it was requested.
        let mut word_highlights = Vec::new();
        if view.highlights_version == view.editor.version() {
            for (r, write) in view.highlights.iter().filter(|(r, _)| r.start < visible_end && r.end > visible_start) {
                let mut rects = Vec::new();
                range_rects(r.clone(), &mut rects);
                let color = if *write { view.colors.word_highlight_strong } else { view.colors.word_highlight };
                word_highlights.extend(rects.into_iter().map(|b| (b, color)));
            }
        }
        // Linked editing ranges while the primary cursor is in one of them.
        let linked = view.editor.linked_ranges();
        let head = view.editor.primary().head;
        if linked.iter().any(|r| r.start <= head && head <= r.end) {
            for r in linked.into_iter().filter(|r| r.start < visible_end && r.end > visible_start) {
                let mut rects = Vec::new();
                range_rects(r, &mut rects);
                word_highlights.extend(rects.into_iter().map(|b| (b, view.colors.linked_editing)));
            }
        }
        // Inlay hint background boxes, without their padding spaces; color swatches as a 0.8 em square in
        // the middle of their place like VS Code.
        let mut inlay_boxes = Vec::new();
        for l in &lines {
            for (h, color) in l.inlays.iter().zip(&l.inlay_colors) {
                let Some(s) = l.seg(l.seg_of(h.start, false)) else { continue };
                let y = row_y(l.row + s.k);
                if let Some(color) = color {
                    let side = (view.font_size * 0.8).round().min(lh);
                    let origin = point(text_x(l.x_in(s, h.start)) + px(1.), y + (lh - side) / 2.);
                    inlay_boxes.push((Bounds::new(origin, size(side, side)), Some(*color)));
                    continue;
                }
                let hint = &l.display.text[h.clone()];
                let a = h.start + (hint.len() - hint.trim_start_matches(' ').len());
                let b = h.end - (hint.len() - hint.trim_end_matches(' ').len());
                if b > a {
                    let (x0, x1) = (l.x_in(s, a), l.x_in(s, b));
                    let inset = (lh * 0.12).round();
                    let origin = point(text_x(x0) - px(1.), y + inset);
                    inlay_boxes.push((Bounds::new(origin, size(x1 - x0 + px(2.), lh - inset * 2.)), None));
                }
            }
        }
        let text_area = Bounds::new(point(text_origin_x, bounds.top()), size(text_width, bounds.size.height));
        let mut selections = Vec::new();
        let mut cursors = Vec::new();
        // A single cursor moved by the keyboard glides to its new position (content coordinates,
        // so scrolling isn't animated along). Mouse clicks/drags move it immediately.
        let glide = match o.cursor_smooth_caret.as_str() {
            "off" => false,
            "on" => true,
            _ => !view.selecting,
        } && view.editor.selections().len() == 1
            && !cx.reduce_motion();
        for s in view.editor.selections() {
            if !s.is_empty() {
                range_rects(s.range(), &mut selections);
            }
            let (line, col) = buffer.offset_to_point(s.head);
            let Some(l) = visible(line) else {
                view.caret.set(None);
                continue;
            };
            let byte = l.display.col_to_byte(col);
            let (Some(seg), Some((row, x))) = (l.seg(l.seg_of(byte, s.upstream())), l.pos(byte, s.upstream())) else {
                view.caret.set(None);
                continue;
            };
            let (tx, ty) = (f32::from(x), f32::from(lh) * row as f32);
            let (x, y) = match view.caret.get() {
                Some((mut cx_, mut cy)) if glide => {
                    cx_.set(tx, now);
                    cy.set(ty, now);
                    if cx_.is_running(now) || cy.is_running(now) {
                        view.animate(window);
                    }
                    view.caret.set(Some((cx_, cy)));
                    (cx_.value_at(now), cy.value_at(now))
                }
                _ => {
                    view.caret.set(Some((Tween::new(tx, CARET_GLIDE), Tween::new(ty, CARET_GLIDE))));
                    (tx, ty)
                }
            };
            let origin = point(text_x(px(x)), bounds.top() + px(y) - scroll.y);
            // Width of the character under the cursor (block/underline); at the end of a line or row it is
            // one digit wide.
            let next = l.x_in(seg, l.display.col_to_byte(col + 1));
            let char_w = if next > px(tx) { next - px(tx) } else { digit_width };
            let block = Bounds::new(origin, size(char_w, lh));
            let under = |h: f32| Bounds::new(point(origin.x, origin.y + lh - px(h)), size(char_w, px(h)));
            // Single-line inputs are always line cursors, like VS Code input boxes.
            let style = if view.single_line { "line" } else { o.cursor_style.as_str() };
            let (rect, outline) = match style {
                "block" => (block, false),
                "block-outline" => (block, true),
                "underline" => (under(2.), false),
                "underline-thin" => (under(1.), false),
                "line-thin" => (Bounds::new(origin, size(px(1.), lh)), false),
                _ => {
                    let w = if o.cursor_width > 0. { px(o.cursor_width) } else { px(2.) };
                    (Bounds::new(point(origin.x - px(1.), origin.y), size(w, lh)), false)
                }
            };
            let glyph = (style == "block")
                .then(|| buffer.line(line).chars().nth(col))
                .flatten()
                .filter(|c| !c.is_whitespace())
                .map(|c| shape(c.to_string(), view.colors.cursor_text, window));
            cursors.push(Caret { bounds: rect, outline, glyph });
        }
        let mut brackets = Vec::new();
        if !view.single_line
            && o.match_brackets != "never"
            && let Some((open, close)) = view.editor.bracket_pair()
        {
            for offset in [open, close] {
                range_rects(offset..offset + 1, &mut brackets);
            }
        }
        // The pair lights up when the cursor reaches it; not while typing, which moves the closing bracket.
        let mut bracket_flash = 0.;
        if !view.single_line {
            let (pair, version) = ((!brackets.is_empty()).then(|| view.editor.bracket_pair()).flatten(), view.editor.version());
            let since = match view.bracket_seen.get() {
                Some(seen) if seen.version == version && seen.pair == pair => seen.since,
                Some(seen) if seen.version == version && pair.is_some() && !reduce => Some(now),
                _ => None,
            };
            view.bracket_seen.set(Some(BracketSeen { pair, version, since }));
            if let Some(t) = since.and_then(|s| anim::exit_progress(now.saturating_duration_since(s), BRACKET_FLASH)) {
                bracket_flash = t;
                view.animate(window);
            }
        }

        // Temporary highlights: fully lit briefly, fading (ease-in), then gone; none at all with
        // reduce motion. Backgrounds as wide as the text area per row of the visible lines.
        let fading = |start: Instant, duration: Duration| {
            let elapsed = now.saturating_duration_since(start).saturating_sub(HOLD);
            let alpha = anim::exit_progress(elapsed, duration - HOLD).filter(|_| !reduce)?;
            view.animate(window);
            Some(alpha)
        };
        let line_rows = |line: usize, left: Pixels, width: Pixels| {
            let l = visible(line)?;
            let (a, b) = (l.segs.first()?, l.segs.last()?);
            Some(Bounds::new(point(left, row_y(l.row + a.k)), size(width, lh * (b.k - a.k + 1) as f32)))
        };
        let mut flashes = (Vec::new(), 0.);
        if let Some((ranges, version, start)) = &view.flash
            && *version == view.editor.version()
            && let Some(alpha) = fading(*start, FLASH)
        {
            flashes.1 = alpha;
            for r in ranges.iter().filter(|r| r.start <= visible_end && r.end >= visible_start) {
                // Deleted text: highlight its line.
                match r.is_empty() {
                    true => flashes.0.extend(line_rows(buffer.char_to_line(r.start.min(buffer.len_chars())), text_origin_x, text_width)),
                    false => range_rects(r.clone(), &mut flashes.0),
                }
            }
        }
        let landing = view
            .landing
            .and_then(|(line, start)| Some((line_rows(line, bounds.left(), bounds.size.width)?, fading(start, LANDING)?)));
        let navigation_highlight = view.navigation_highlight.take().and_then(|target| {
            if reduce || (target.require_focus && !view.focus_handle.is_focused(window)) {
                return None;
            }
            let alpha = target.opacity(primary.range(), view.editor.version(), now)?;
            let mut rects = Vec::new();
            if target.range.is_empty() {
                let line = buffer.char_to_line(target.range.start.min(buffer.len_chars()));
                rects.extend(line_rows(line, text_origin_x, text_width));
            } else {
                range_rects(target.range.clone(), &mut rects);
            }
            rects.retain(|rect| rect.intersects(&text_area));
            if rects.is_empty() {
                return None;
            }
            view.navigation_highlight.set(Some(target));
            view.animate(window);
            Some((rects, alpha))
        });

        // Squiggles under the visible diagnostics; errors drawn last.
        let len = buffer.len_chars();
        let mut diagnostics: Vec<&Diagnostic> =
            view.diagnostics.iter().filter(|d| d.range.start <= visible_end && d.range.end >= visible_start).collect();
        diagnostics.sort_by_key(|d| std::cmp::Reverse(d.severity));
        let mut squiggles = Vec::new();
        for d in diagnostics.into_iter().filter(|d| d.severity != Severity::Hint) {
            let start = d.range.start.min(len);
            let end = match d.range.end.min(len).max(start) {
                end if end == start => (start + 1).min(line_end(buffer.char_to_line(start))),
                end => end,
            };
            let mut rects = Vec::new();
            range_rects(start..end, &mut rects);
            // New diagnostics draw from left to right.
            let drawing = !reduce && now < view.squiggle_until;
            let drawn = match drawing.then(|| view.squiggle_born.get(&squiggle_key(d))).flatten() {
                Some(born) => {
                    let t = now.saturating_duration_since(*born).as_secs_f32() / SQUIGGLE_DRAW.as_secs_f32();
                    if t < 1. && !rects.is_empty() {
                        view.animate(window);
                    }
                    anim::ease_out_cubic(t)
                }
                _ => 1.,
            };
            for r in rects {
                let width = r.size.width.max(digit_width) * drawn;
                if width > px(0.) {
                    squiggles.push((point(r.left(), r.bottom() - px(4.)), width, view.colors.severity(d.severity)));
                }
            }
        }

        let mut line_numbers = Vec::new();
        let mut fold_controls = Vec::new();
        let mut folded = Vec::new();
        let mut ellipses = Vec::new();
        let mut glyphs = None;
        let fold_alpha = fold_transition.as_ref().and_then(|t| {
            anim::exit_progress(now.saturating_duration_since(t.start), anim::ENTER).map(|t| t * t)
        });
        // Line numbers, chevrons, and breakpoint dots only on a line's first row (like VS Code).
        let first_row_shown = |l: &VisibleLine| l.seg(0).is_some();
        if !view.single_line {
            for l in &lines {
                let current = l.index == head_line;
                let color = if current { view.colors.gutter_active } else { view.colors.gutter };
                let number = match o.line_numbers.as_str() {
                    _ if !numbers || !first_row_shown(l) => None,
                    "relative" if !current => Some(l.index.abs_diff(head_line)),
                    "interval" if !current && l.index != 0 && (l.index + 1) % 10 != 0 => None,
                    _ => Some(l.index + 1),
                };
                // Not uncovered yet by the lines gliding down.
                let covered = slide.is_some_and(|s| !s.folding && l.row < s.after && l.row as f32 + 0.5 > s.edge);
                if let Some(n) = number.filter(|_| !covered) {
                    line_numbers.push((row_y(l.row), shape(n.to_string(), color, window)));
                }
                let is_folded = folds.map.folds.is_folded(l.index);
                let alpha = fold_alpha.filter(|_| fold_transition.as_ref().is_some_and(|t| t.before.is_folded(l.index) != is_folded));
                if folding && first_row_shown(l) && (alpha.is_some() || is_folded || (view.gutter_hover && view.editor.is_foldable(l.index))) {
                    fold_controls.push((row_y(l.row), is_folded, alpha.unwrap_or(0.)));
                }
                if is_folded {
                    for s in &l.segs {
                        folded.push(Bounds::new(point(text_origin_x, row_y(l.row + s.k)), size(text_width, lh)));
                    }
                    if let Some(s) = l.seg(l.rows() - 1) {
                        ellipses.push(point(text_x(l.right(s) + digit_width), row_y(l.last_row())));
                    }
                }
            }
            glyphs = Some(FoldGlyphs {
                open: shape("⌄".into(), view.colors.fold_control, window),
                closed: shape("›".into(), view.colors.fold_control, window),
                ellipsis: shape("⋯".into(), view.colors.gutter, window),
            });
        }
        // Rows from before the change: the lines being covered, or the ones pushed off the screen.
        let mut ghosts = Vec::new();
        if let (Some(s), Some(t)) = (slide, &fold_transition) {
            for (i, g) in t.ghosts.iter().enumerate() {
                let hidden = folds.map.folds.header_of(g.line) != g.line;
                let row = match s.push {
                    Some(push) if g.line > s.last => g.row as f32 + push,
                    None if s.folding && hidden && g.line <= s.last && (g.row as f32) < s.edge => g.row as f32,
                    _ => continue,
                };
                let y = bounds.top() + lh * row - scroll.y;
                ghosts.push((y, i));
                let first = i == 0 || t.ghosts[i - 1].line != g.line;
                if first && numbers && o.line_numbers == "on" && (s.push.is_some() || row + 0.5 < s.edge) {
                    line_numbers.push((y, shape((g.line + 1).to_string(), view.colors.gutter, window)));
                }
            }
        }
        let ghost_rows = fold_transition.as_ref().map(|t| t.ghosts.clone()).unwrap_or_default();
        if fold_transition.as_ref().is_some_and(|t| now.saturating_duration_since(t.start) < FOLD_SLIDE) {
            view.fold_transition.set(fold_transition);
            view.animate(window);
        }
        // Git change bars between the line numbers and fold chevrons (along all rows of
        // that line); deleted lines are marked by a short piece at their line boundary.
        let mut diff_marks = Vec::new();
        if let (Some(first), Some(last)) = (lines.first(), lines.last())
            && !view.line_changes.is_empty()
            && !view.diff_side
            && matches!(o.diff_decorations.as_str(), "all" | "gutter")
        {
            let x = bounds.left() + gutter_width - px(fold_w + 9.);
            let (first, last) = (first.index, last.index);
            for c in view.line_changes.iter().filter(|c| c.lines.end + 1 >= first && c.lines.start <= last + 1) {
                match c.kind {
                    git::LineKind::Deleted => {
                        // Deleted at the end of the file: marker below the last row of the last line.
                        let (line, at_end) = match c.lines.start < total_lines {
                            true => (c.lines.start, false),
                            false => (total_lines - 1, true),
                        };
                        if let Some(l) = visible(line) {
                            let (row, below) = if at_end { (l.last_row(), lh) } else { (l.row, px(0.)) };
                            if row_shown(row) {
                                let y = row_y(row) + below - px(2.);
                                diff_marks.push((Bounds::new(point(x - px(1.), y), size(px(6.), px(4.))), view.colors.diff_deleted));
                            }
                        }
                    }
                    kind => {
                        let color = if kind == git::LineKind::Added { view.colors.diff_added } else { view.colors.diff_modified };
                        for line in c.lines.start.max(first)..c.lines.end.min(last + 1) {
                            if let Some(l) = visible(line) {
                                for s in &l.segs {
                                    diff_marks.push((Bounds::new(point(x, row_y(l.row + s.k)), size(px(3.), lh)), color));
                                }
                            }
                        }
                    }
                }
            }
        }
        // Breakpoints: red dot (gray if not yet verified), faint dot on the hovered
        // line; the debug frame arrow in the same column.
        let mut breakpoint_dots = Vec::new();
        let mut lightbulb = None;
        let mut debug_line = None;
        if glyph_margin {
            let dot = |l: &VisibleLine| {
                let r = (lh * 0.24).min(px(5.));
                let center = point(bounds.left() + px(4. + BREAKPOINT_COLUMN / 2.), row_y(l.row) + lh / 2.);
                Bounds::new(point(center.x - r, center.y - r), size(r * 2., r * 2.))
            };
            let first_visible = |line: usize| visible(line).filter(|l| first_row_shown(l));
            for &(line, verified, kind) in &view.breakpoints {
                if let Some(l) = first_visible(line) {
                    let color = if verified { view.colors.breakpoint } else { view.colors.breakpoint_unverified };
                    breakpoint_dots.push((dot(l), color, kind));
                }
            }
            // A new breakpoint pops in, a removed one shrinks away.
            for &(line, verified, kind, appearing, since) in &view.breakpoint_anim {
                let t = now.saturating_duration_since(since).as_secs_f32() / BREAKPOINT_IN.as_secs_f32();
                let Some(l) = first_visible(line).filter(|_| t < 1. && !reduce) else { continue };
                view.animate(window);
                let scale = if appearing { 0.3 + 0.7 * anim::ease_out_back(t) } else { 1. - t * t };
                let full = dot(l);
                let b = Bounds::centered_at(full.center(), full.size.map(|s| s * scale));
                match breakpoint_dots.iter_mut().find(|d| appearing && d.0 == full) {
                    Some(d) => d.0 = b,
                    None => {
                        let color = if verified { view.colors.breakpoint } else { view.colors.breakpoint_unverified };
                        breakpoint_dots.push((b, color, kind));
                    }
                }
            }
            let bulb_line = view.lightbulb_line();
            if let Some(l) = bulb_line.and_then(first_visible) {
                let side = (lh * 0.8).min(px(BREAKPOINT_COLUMN));
                let origin = point(bounds.left() + px(4. + BREAKPOINT_COLUMN / 2.) - side / 2., row_y(l.row) + (lh - side) / 2.);
                lightbulb = Some(Bounds::new(origin, size(side, side)));
            }
            if let Some(l) = view.breakpoint_hover.filter(|h| !view.breakpoints.iter().any(|b| b.0 == *h) && bulb_line != Some(*h)).and_then(first_visible) {
                breakpoint_dots.push((dot(l), view.colors.breakpoint.opacity(0.4), BreakpointKind::Plain));
            }
            // Debug frame background along the visible rows; its arrow on the first row.
            // On step, the highlight and its arrow glide from the previous line (if close).
            match view.debug_line.and_then(visible).and_then(|l| Some((l, l.segs.first()?, l.segs.last()?))) {
                Some((l, a, b)) => {
                    let target = f32::from(lh) * (l.row + a.k) as f32;
                    let y = match view.debug_glide.get() {
                        Some(mut t) if !reduce && (t.target() - target).abs() <= f32::from(bounds.size.height) => {
                            t.set(target, now);
                            if t.is_running(now) {
                                view.animate(window);
                            }
                            view.debug_glide.set(Some(t));
                            t.value_at(now)
                        }
                        _ => {
                            view.debug_glide.set(Some(Tween::new(target, DEBUG_GLIDE)));
                            target
                        }
                    };
                    let y = bounds.top() + px(y) - scroll.y;
                    let line_bg = Bounds::new(point(bounds.left(), y), size(bounds.size.width, lh * (b.k - a.k + 1) as f32));
                    debug_line = Some((line_bg, first_row_shown(l).then(|| point(bounds.left() + px(4.), y))));
                }
                _ => view.debug_glide.set(None),
            }
        }
        // Blame at the end of the last row of the cursor line (only a single cursor without a selection, like
        // VS Code).
        let blame = match &view.blame {
            Some((line, text)) if *line == head_line && view.editor.selections().len() == 1 && view.editor.primary().is_empty() => {
                visible(*line).and_then(|l| {
                    let s = l.seg(l.rows() - 1)?;
                    let mut font = view.font.clone();
                    font.style = FontStyle::Italic;
                    let shaped = window.text_system().shape_line(
                        text.clone().into(),
                        view.font_size,
                        &[run(text.len(), view.colors.blame, &font)],
                        None,
                    );
                    Some((point(text_x(l.right(s) + digit_width * 4.), row_y(l.last_row())), shaped))
                })
            }
            _ => None,
        };

        // Code lens: commands separated by ` | `, aligned with the indentation of the line below, font and
        // size from `editor.codeLensFontFamily` / `codeLensFontSize`.
        let mut code_lenses = Vec::new();
        let mut lens_hits = Vec::new();
        let lens_size = px(view.opts.code_lens_font_size());
        let lens_font = Font { family: view.opts.code_lens_font().to_string().into(), ..view.font.clone() };
        for &(row, line) in &lens_rows {
            let Some(lens) = view.conflict_lenses.iter().chain(&view.lenses).find(|l| buffer.char_to_line(l.offset.min(buffer.len_chars())) == line)
            else {
                continue;
            };
            let indent: usize = buffer.line(line).chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { view.tab_size } else { 1 }).sum();
            let mut x = text_x(digit_width * indent as f32);
            let y = row_y(row);
            for (i, (title, command)) in lens.items.iter().enumerate() {
                if i > 0 {
                    let sep = window.text_system().shape_line(" | ".into(), lens_size, &[run(3, view.colors.code_lens, &lens_font)], None);
                    let w = sep.width();
                    code_lenses.push((point(x, y), sep));
                    x += w;
                }
                let shaped = window.text_system().shape_line(title.clone().into(), lens_size, &[run(title.len(), view.colors.code_lens, &lens_font)], None);
                let w = shaped.width();
                if !command.is_null() {
                    lens_hits.push((Bounds::new(point(x, y), size(w, lh)), command.clone()));
                }
                code_lenses.push((point(x, y), shaped));
                x += w;
            }
        }

        let placeholder = view
            .placeholder
            .as_ref()
            .filter(|_| buffer.len_chars() == 0)
            .map(|text| shape(text.clone(), view.colors.description, window));

        // Cursor line highlight: all rows of that line if wrapped (like VS Code), clamped
        // to the editor area.
        let mut line_highlight = Vec::new();
        if !view.single_line && view.editor.selections().len() == 1 && view.editor.primary().is_empty() {
            let first = folds.line_to_row(head_line);
            let top = row_y(first).max(bounds.top());
            let bottom = (row_y(first) + lh * wraps.rows(head_line) as f32).min(bounds.bottom());
            if bottom > top {
                let height = bottom - top;
                let gutter = Bounds::new(point(bounds.left(), top), size(gutter_width, height));
                let text = Bounds::new(point(text_origin_x, top), size(bounds.size.width - gutter_width, height));
                match o.render_line_highlight.as_str() {
                    "none" => {}
                    "gutter" => line_highlight.push(gutter),
                    "line" => line_highlight.push(text),
                    _ => line_highlight.extend([gutter, text]),
                }
            }
        }

        // Merge conflict block backgrounds as wide as the text area: marker lines denser than their content.
        let mut conflict_bands = Vec::new();
        if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
            let (current, common, incoming) = (view.colors.merge_current, view.colors.merge_common, view.colors.merge_incoming);
            for k in view.conflicts.iter().filter(|k| k.end >= first.index && k.start <= last.index) {
                for line in k.start.max(first.index)..=k.end.min(last.index) {
                    let color = match line {
                        l if l == k.start => current.0,
                        l if l == k.end => incoming.0,
                        l if l == k.separator => continue,
                        l if l > k.separator => incoming.1,
                        l if Some(l) == k.base => common.0,
                        l if k.base.is_some_and(|b| l > b) => common.1,
                        _ => current.1,
                    };
                    if let Some(l) = visible(line) {
                        let top = row_y(l.row);
                        let height = lh * (l.last_row() - l.row + 1) as f32;
                        conflict_bands.push((Bounds::new(point(text_origin_x, top), size(text_width, height)), color));
                    }
                }
            }
        }

        // Diff tab: backgrounds of changed lines, their character highlights, and zone row content (filler,
        // or old lines in inline mode).
        let decor = &view.diff_decor;
        let (line_bg, text_bg) = if decor.removed { view.colors.diff_removed } else { view.colors.diff_inserted };
        for l in lines.iter().filter(|l| decor.lines.binary_search(&l.index).is_ok()) {
            let height = lh * (l.last_row() - l.row + 1) as f32;
            conflict_bands.push((Bounds::new(point(text_origin_x, row_y(l.row)), size(text_width, height)), line_bg));
        }
        for (line, cols) in decor.marks.iter().filter(|(line, _)| visible(*line).is_some()) {
            let start = buffer.line_start(*line);
            let len = buffer.line_len(*line);
            let mut rects = Vec::new();
            range_rects(start + cols.start.min(len)..start + cols.end.min(len), &mut rects);
            word_highlights.extend(rects.into_iter().map(|b| (b, text_bg)));
        }
        for &(row, z, k) in &zone_rows {
            let y = row_y(row);
            let band = Bounds::new(point(text_origin_x, y), size(text_width, lh));
            let Some(zone) = decor.zones.get(z).and_then(|(_, rows)| rows.get(k)) else { continue };
            let Some(old) = zone else {
                conflict_bands.push((band, view.colors.diagonal_fill));
                continue;
            };
            conflict_bands.push((band, view.colors.diff_removed.0));
            let mut runs = Vec::new();
            let mut pos = 0;
            for (r, scope) in &old.spans {
                if r.start < pos || r.end > old.text.len() {
                    continue;
                }
                if r.start > pos {
                    runs.push(run(r.start - pos, foreground, &view.font));
                }
                let token = view.token(scope);
                runs.push(run(r.len(), token.0, &token.1));
                pos = r.end;
            }
            if old.text.len() > pos {
                runs.push(run(old.text.len() - pos, foreground, &view.font));
            }
            let shaped = window.text_system().shape_line(old.text.clone().into(), view.font_size, &runs, None);
            for m in old.marks.iter().filter(|m| m.end <= old.text.len()) {
                let (x0, x1) = (shaped.x_for_index(m.start), shaped.x_for_index(m.end));
                word_highlights.push((Bounds::new(point(text_x(x0), y), size(x1 - x0, lh)), view.colors.diff_removed.1));
            }
            code_lenses.push((point(text_x(px(0.)), y), shaped));
        }

        // Vertical rulers at `editor.rulers` columns (one digit width per column, monospace font).
        let rulers: Vec<Bounds<Pixels>> = match view.single_line {
            true => Vec::new(),
            false => o
                .ruler_columns()
                .into_iter()
                .map(|col| Bounds::new(point(text_x(digit_width * col as f32), bounds.top()), size(px(1.), bounds.size.height)))
                .collect(),
        };

        // Whitespace: a dot in the middle of spaces, a horizontal line on tabs.
        let mut whitespace = Vec::new();
        let ws_mode = o.render_whitespace.as_str();
        let selected: Vec<Range<usize>> = match ws_mode {
            "selection" => view.editor.selections().iter().filter(|s| !s.is_empty()).map(|s| s.range()).collect(),
            _ => Vec::new(),
        };
        // The default mode draws nothing without a selection: skip the per-character walk.
        if !view.single_line && ws_mode != "none" && !(ws_mode == "selection" && selected.is_empty()) {
            let dot = (lh * 0.1).clamp(px(1.5), px(2.5));
            for l in &lines {
                let chars: Vec<char> = buffer.line(l.index).chars().collect();
                let start = buffer.line_start(l.index);
                let first = chars.iter().position(|c| !c.is_whitespace()).unwrap_or(chars.len());
                let last = chars.iter().rposition(|c| !c.is_whitespace());
                let is_ws = |i: Option<usize>| i.and_then(|i| chars.get(i)).is_some_and(|c| *c == ' ' || *c == '\t');
                for (i, &c) in chars.iter().enumerate() {
                    if c != ' ' && c != '\t' {
                        continue;
                    }
                    let trailing = last.is_none_or(|last| i > last);
                    let show = match ws_mode {
                        "all" => true,
                        "trailing" => trailing,
                        "boundary" => c == '\t' || i < first || trailing || is_ws(i.checked_sub(1)) || is_ws(Some(i + 1)),
                        "selection" => selected.iter().any(|r| r.contains(&(start + i))),
                        _ => false,
                    };
                    let byte = l.display.col_to_byte(i);
                    let Some(s) = l.seg(l.seg_of(byte, false)).filter(|_| show) else { continue };
                    let x0 = text_x(l.x_in(s, byte));
                    let x1 = text_x(l.x_in(s, l.display.col_to_byte(i + 1)));
                    let mid = row_y(l.row + s.k) + lh / 2.;
                    whitespace.push(match c {
                        ' ' => Bounds::new(point((x0 + x1 - dot) / 2., mid - dot / 2.), size(dot, dot)),
                        _ => Bounds::new(point(x0 + px(2.), mid), size((x1 - x0 - px(4.)).max(px(1.)), px(1.))),
                    });
                }
            }
        }

        // Indent guides at every tab multiple; empty lines follow the level of the next non-empty line below.
        // On continuation rows of wrapped lines only those falling in their indentation area.
        let mut indent_guides = Vec::new();
        if !view.single_line && o.indent_guides {
            let tab = view.tab_size.max(1);
            let mut below = 0;
            for l in lines.iter().rev() {
                let text = &l.display.text;
                let level = if text.trim().is_empty() {
                    below
                } else {
                    below = (text.len() - text.trim_start_matches(' ').len()) / tab;
                    below
                };
                for s in &l.segs {
                    for k in 0..level {
                        let x = digit_width * (k * tab) as f32;
                        if s.k == 0 || x < s.x {
                            indent_guides.push(Bounds::new(point(text_x(x), row_y(l.row + s.k)), size(px(1.), lh)));
                        }
                    }
                }
            }
        }

        let mut minimap = None;
        let mut minimap_blocks = Vec::new();
        if show_minimap {
            let mm_bounds = Bounds::new(
                point(bounds.right() - px(SCROLLBAR_WIDTH + mm_width), bounds.top()),
                size(px(mm_width), bounds.size.height),
            );
            let capacity = f32::from(bounds.size.height) / MINIMAP_ROW;
            let scroll_rows = scroll.y / lh;
            let (first, k) = minimap_scroll(total_rows, capacity, scroll_rows);
            let first_row = first.floor() as usize;
            // Lens rows are left empty in the minimap; wrapped lines get one row per segment.
            let rows: Vec<(usize, usize, usize)> = (first_row..(first_row + capacity.ceil() as usize + 1).min(total_rows))
                .filter_map(|r| match folds.row_to_line(r) {
                    (line, seg, None) => Some((r, line, seg)),
                    _ => None,
                })
                .collect();
            let mut indices: Vec<usize> = rows.iter().map(|&(_, line, _)| line).collect();
            indices.dedup();
            let spans = spans_for(&indices, MINIMAP_SPANS);
            let tab = view.tab_size.max(1);
            let max_cols = ((mm_width - 8.) / MINIMAP_CHAR) as usize;
            let mut next_span = 0;
            for &(row, index, seg) in &rows {
                let y = mm_bounds.top() + px(MINIMAP_ROW * (row as f32 - first));
                let start = buffer.line_start(index);
                let (from, to, indent) = wraps.bounds(index, seg, buffer.line_len(index));
                while spans.get(next_span).is_some_and(|(r, _): &(Range<usize>, _)| r.end <= start + from) {
                    next_span += 1;
                }
                // Adjacent non-space characters of the same color become one block.
                let mut push = |run: Option<(usize, usize, Hsla)>| {
                    if let Some((from, to, color)) = run {
                        let origin = point(mm_bounds.left() + px(4. + from as f32 * MINIMAP_CHAR), y);
                        let block = size(px((to - from) as f32 * MINIMAP_CHAR), px(MINIMAP_ROW * 0.75));
                        minimap_blocks.push((Bounds::new(origin, block), color.opacity(0.6)));
                    }
                };
                let (mut span, mut col, mut run) = (next_span, indent, None::<(usize, usize, Hsla)>);
                // Color of the span last looked up: one theme lookup per span, not per character.
                let mut span_color = None::<(usize, Hsla)>;
                for (i, c) in buffer.rope().line(index).chars().enumerate().take(to).skip(from) {
                    if col >= max_cols {
                        break;
                    }
                    let width = if c == '\t' { tab - col % tab } else { 1 };
                    if c.is_whitespace() {
                        push(run.take());
                    } else {
                        let offset = start + i;
                        while spans.get(span).is_some_and(|(r, _)| r.end <= offset) {
                            span += 1;
                        }
                        let color = match spans.get(span) {
                            Some((r, scope)) if r.start <= offset => match span_color {
                                Some((at, color)) if at == span => color,
                                _ => span_color.insert((span, view.token(scope).0)).1,
                            },
                            _ => foreground,
                        };
                        match &mut run {
                            Some((_, end, c)) if *c == color && *end == col => *end = col + width,
                            _ => {
                                push(run.take());
                                run = Some((col, col + width, color));
                            }
                        }
                    }
                    col += width;
                }
                push(run);
            }
            let viewport_rows = bounds.size.height / lh;
            let slider = Bounds::new(
                point(mm_bounds.left(), mm_bounds.top() + px(MINIMAP_ROW * scroll_rows * k)),
                size(mm_bounds.size.width, px(MINIMAP_ROW * viewport_rows)),
            );
            let max_row = total_rows.saturating_sub(1) as f32;
            minimap = Some(Minimap { bounds: mm_bounds, slider, k, first, viewport_rows, max_row });
        }

        let mut scrollbar = None;
        let mut scrollbar_hitbox = None;
        let (mut hscrollbar, mut hscrollbar_hitbox) = (None, None);
        let mut markers = Vec::new();
        let mut diagnostic_markers = Vec::new();
        if !view.single_line {
            let track = Bounds::new(
                point(bounds.right() - px(SCROLLBAR_WIDTH), bounds.top()),
                size(px(SCROLLBAR_WIDTH), bounds.size.height),
            );
            let viewport = f32::from(bounds.size.height);
            let content = f32::from(lh) * total_rows as f32;
            if let Some((top, height)) = scrollbar_thumb(viewport, content, f32::from(max_y), f32::from(scroll.y)) {
                let thumb = Bounds::new(
                    point(track.left() + px(3.), track.top() + px(top)),
                    size(px(SCROLLBAR_WIDTH - 6.), px(height)),
                );
                scrollbar = Some(Scrollbar { track, thumb, max_scroll: max_y });
            }
            // The row of that offset (segments of wrapped lines counted), as a position on the track.
            let marker_y = |offset: usize, upstream: bool| {
                let ratio = folds.offset_row(&buffer, offset, upstream) as f32 / total_rows.max(1) as f32;
                (track.top() + track.size.height * ratio).floor()
            };
            // One marker per track pixel: after one match, jump to the first match in the
            // next pixel row. Common queries in large files have hundreds of thousands of matches; previously
            // every match was mapped to a row every frame (tens of ms).
            let mut i = 0;
            while let Some(m) = view.matches.get(i) {
                let y = marker_y(m.start, false);
                let b = Bounds::new(point(track.right() - px(6.), y), size(px(4.), px(2.)));
                markers.push((b, view.colors.ruler_match));
                let next = next_marker_row(y - track.top(), track.size.height, total_rows);
                let from = match next < total_rows {
                    true => buffer.line_start(folds.row_to_line(next).0),
                    false => usize::MAX,
                };
                i = (i + 1).max(view.matches.partition_point(|m| m.start < from));
            }
            for d in view.diagnostics.iter().filter(|d| d.severity <= Severity::Warning) {
                let y = marker_y(d.range.start.min(len), false);
                let b = Bounds::new(point(track.left() + px(2.), y), size(px(4.), px(3.)));
                markers.push((b, view.colors.severity(d.severity)));
                diagnostic_markers.push((b, d.range.start.min(len)..d.range.end.min(len)));
            }
            for s in view.editor.selections() {
                let y = marker_y(s.head, s.upstream());
                let b = Bounds::new(point(track.left() + px(2.), y), size(px(SCROLLBAR_WIDTH - 4.), px(2.)));
                markers.push((b, view.colors.ruler_cursor));
            }
            // Arrow cursor over the scrollbar and minimap.
            let left = minimap.map_or(track.left(), |m: Minimap| m.bounds.left());
            let area = Bounds::from_corners(point(left, track.top()), track.bottom_right());
            scrollbar_hitbox = Some(window.insert_hitbox(area, HitboxBehavior::Normal));
            // Horizontal scrollbar at the bottom of the text area, only if some line is wider.
            let track = Bounds::new(
                point(text_origin_x, bounds.bottom() - px(SCROLLBAR_WIDTH)),
                size(text_width, px(SCROLLBAR_WIDTH)),
            );
            let viewport = f32::from(text_width);
            if let Some((left, width)) = scrollbar_thumb(viewport, viewport + f32::from(max_x), f32::from(max_x), f32::from(scroll.x)) {
                let thumb = Bounds::new(
                    point(track.left() + px(left), track.top() + px(3.)),
                    size(px(width), px(SCROLLBAR_WIDTH - 6.)),
                );
                hscrollbar = Some(Scrollbar { track, thumb, max_scroll: max_x });
                hscrollbar_hitbox = Some(window.insert_hitbox(track, HitboxBehavior::Normal));
            }
        }
        let mut gutter_hitbox = None;
        let mut fold_hitboxes = Vec::new();
        let mut breakpoint_hitbox = None;
        if !view.single_line {
            let gutter = Bounds::new(bounds.origin, size(gutter_width, bounds.size.height));
            gutter_hitbox = Some(window.insert_hitbox(gutter, HitboxBehavior::Normal));
            if glyph_margin {
                let column = Bounds::new(bounds.origin, size(px(BREAKPOINT_COLUMN + 4.), bounds.size.height));
                breakpoint_hitbox = Some(window.insert_hitbox(column, HitboxBehavior::Normal));
            }
            for &(y, _, _) in &fold_controls {
                let chevron = Bounds::new(point(text_origin_x - px(FOLD_COLUMN + 4.), y), size(px(FOLD_COLUMN + 4.), lh));
                fold_hitboxes.push(window.insert_hitbox(chevron, HitboxBehavior::Normal));
            }
        }

        let lens_hitboxes = lens_hits.iter().map(|(b, _)| window.insert_hitbox(*b, HitboxBehavior::Normal)).collect();

        // Sticky scroll: headers of the regions containing the top line stick to the top of the text area.
        let mut sticky = Vec::new();
        if !view.is_input() && !view.diff_side && o.sticky_scroll && total_rows > 0 {
            let max = o.sticky_scroll_max.min((bounds.size.height / lh) as usize / 3);
            let regions = view.editor.fold_regions();
            let line_at = |row: usize| folds.row_to_line(row.min(total_rows - 1)).0;
            let end_row = |line: usize| (folds.line_to_row(line) + wraps.rows(line)) as f32;
            let headers = sticky_headers(&regions, max, scroll.y / lh, line_at, end_row);
            let mut header_lines: Vec<usize> = headers.iter().map(|(index, _)| *index).collect();
            header_lines.sort_unstable();
            let spans = spans_for(&header_lines, STICKY_SPANS);
            for (slot, (index, y)) in headers.into_iter().enumerate() {
                let (start, end) = (buffer.line_start(index), line_end(index));
                let display = DisplayLine::new(&buffer.line(index), view.tab_size);
                let mut runs = Vec::new();
                let mut pos = 0;
                let from = spans.partition_point(|(r, _)| r.end <= start);
                for (r, scope) in spans[from..].iter().take_while(|(r, _)| r.start < end) {
                    let a = display.col_to_byte(r.start.max(start) - start).max(pos);
                    let b = display.col_to_byte(r.end.min(end) - start);
                    if a > pos {
                        runs.push(run(a - pos, foreground, &view.font));
                    }
                    if b > a {
                        let token = view.token(scope);
                        runs.push(run(b - a, token.0, &token.1));
                        pos = b;
                    }
                }
                if display.text.len() > pos {
                    runs.push(run(display.text.len() - pos, foreground, &view.font));
                }
                let shaped = LineShape::new(window, &display.text, view.font_size, &runs, &[], inlay_size);
                let number = numbers.then(|| shape((index + 1).to_string(), view.colors.gutter, window));
                sticky.push(StickyLine { index, slot, y: bounds.top() + lh * y, shaped, number });
            }
        }

        Prepaint {
            sticky,
            gutter_width,
            text_origin_x,
            scroll,
            lines,
            line_numbers,
            numbers_right,
            fold_controls,
            folded,
            ellipses,
            glyphs,
            selections,
            matches,
            active_match,
            word_highlights,
            inlay_boxes,
            slide,
            ghosts,
            ghost_rows,
            bracket_flash,
            brackets,
            cursors,
            line_highlight,
            conflict_bands,
            indent_guides,
            rulers,
            whitespace,
            scrollbar,
            scrollbar_hitbox,
            hscrollbar,
            hscrollbar_hitbox,
            gutter_hitbox,
            fold_hitboxes,
            breakpoint_hitbox,
            minimap,
            minimap_blocks,
            text_area,
            markers,
            diagnostic_markers,
            squiggles,
            diff_marks,
            breakpoint_dots,
            lightbulb,
            debug_line,
            flashes,
            landing,
            navigation_highlight,
            blame,
            code_lenses,
            lens_hits,
            lens_hitboxes,
            placeholder,
            wraps,
            text_width,
            char_width: digit_width,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        p: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = self.view.read(cx);
        let (dragged, hovered) = (view.scroll_drag.map(|(zone, _)| zone), view.scroll_hover);
        let sticky_hover = view.sticky_hover;
        let focus = view.focus_handle.clone();
        let colors = view.colors;
        let lh = view.line_height();
        // Blinking only while the window is active and the editor focused; otherwise no timer.
        let blink_style = view.opts.cursor_blinking.clone();
        let slider_always = view.opts.minimap_show_slider == "always";
        let blinking = focus.is_focused(window) && window.is_window_active() && !cx.reduce_motion() && blink_style != "solid";
        let (caret_alpha, blink_at) = match blinking {
            true => {
                // `blink`: on/off without fading; `smooth`/`phase`/`expand` fade.
                let (alpha, next) = anim::caret_blink(view.last_activity.elapsed(), blink_style != "blink");
                (alpha, Some(view.last_activity + next))
            }
            false => (1., None),
        };
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.view.clone()), cx);

        // Half-scrolled-out lines (line numbers, guides) must not be drawn over the
        // breadcrumb/tab bar: all editor painting is clipped to the element bounds.
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.paint_quad(fill(bounds, colors.background));
            for b in &p.line_highlight {
                window.paint_quad(fill(*b, colors.line_highlight));
            }
            for (b, color) in &p.conflict_bands {
                window.paint_quad(fill(*b, *color));
            }
            if let Some((line, _)) = p.debug_line {
                window.paint_quad(fill(line, colors.stack_frame));
            }
            if let Some((line, alpha)) = p.landing {
                window.paint_quad(fill(line, colors.range_highlight.opacity(alpha)));
            }

            let text_area = p.text_area;
            let row_y = |row: usize| bounds.top() + lh * slid(p.slide, row) - p.scroll.y;
            window.with_content_mask(Some(ContentMask { bounds: text_area }), |window| {
                for g in &p.indent_guides {
                    window.paint_quad(fill(*g, colors.indent_guide));
                }
                for r in &p.rulers {
                    window.paint_quad(fill(*r, colors.ruler));
                }
                for line_bg in &p.folded {
                    window.paint_quad(fill(*line_bg, colors.fold_background));
                }
                for (b, color) in &p.word_highlights {
                    window.paint_quad(fill(*b, *color));
                }
                for m in &p.matches {
                    window.paint_quad(fill(*m, colors.find_match));
                }
                for m in &p.active_match {
                    window.paint_quad(fill(*m, colors.find_match));
                }
                for b in &p.flashes.0 {
                    window.paint_quad(fill(*b, colors.range_highlight.opacity(p.flashes.1)).corner_radii(px(2.)));
                }
                for s in &p.selections {
                    window.paint_quad(fill(*s, colors.selection));
                }
                if let Some((rects, alpha)) = &p.navigation_highlight {
                    for rect in rects {
                        window.paint_quad(fill(*rect, colors.range_highlight.opacity(*alpha)).corner_radii(px(2.)));
                    }
                }
                for m in &p.active_match {
                    let edge = Bounds::from_corners(point(m.left(), m.bottom() - px(1.)), m.bottom_right());
                    window.paint_quad(fill(edge, colors.ruler_match));
                }
                for b in p.brackets.iter().filter(|_| p.bracket_flash > 0.) {
                    let glow = b.dilate(px(2.5 * p.bracket_flash));
                    window.paint_quad(fill(glow, colors.bracket_border.opacity(0.4 * p.bracket_flash)).corner_radii(px(3.)));
                }
                for b in &p.brackets {
                    window.paint_quad(quad(*b, px(0.), colors.bracket_background, px(1.), colors.bracket_border, BorderStyle::Solid));
                }
                for w in &p.whitespace {
                    window.paint_quad(fill(*w, colors.whitespace).corner_radii(w.size.height / 2.));
                }
                for (b, color) in &p.inlay_boxes {
                    match color {
                        Some(color) => window.paint_quad(quad(*b, px(0.), *color, px(1.), colors.inlay_foreground, BorderStyle::Solid)),
                        None => window.paint_quad(fill(*b, colors.inlay_background).corner_radii(px(3.))),
                    }
                }
                // Lines being covered or uncovered by a fold end at its moving edge.
                let edge = p.slide.map(|s| {
                    let bottom = bounds.top() + lh * s.edge - p.scroll.y;
                    ContentMask { bounds: Bounds::from_corners(text_area.origin, point(text_area.right(), bottom.max(text_area.top()))) }
                });
                for l in &p.lines {
                    for s in &l.segs {
                        let row = l.row + s.k;
                        let origin = point(p.text_origin_x - p.scroll.x + s.x, row_y(row));
                        let clip = edge.filter(|_| p.slide.is_some_and(|f| !f.folding && row < f.after));
                        window.with_content_mask(clip, |window| s.shaped.paint(origin, lh, window, cx));
                    }
                }
                for &(y, i) in &p.ghosts {
                    let g = &p.ghost_rows[i];
                    let clip = edge.filter(|_| p.slide.is_some_and(|f| f.folding));
                    window.with_content_mask(clip, |window| g.shaped.paint(point(p.text_origin_x - p.scroll.x + g.x, y), lh, window, cx));
                }
                if let Some(shaped) = &p.placeholder {
                    shaped.paint(point(p.text_origin_x, row_y(0)), lh, TextAlign::Left, None, window, cx).ok();
                }
                if let Some((origin, shaped)) = &p.blame {
                    shaped.paint(*origin, lh, TextAlign::Left, None, window, cx).ok();
                }
                for (origin, shaped) in &p.code_lenses {
                    shaped.paint(*origin, lh, TextAlign::Left, None, window, cx).ok();
                }
                for (origin, width, color) in &p.squiggles {
                    let style = UnderlineStyle { thickness: px(1.), color: Some(*color), wavy: true };
                    window.paint_underline(*origin, *width, &style);
                }
                if let Some(g) = &p.glyphs {
                    for origin in &p.ellipses {
                        g.ellipsis.paint(*origin, lh, TextAlign::Left, None, window, cx).ok();
                    }
                }
                if focus.is_focused(window) {
                    let color = colors.cursor.opacity(caret_alpha);
                    for c in &p.cursors {
                        match c.outline {
                            true => window.paint_quad(outline(c.bounds, color, BorderStyle::Solid)),
                            false => window.paint_quad(fill(c.bounds, color)),
                        }
                        if let Some(glyph) = c.glyph.as_ref().filter(|_| caret_alpha >= 0.5) {
                            glyph.paint(c.bounds.origin, lh, TextAlign::Left, None, window, cx).ok();
                        }
                    }
                }
            });

            for (y, number) in &p.line_numbers {
                number.paint(point(p.numbers_right - number.width(), *y), lh, TextAlign::Left, None, window, cx).ok();
            }
            for (b, color) in &p.diff_marks {
                window.paint_quad(fill(*b, *color));
            }
            for &(b, color, kind) in &p.breakpoint_dots {
                paint_breakpoint(b, color, kind, colors.background, window);
            }
            if let Some(b) = p.lightbulb {
                window.paint_svg(b, crate::icons::Icon::Lightbulb.path().into(), None, TransformationMatrix::unit(), colors.lightbulb, cx).ok();
            }
            if let Some((_, Some(origin))) = p.debug_line {
                paint_frame_arrow(origin, lh, colors.stack_frame_arrow, window);
            }
            if let Some(g) = &p.glyphs {
                for &(y, is_folded, alpha) in &p.fold_controls {
                    let glyph = if is_folded { &g.closed } else { &g.open };
                    let center = bounds.left() + p.gutter_width - px(4. + FOLD_COLUMN / 2.);
                    if alpha > 0. {
                        let accent = Bounds::new(point(center - px(7.), y + (lh - px(14.)) / 2.), size(px(14.), px(14.)));
                        window.paint_quad(fill(accent, colors.range_highlight.opacity(alpha)).corner_radii(px(4.)));
                    }
                    let x = center - glyph.width() / 2.;
                    glyph.paint(point(x, y), lh, TextAlign::Left, None, window, cx).ok();
                }
            }

            if let Some(last) = p.sticky.last() {
                let right = p.text_area.right();
                let bottom = last.y + lh;
                window.with_content_mask(Some(ContentMask { bounds: Bounds::from_corners(bounds.origin, point(right, bounds.bottom())) }), |window| {
                    // Inner ones first: outer headers pushed up still cover them.
                    for s in p.sticky.iter().rev() {
                        let row = Bounds::from_corners(point(bounds.left(), s.y), point(right, s.y + lh));
                        window.paint_quad(fill(row, colors.sticky_background));
                        if sticky_hover == Some(s.slot) {
                            window.paint_quad(fill(row, colors.sticky_hover));
                        }
                        if let Some(n) = &s.number {
                            n.paint(point(p.numbers_right - n.width(), s.y), lh, TextAlign::Left, None, window, cx).ok();
                        }
                        let text = Bounds::from_corners(point(p.text_origin_x, s.y), point(right, s.y + lh));
                        window.with_content_mask(Some(ContentMask { bounds: text }), |window| {
                            s.shaped.paint(point(p.text_origin_x - p.scroll.x, s.y), lh, window, cx);
                        });
                    }
                    window.paint_quad(fill(Bounds::from_corners(point(bounds.left(), bottom), point(right, bottom + px(3.))), colors.sticky_shadow.opacity(0.5)));
                    window.paint_quad(fill(Bounds::from_corners(point(bounds.left(), bottom), point(right, bottom + px(1.))), colors.sticky_shadow));
                });
            }

            if let Some(m) = &p.minimap {
                window.paint_quad(fill(m.bounds, colors.minimap_background));
                window.with_content_mask(Some(ContentMask { bounds: m.bounds }), |window| {
                    for (b, color) in &p.minimap_blocks {
                        window.paint_quad(fill(*b, *color));
                    }
                    // `editor.minimap.showSlider`: `mouseover` only while the mouse is over the minimap.
                    let slider = match (dragged, hovered) {
                        (Some(ScrollZone::Minimap), _) => Some(colors.minimap_slider_active),
                        (_, Some(ScrollZone::Minimap)) => Some(colors.minimap_slider_hover),
                        _ => slider_always.then_some(colors.minimap_slider),
                    };
                    if let Some(slider) = slider {
                        window.paint_quad(fill(m.slider, slider));
                        if dragged == Some(ScrollZone::Minimap) {
                            window.paint_quad(quad(m.slider, px(0.), gpui::transparent_black(), px(1.), colors.fold_control, BorderStyle::Solid));
                        }
                    }
                });
            }
            for (b, color) in &p.markers {
                window.paint_quad(fill(*b, *color));
            }
            for (bar, zone) in [(&p.scrollbar, ScrollZone::Scrollbar), (&p.hscrollbar, ScrollZone::HScrollbar)] {
                let Some(bar) = bar else { continue };
                let color = match (dragged, hovered) {
                    (Some(z), _) if z == zone => colors.scrollbar_active,
                    (_, Some(z)) if z == zone => colors.scrollbar_hover,
                    _ => colors.scrollbar,
                };
                window.paint_quad(fill(bar.thumb, color).corner_radii(px(4.)));
            }
            if let Some(hitbox) = &p.scrollbar_hitbox {
                let marker = diagnostic_marker_at(&p.diagnostic_markers, p.scrollbar, window.mouse_position());
                window.set_cursor_style(if marker.is_some() && dragged.is_none() { CursorStyle::PointingHand } else { CursorStyle::Arrow }, hitbox);
            }
            // Kept while the mouse strays off the bar during a drag.
            if dragged.is_some() {
                window.set_window_cursor_style(CursorStyle::Arrow);
            }
            if let Some(hitbox) = &p.hscrollbar_hitbox {
                window.set_cursor_style(CursorStyle::Arrow, hitbox);
            }
            if let Some(hitbox) = &p.gutter_hitbox {
                window.set_cursor_style(CursorStyle::Arrow, hitbox);
            }
            for hitbox in p.fold_hitboxes.iter().chain(&p.breakpoint_hitbox).chain(&p.lens_hitboxes) {
                window.set_cursor_style(CursorStyle::PointingHand, hitbox);
            }
        });

        let lines = std::mem::take(&mut p.lines);
        let (scroll, text_origin_x, scrollbar, hscrollbar, minimap) = (p.scroll, p.text_origin_x, p.scrollbar, p.hscrollbar, p.minimap);
        let lens_hits = std::mem::take(&mut p.lens_hits);
        let diagnostic_markers = std::mem::take(&mut p.diagnostic_markers);
        let right = p.text_area.right();
        let sticky: Vec<_> = p.sticky.iter().map(|s| (s.slot, s.index, Bounds::from_corners(point(bounds.left(), s.y.max(bounds.top())), point(right, s.y + lh)))).collect();
        let (wraps, text_width, char_width) = (p.wraps.clone(), p.text_width, p.char_width);
        self.view.update(cx, |view, cx| {
            // The other diff side follows scroll changes made here (autoscroll, animation).
            if view.diff_side && view.scroll.y != scroll.y {
                cx.notify();
            }
            view.scroll = scroll;
            view.autoscroll = false;
            view.editor.set_wrap_map(wraps);
            view.layout = Some(LayoutCache { bounds, lens_hits, text_origin_x, text_width, char_width, lines, scrollbar, diagnostic_markers, hscrollbar, minimap, sticky });
            view.schedule_blink(blink_at, window, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Colors, MINIMAP_SPANS, SPAN_BLOCK, SPAN_BLOCKS_KEPT, SpanCache, TEXT_SPANS, DisplayLine, Extra, MIN_THUMB, Rows, SemanticToken, completion_changes_text, completion_edits, inspect_rows, item_prefix, max_scroll, minimap_scroll, next_marker_row, line_pieces, restyle, scrollbar_thumb, slice_runs, shift_offset};
    use editor::{Break, Buffer, DisplayMap, Editor, FoldMap, WrapMap};
    use std::ops::Range;
    use std::rc::Rc;
    use gpui::{TextRun, font, px};

    #[test]
    fn fold_change_finds_the_one_region_that_changed() {
        use super::fold_change;
        let map = |spans: &[(usize, usize)]| FoldMap::new(spans.to_vec());
        assert_eq!(fold_change(&map(&[]), &map(&[(3, 9)])), Some((3, 9, true)));
        assert_eq!(fold_change(&map(&[(1, 2), (3, 9)]), &map(&[(1, 2)])), Some((3, 9, false)));
        // Folding a region that already had a fold inside it.
        assert_eq!(fold_change(&map(&[(4, 6)]), &map(&[(3, 9)])), Some((3, 9, true)));
        assert_eq!(fold_change(&map(&[]), &map(&[(1, 2), (3, 9)])), None, "Fold All: several gaps");
        assert_eq!(fold_change(&map(&[(3, 9)]), &map(&[(3, 9)])), None);
    }

    #[test]
    fn fold_slide_starts_at_the_old_rows_and_ends_at_the_new_ones() {
        use super::{FoldSlide, slid};
        // Six lines hidden below row 3: the row below the region moves from 10 to 4 and back.
        for (folding, old, new) in [(true, 10, 4), (false, 4, 10)] {
            let at = |t| FoldSlide::new(folding, 9, old, new, 50, t).unwrap();
            assert_eq!(slid(Some(at(0.)), new), old as f32, "starts where it was");
            assert_eq!(slid(Some(at(1.)), new), new as f32);
            assert_eq!(slid(Some(at(0.5)), 3), 3., "rows above stay");
            assert!((0..=10).map(|i| at(i as f32 / 10.)).all(|s| (s.edge - slid(Some(s), new)).abs() < 0.001), "the edge is the row below");
        }
        // More than a screenful: the lines below are pushed off the screen from their old place.
        let far = FoldSlide::new(false, 500, 4, 500, 50, 1.).unwrap();
        assert_eq!((far.shift, far.push, far.edge), (0., Some(50.), 54.));
        assert_eq!(FoldSlide::new(true, 9, 4, 4, 50, 0.), None);
    }

    #[test]
    fn navigation_highlight_fades_only_for_current_selection_and_version() {
        use super::{NAVIGATION_HIGHLIGHT, NavigationHighlight};
        use std::time::Instant;

        let started = Instant::now();
        let target = NavigationHighlight { selection: 8..8, range: 8..14, version: 7, started, require_focus: true };
        assert_eq!(target.opacity(8..8, 7, started), Some(1.));
        assert_eq!(target.opacity(8..8, 7, started + NAVIGATION_HIGHLIGHT / 2), Some(0.5625));
        assert_eq!(target.opacity(8..8, 7, started + NAVIGATION_HIGHLIGHT), None);
        assert_eq!(target.opacity(8..14, 7, started), None);
        assert_eq!(target.opacity(8..8, 8, started), None);
        let search = NavigationHighlight { selection: 8..14, ..target };
        assert_eq!(search.opacity(8..14, 7, started), Some(1.));
    }

    #[test]
    fn find_step_wraps_only_when_the_direction_has_no_more_matches() {
        let matches = [1..3, 4..4, 6..9];
        assert_eq!(super::next_match(&matches, &(1..3), true), Some((4..4, false)));
        assert_eq!(super::next_match(&matches, &(4..4), true), Some((6..9, false)));
        assert_eq!(super::next_match(&matches, &(6..9), true), Some((1..3, true)));
        assert_eq!(super::next_match(&matches, &(1..3), false), Some((6..9, true)));
        assert_eq!(super::next_match(&matches, &(6..9), false), Some((4..4, false)));
        assert!(super::next_match(&[], &(0..0), false).is_none());
    }

    #[test]
    fn diagnostic_marker_does_not_steal_scrollbar_thumb() {
        use gpui::{Bounds, point, size};
        let rect = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let markers = [(rect(2., 10., 4., 3.), 20..24), (rect(2., 22., 4., 3.), 42..46)];
        let scrollbar = Some(super::Scrollbar { track: rect(0., 0., 12., 100.), thumb: rect(3., 0., 6., 15.), max_scroll: px(200.) });
        assert_eq!(super::diagnostic_marker_at(&markers, scrollbar, point(px(4.), px(11.))), None);
        assert_eq!(super::diagnostic_marker_at(&markers, scrollbar, point(px(4.), px(23.))), Some(42..46));
        assert_eq!(super::diagnostic_marker_at(&markers, scrollbar, point(px(9.), px(23.))), None);
    }

    #[test]
    fn completion_filters_from_edit_range_start() {
        // `class="text-sm font-|`: the word at the cursor is empty, the server edit range starts at `font-`.
        let buffer = Buffer::from_text("a\nclass=\"text-sm font-");
        let head = buffer.len_chars();
        let start = head - "font-".len();
        assert_eq!(item_prefix(&buffer, start, head).as_deref(), Some("font-"));
        assert_eq!(item_prefix(&buffer, head, head).as_deref(), Some(""));
        assert_eq!(item_prefix(&buffer, head, start), None); // cursor before the range start
        assert_eq!(item_prefix(&buffer, 0, head), None); // another line
    }

    /// Scope per char; spans split at a block edge must still cover the same chars.
    fn scope_per_char(spans: &[(Range<usize>, &'static str)], len: usize) -> Vec<Option<&'static str>> {
        let mut scopes = vec![None; len];
        for (r, scope) in spans {
            scopes[r.start.min(len)..r.end.min(len)].fill(Some(*scope));
        }
        scopes
    }

    #[test]
    fn span_blocks_color_every_char_like_one_query() {
        // Block comments, strings, and fenced code that cross the block edges (every 64 lines).
        let rust: String = (0..40).map(|i| format!("fn f{i}() {{\n    /* a\n    b */ let s = \"x\ny\";\n    g({i});\n}}\n")).collect();
        let md: String = (0..30).map(|i| format!("# T{i}\n\n*a* `b`\n\n```rust\nfn f() {{\n    let s = \"x\";\n}}\n```\n")).collect();
        let js: String = (0..40).map(|i| format!("/**\n * @param {{number}} a{i}\n */\nfunction f{i}(a) {{ return /a+/.test(`x${{a}}\ny`); }}\n")).collect();
        for (name, text) in [("a.rs", rust), ("a.md", md), ("a.js", js)] {
            let editor = Editor::new(Buffer::from_text(&text), Some(name.into()));
            let len = editor.buffer().len_chars();
            let whole = editor.highlights(0..len);
            assert!(!whole.is_empty(), "{name}");
            let mut cache = SpanCache::default();
            let lines: Vec<usize> = (0..editor.buffer().len_lines()).collect();
            let all = cache.get(&editor, &lines, TEXT_SPANS);
            assert!(all.is_sorted_by_key(|(r, _)| r.start), "{name}");
            assert_eq!(scope_per_char(&all, len), scope_per_char(&whole, len), "{name}");
            // A window further down (the minimap, or after scrolling): same colors for its blocks, and
            // asking again inside the same blocks returns the joined list as is.
            let part = cache.get(&editor, &[70, 71, 130], MINIMAP_SPANS);
            let (from, to) = (editor.buffer().line_start(64), editor.buffer().line_start(192));
            assert_eq!(scope_per_char(&part, len)[from..to], scope_per_char(&whole, len)[from..to], "{name}");
            assert!(part.iter().all(|(r, _)| r.end > from && r.start < to), "{name}");
            assert!(Rc::ptr_eq(&part, &cache.get(&editor, &[100, 190], MINIMAP_SPANS)), "{name}");
        }
    }

    #[test]
    fn span_blocks_follow_edits_and_drop_what_left_the_screen() {
        let text: String = (0..SPAN_BLOCK * (SPAN_BLOCKS_KEPT + 8)).map(|i| format!("let a{i} = {i};\n")).collect();
        let mut editor = Editor::new(Buffer::from_text(&text), Some("a.rs".into()));
        let mut cache = SpanCache::default();
        for block in 0..SPAN_BLOCKS_KEPT + 4 {
            cache.get(&editor, &[block * SPAN_BLOCK], TEXT_SPANS);
        }
        assert!(cache.blocks.len() <= SPAN_BLOCKS_KEPT);
        let before = cache.get(&editor, &[0], TEXT_SPANS);
        editor.insert("// ");
        let after = cache.get(&editor, &[0], TEXT_SPANS);
        assert_ne!(before, after);
        assert_eq!(scope_per_char(&after, 40), scope_per_char(&editor.highlights(0..editor.buffer().line_start(SPAN_BLOCK)), 40));
    }

    #[test]
    fn sticky_headers_nest_and_get_pushed_up() {
        use editor::{FoldKind, FoldRegion};
        let r = |start, end, kind| FoldRegion { start, end, kind };
        let regions = [r(0, 10, FoldKind::Other), r(1, 3, FoldKind::Comment), r(2, 5, FoldKind::Other), r(12, 14, FoldKind::Other)];
        let at = |top: f32| super::sticky_headers(&regions, 5, top, |row| row, |line| (line + 1) as f32);
        assert_eq!(at(3.), vec![(0, 0.), (2, 1.)], "comments skipped");
        assert_eq!(at(4.5), vec![(0, 0.), (2, 0.5)], "last line of the region passed: header pushed up");
        assert_eq!(at(5.2), vec![(0, 0.)]);
        assert_eq!(at(0.), vec![], "header still visible");
    }

    #[test]
    fn squiggle_key_survives_range_shift_but_not_new_message() {
        use super::{Diagnostic, Severity, squiggle_key};
        let d = |start: usize, message: &str| Diagnostic {
            range: start..start + 3,
            severity: Severity::Error,
            message: message.into(),
            unnecessary: false,
            deprecated: false,
        };
        assert_eq!(squiggle_key(&d(4, "unused")), squiggle_key(&d(40, "unused")), "shifted by typing: not redrawn");
        assert_ne!(squiggle_key(&d(4, "unused")), squiggle_key(&d(4, "type mismatch")));
        let warning = Diagnostic { severity: Severity::Warning, ..d(4, "unused") };
        assert_ne!(squiggle_key(&d(4, "unused")), squiggle_key(&warning));
    }

    #[test]
    fn bracket_colors_skip_transparent_and_cycle() {
        let dark = Colors::new(&theme::Theme::default_dark());
        assert_eq!(dark.bracket_levels.1, 3, "foreground4..6 transparent, like the VS Code default");
        assert_eq!(dark.bracket(Some(3)), dark.bracket(Some(0)), "the fourth level repeats the first color");
        let dracula = Colors::new(&theme::Theme::named("Dracula Dark+").unwrap());
        assert_eq!(dracula.bracket_levels.1, 6);
        assert_eq!(dracula.bracket(Some(1)), Some(gpui::rgba(0xff79c6ff).into()));
        assert_eq!(dracula.bracket(None), Some(gpui::rgba(0xff5555ff).into()), "unpaired");
    }

    #[test]
    fn completion_edits_at_every_cursor() {
        // Primary cursor at `fo|_x`, other cursors at `fo|_x` and `ba|`.
        let buffer = Buffer::from_text("fo_x\nfo_x\nba");
        let edits = |tail| completion_edits(&buffer, &[2..2, 7..7, 12..12], 0..2, tail, "foo");
        let ranges = |tail| edits(tail).into_iter().map(|(r, _)| r).collect::<Vec<_>>();
        assert_eq!(ranges(0), [0..2, 5..7, 12..12], "insert mode: same prefix overwritten, different one inserted");
        assert_eq!(ranges(2), [0..4, 5..9, 12..12], "replace mode: the tail `_x` is overwritten too");
        assert_eq!(edits(0)[0].1, "foo");
        assert!(completion_changes_text(&buffer, 0..2, "foo"), "`fo` → `foo` changes the text");
        assert!(!completion_changes_text(&buffer, 10..12, "ba"), "word already complete: Enter becomes a new line in smart mode");
    }

    #[test]
    fn inspect_rows_explain_theme_rules() {
        let theme = theme::Theme::named("Dracula Dark+").unwrap();
        let rows = inspect_rows(&theme, "Shell", Some("source.shell variable.other.property"), None);
        let get = |rows: &[Option<(&str, String)>], label: &str| rows.iter().flatten().filter(|(l, _)| *l == label).map(|(_, v)| v.clone()).collect::<Vec<_>>();
        assert_eq!(get(&rows, "language"), ["Shell"]);
        assert_eq!(get(&rows, "foreground"), ["#BD93F9", "source.shell variable.other
{ \"foreground\": \"#BD93F9\" }"]);
        assert_eq!(get(&rows, "textmate scopes"), ["variable.other.property
source.shell"], "innermost on top");
        assert_eq!(get(&rows, "semantic token"), ["No semantic token"]);
        assert_eq!(get(&rows, "fontStyle"), ["No theme selector"]);

        // The semantic token color overrides, its italic adds to the tree-sitter style.
        let token = SemanticToken { range: 0..1, scope: Some("variable.parameter"), mutable: true };
        let rows = inspect_rows(&theme, "Rust", Some("source.rust variable.other.property"), Some(&token));
        assert_eq!(get(&rows, "foreground")[0], "#FFB86C");
        assert_eq!(get(&rows, "font style"), ["italic"]);
        assert_eq!(get(&rows, "semantic token"), ["variable.parameter (mutable)"]);
    }

    #[test]
    fn rows_interleave_code_lens_with_folds() {
        // Lines 2..=4 folded under header 1; lenses on lines 0, 3 (hidden), and 5.
        let rows = Rows::new(DisplayMap { folds: FoldMap::new(vec![(1, 4)]), wraps: Rc::default() }, vec![5, 0, 3, 5], &[], 7);
        assert_eq!(rows.extra, [(0, Extra::Lens), (5, Extra::Lens)], "lenses on hidden lines dropped, duplicates merged");
        assert_eq!(rows.row_count(), 6);
        let all: Vec<(usize, usize, bool)> = (0..6).map(|r| rows.row_to_line(r)).map(|(l, k, e)| (l, k, e.is_some())).collect();
        assert_eq!(all, [(0, 0, true), (0, 0, false), (1, 0, false), (5, 0, true), (5, 0, false), (6, 0, false)]);
        for (row, (line, _, lens)) in all.iter().enumerate() {
            if !lens {
                assert_eq!(rows.line_to_row(*line), row);
            }
        }
        assert_eq!(rows.line_to_row(3), 2, "hidden line → header row");
    }

    #[test]
    fn rows_place_diff_zones_above_lines_and_after_the_end() {
        // Two zone rows above line 1, a lens on line 1, one zone row after the last line.
        let rows = Rows::new(DisplayMap::default(), vec![1], &[(1, 2), (3, 1)], 3);
        assert_eq!(rows.row_count(), 3 + 3 + 1);
        let all: Vec<(usize, usize, Option<Extra>)> = (0..rows.row_count()).map(|r| rows.row_to_line(r)).collect();
        use Extra::*;
        assert_eq!(all, [(0, 0, None), (1, 0, Some(Zone(0, 0))), (1, 0, Some(Zone(0, 1))), (1, 0, Some(Lens)), (1, 0, None), (2, 0, None), (2, 0, Some(Zone(1, 0)))]);
        assert_eq!((rows.line_to_row(1), rows.line_to_row(2)), (4, 5));
    }

    #[test]
    fn rows_interleave_code_lens_with_wrapped_lines() {
        // Line 1 wrapped into three rows, lenses above lines 1 and 2.
        let wraps = WrapMap::new([(1, vec![Break { col: 4, indent: 0 }, Break { col: 8, indent: 0 }])]);
        let rows = Rows::new(DisplayMap { folds: FoldMap::default(), wraps: Rc::new(wraps) }, vec![1, 2], &[], 3);
        assert_eq!(rows.row_count(), 3 + 2 + 2);
        let all: Vec<(usize, usize, bool)> = (0..rows.row_count()).map(|r| rows.row_to_line(r)).map(|(l, k, e)| (l, k, e.is_some())).collect();
        assert_eq!(all, [(0, 0, false), (1, 0, true), (1, 0, false), (1, 1, false), (1, 2, false), (2, 0, true), (2, 0, false)]);
        let buffer = Buffer::from_text("a
0123456789
b");
        assert_eq!(rows.offset_row(&buffer, 2 + 5, false), 3, "column 5 on the second row of line 1");
        assert_eq!(rows.offset_row(&buffer, 2 + 4, true), 2, "upstream break point: end of the first row");
        assert_eq!(rows.offset_row(&buffer, 2 + 4, false), 3);
    }

    #[test]
    fn marker_skip_never_hides_a_later_pixel() {
        // The marker of row r is at floor(h * r / rows); all rows before the jump result must fall on
        // the same pixel or higher, and the jump moves forward.
        for (h, rows) in [(500., 100_000), (733.5, 56_520), (400., 37), (300., 1)] {
            let y_of = |r: usize| (h * r as f32 / rows as f32).floor();
            for r in (0..rows).step_by((rows / 97).max(1)) {
                let y = y_of(r);
                let next = next_marker_row(px(y), px(h), rows);
                assert!(next == 0 || y_of(next - 1) <= y, "h={h} rows={rows} r={r}");
                assert!(next >= r, "doesn't go backward");
            }
        }
    }

    #[test]
    fn minimap_scrolls_proportionally() {
        assert_eq!(minimap_scroll(50, 100., 10.), (0., 1.), "document fits: minimap stays still");
        let (first, k) = minimap_scroll(1001, 101., 0.);
        assert_eq!((first, k), (0., 0.1));
        // Full scroll: the last minimap line = the last document line.
        let (first, _) = minimap_scroll(1001, 101., 1000.);
        assert!((first + 100. - 1000.).abs() < 1e-3);
    }

    #[test]
    fn scrollbar_thumb_tracks_scroll() {
        assert_eq!(scrollbar_thumb(100., 50., 40., 0.), None, "all lines fit");
        let (top, height) = scrollbar_thumb(100., 1000., 990., 0.).unwrap();
        assert_eq!((top, height), (0., MIN_THUMB), "thumb no smaller than the minimum");
        let (top, _) = scrollbar_thumb(100., 1000., 990., 990.).unwrap();
        assert_eq!(top, 100. - MIN_THUMB, "maximum scroll → thumb at the bottom of the track");
        let (_, height) = scrollbar_thumb(400., 500., 490., 0.).unwrap();
        assert!((height - 400. * 400. / 890.).abs() < 0.01, "height proportional to viewport / content");
        let (lh, vp) = (px(10.), px(100.));
        assert_eq!(max_scroll(lh, 50, vp, true), px(490.), "the last line may be at the very top");
        assert_eq!(max_scroll(lh, 50, vp, false), px(400.), "stops when the last line is at the bottom");
        assert_eq!(max_scroll(lh, 5, vp, false), px(0.));
    }

    #[test]
    fn tabs_expand_to_tab_stops() {
        let d = DisplayLine::new("a\tb", 4);
        assert_eq!(d.text, "a   b");
        assert_eq!(d.col_to_byte(2), 4);
        assert_eq!(d.byte_to_col(4), 2);
        assert_eq!(d.byte_to_col(2), 2, "a click in the middle of a tab goes to the character after it");
        assert_eq!(d.col_to_byte(99), 5);
    }

    #[test]
    fn inlays_are_inserted_between_columns() {
        // `let x = f(1);` with a type hint after `x` and a parameter name before `1`.
        let (d, hints) = DisplayLine::with_inlays("let x = f(1);", 4, &[(5, ": i32", true), (10, "a: ", false), (13, " // ok", true)]);
        assert_eq!(d.text, "let x: i32 = f(a: 1); // ok");
        assert_eq!(hints, vec![5..10, 15..18, 21..27]);
        assert_eq!(d.col_to_byte(5), 5, "cursor after `x` shown before the type hint");
        assert_eq!(d.col_to_byte(6), 11);
        assert_eq!(d.col_to_byte(10), 18, "cursor before `1` shown after the parameter hint");
        assert_eq!(d.col_to_byte(13), 21, "hint at the end of the line");
        assert_eq!(DisplayLine::with_inlays("a\tb", 4, &[]).0.text, DisplayLine::new("a\tb", 4).text);
    }

    #[test]
    fn line_pieces_alternate_text_and_inlays() {
        let (a, b) = (px(14.), px(11.));
        assert_eq!(line_pieces(10, &[2..4, 4..6], a, b), [(0..2, a), (2..4, b), (4..6, b), (6..10, a)]);
        assert_eq!(line_pieces(3, &[3..5], a, b), [(0..3, a), (3..5, b)], "inlay at the end of the line");
        assert_eq!(line_pieces(0, &[], a, b), [(0..0, a)]);
        let run = |len: usize| TextRun { len, font: font("x"), color: gpui::black(), background_color: None, underline: None, strikethrough: None };
        let lens: Vec<usize> = slice_runs(&[run(4), run(6)], &(2..7)).iter().map(|r| r.len).collect();
        assert_eq!(lens, [2, 3]);
    }

    #[test]
    fn restyle_each_matches_one_by_one() {
        let run = |len: usize| TextRun { len, font: font("x"), color: gpui::black(), background_color: None, underline: None, strikethrough: None };
        let colors = [gpui::white(), gpui::red(), gpui::blue()];
        // Unsorted ranges, including empty ones and ones crossing run boundaries.
        let edits = vec![(8..9, 1), (2..5, 0), (5..5, 2), (9..12, 2)];
        let mut once = vec![run(4), run(6), run(3)];
        super::restyle_each(&mut once, edits.clone(), |r, &c| r.color = colors[c]);
        let mut slow = vec![run(4), run(6), run(3)];
        for (range, c) in edits {
            restyle(&mut slow, range, |r| r.color = colors[c]);
        }
        let shape = |runs: &[TextRun]| runs.iter().map(|r| (r.len, r.color)).collect::<Vec<_>>();
        // Same result after merging adjacent runs of the same color (the splitting may differ).
        let merged = |runs: &[TextRun]| {
            let mut out: Vec<(usize, gpui::Hsla)> = Vec::new();
            for (len, color) in shape(runs) {
                match out.last_mut() {
                    Some((l, c)) if *c == color => *l += len,
                    _ => out.push((len, color)),
                }
            }
            out
        };
        assert_eq!(merged(&once), merged(&slow));
        assert_eq!(once.iter().map(|r| r.len).sum::<usize>(), 13);
    }

    #[test]
    fn restyle_splits_runs() {
        let run = |len: usize| TextRun { len, font: font("x"), color: gpui::black(), background_color: None, underline: None, strikethrough: None };
        let mut runs = vec![run(4), run(6)];
        restyle(&mut runs, 2..7, |r| r.color = gpui::white());
        let lens: Vec<(usize, bool)> = runs.iter().map(|r| (r.len, r.color == gpui::white())).collect();
        assert_eq!(lens, [(2, false), (2, true), (3, true), (3, false)]);
        restyle(&mut runs, 5..5, |r| r.color = gpui::red());
        assert_eq!(runs.len(), 4, "empty ranges don't split");
    }

    #[test]
    fn inlays_follow_edits() {
        // Typing before a hint: shifted. An insertion exactly at the hint position: type hints are pushed along,
        // parameter hints stay. Hints inside replaced text disappear.
        let (old, new) = (2..2, 2..5);
        assert_eq!(shift_offset(1, true, &old, &new), Some(1));
        assert_eq!(shift_offset(2, true, &old, &new), Some(5));
        assert_eq!(shift_offset(2, false, &old, &new), Some(2));
        assert_eq!(shift_offset(9, false, &old, &new), Some(12));
        let (old, new) = (2..6, 2..3);
        assert_eq!(shift_offset(4, true, &old, &new), None);
        assert_eq!(shift_offset(2, true, &old, &new), Some(2));
        assert_eq!(shift_offset(6, true, &old, &new), Some(3));
    }
}
