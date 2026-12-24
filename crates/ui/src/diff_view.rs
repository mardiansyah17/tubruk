//! Side-by-side diff tab (before ↔ after): file changes from Claude Code, and language server
//! refactor previews (rename, code action) that may touch many files. One list of
//! virtual rows; each row holds the left and right side, so both are always aligned and
//! scroll together.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

use editor::{Buffer, Editor};
use git::DiffRow;
use gpui::{
    App, Context, Div, Entity, Pixels, EventEmitter, FocusHandle, Focusable, FontStyle, FontWeight, HighlightStyle, Hsla, Render, SharedString, StyledText,
    Subscription, UniformListScrollHandle, WeakEntity, Window, combine_highlights, div, prelude::*, px, rgba, uniform_list,
};
use settings::Settings;
use theme::Theme;

use crate::agent_view::AgentView;
use crate::editor_view::{DiffDecor, DisplayLine, EditorView, ZoneLine};

/// Ask the workspace to close this diff tab (the edit permission it shows has been answered).
pub(crate) struct CloseDiff;

impl EventEmitter<CloseDiff> for DiffView {}

/// An action button (`with_actions`, e.g. Apply/Discard of a refactor preview) was pressed: `true` = the main
/// button.
pub(crate) struct DiffDecision(pub(crate) bool);

impl EventEmitter<DiffDecision> for DiffView {}

/// Double click on a new-side line (or the Open File button): open the working file at that line.
pub(crate) struct OpenLocation(pub(crate) PathBuf, pub(crate) usize);

impl EventEmitter<OpenLocation> for DiffView {}

/// Change block button in a working file diff: revert (`stage` = false) or stage the block that
/// contains line `line` (0-based, new side) of file `path`. `base` = the old side's content (index), the diff
/// base for a newly opened editor.
pub(crate) struct BlockAction {
    pub(crate) path: PathBuf,
    pub(crate) line: usize,
    pub(crate) stage: bool,
    pub(crate) base: String,
}

impl EventEmitter<BlockAction> for DiffView {}

/// One file in a refactor preview.
pub(crate) struct PreviewFile {
    pub(crate) path: PathBuf,
    pub(crate) before: String,
    pub(crate) after: String,
    /// Description of the file operation (e.g. "renamed from a.rs", "new file").
    pub(crate) note: Option<String>,
}

/// Unchanged context lines still shown around changes in a refactor preview.
const PREVIEW_CONTEXT: usize = 3;

/// One diff side: display-ready lines (tabs already turned into spaces) with syntax scope segments
/// and change highlights per line, in display text bytes.
struct Side {
    lines: Vec<DisplayLine>,
    spans: Vec<Vec<(Range<usize>, &'static str)>>,
}

impl Side {
    /// `colors: false` leaves `spans` empty (no parse): for a side that is drawn by an editor instead.
    fn new(text: &str, path: &Path, tab_size: usize, colors: bool) -> Self {
        let editor = Editor::new(Buffer::from_text(text), colors.then(|| path.to_path_buf()));
        let all = if colors { editor.highlights(0..editor.buffer().len_chars()) } else { Vec::new() };
        let buffer = editor.buffer();
        let mut next = 0;
        let (mut lines, mut spans) = (Vec::new(), Vec::new());
        for i in 0..buffer.len_lines() {
            let (start, end) = (buffer.line_start(i), buffer.line_start(i) + buffer.line_len(i));
            let display = DisplayLine::new(&buffer.line(i), tab_size);
            while all.get(next).is_some_and(|(r, _)| r.end <= start) {
                next += 1;
            }
            let line_spans = all[next..]
                .iter()
                .take_while(|(r, _)| r.start < end)
                .map(|(r, scope)| (display.col_to_byte(r.start.max(start) - start)..display.col_to_byte(r.end.min(end) - start), *scope))
                .filter(|(r, _)| !r.is_empty())
                .collect();
            lines.push(display);
            spans.push(line_spans);
        }
        Self { lines, spans }
    }

    /// Original line byte range → display text bytes.
    fn to_display(&self, line: usize, raw: &str, marks: &[Range<usize>]) -> Vec<Range<usize>> {
        let Some(display) = self.lines.get(line) else { return Vec::new() };
        let col = |b: usize| raw.get(..b).map_or(0, |s| s.chars().count());
        marks.iter().map(|r| display.col_to_byte(col(r.start))..display.col_to_byte(col(r.end))).collect()
    }
}

type Marks = Vec<Range<usize>>;

/// Diff of one file.
struct FileDiff {
    path: PathBuf,
    note: Option<String>,
    rows: Vec<DiffRow>,
    /// Per-character highlights of each line, already in display text bytes (old, new).
    marks: Vec<(Marks, Marks)>,
    old: Side,
    new: Side,
    stats: (usize, usize),
    /// New side content.
    after: String,
}

impl FileDiff {
    fn new(path: PathBuf, before: &str, after: &str, note: Option<String>, tab_size: usize) -> Self {
        Self::build(path, before, after, note, tab_size, None, true)
    }

    /// `old`: the old side of a previous diff with the same `before` (parsing and coloring a whole file per
    /// keystroke in the new side is the expensive part). `new_colors`: see [`Side::new`].
    fn build(path: PathBuf, before: &str, after: &str, note: Option<String>, tab_size: usize, old: Option<Side>, new_colors: bool) -> Self {
        let rows = git::side_by_side(before, after);
        let (old, new) = (old.unwrap_or_else(|| Side::new(before, &path, tab_size, true)), Side::new(after, &path, tab_size, new_colors));
        let (old_raw, new_raw): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
        let raw = |lines: &[&str], i: usize| lines.get(i).copied().unwrap_or_default().to_string();
        let marks = rows
            .iter()
            .map(|r| {
                let o = r.old.map_or_else(Vec::new, |i| old.to_display(i, &raw(&old_raw, i), &r.old_marks));
                let n = r.new.map_or_else(Vec::new, |i| new.to_display(i, &raw(&new_raw, i), &r.new_marks));
                (o, n)
            })
            .collect();
        let changed = |f: fn(&DiffRow) -> bool| rows.iter().filter(|r| r.changed && f(r)).count();
        let stats = (changed(|r| r.new.is_some()), changed(|r| r.old.is_some()));
        Self { path, note, rows, marks, old, new, stats, after: after.to_string() }
    }
}

/// Display row.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Line {
    /// Title of the n-th file (only in refactor previews).
    File(usize),
    /// Diff line (file, line index).
    Row(usize, usize),
    /// Inline mode: old side / new side of a changed diff line.
    Old(usize, usize),
    New(usize, usize),
    /// Unchanged lines hidden between two changes.
    Gap,
}

/// Preview rows: a title per file, then the changed lines plus `context` lines around them.
fn preview_lines(files: &[Vec<bool>], context: usize) -> Vec<Line> {
    let mut out = Vec::new();
    for (f, changed) in files.iter().enumerate() {
        out.push(Line::File(f));
        let near = |i: usize| changed[i.saturating_sub(context)..(i + context + 1).min(changed.len())].iter().any(|c| *c);
        let mut hidden = false;
        for i in 0..changed.len() {
            if near(i) {
                if hidden && out.last() != Some(&Line::File(f)) {
                    out.push(Line::Gap);
                }
                hidden = false;
                out.push(Line::Row(f, i));
            } else {
                hidden = true;
            }
        }
    }
    out
}

/// Rearrange `lines` for inline mode: each run of changed lines becomes all its old lines then
/// all its new lines. `row(f, i)` = (has old line, has new line, changed).
fn inline_lines(lines: &[Line], row: impl Fn(usize, usize) -> (bool, bool, bool)) -> Vec<Line> {
    let mut out = Vec::new();
    let mut hunk: Vec<(usize, usize)> = Vec::new();
    let flush = |hunk: &mut Vec<(usize, usize)>, out: &mut Vec<Line>| {
        out.extend(hunk.iter().filter(|&&(f, i)| row(f, i).0).map(|&(f, i)| Line::Old(f, i)));
        out.extend(hunk.iter().filter(|&&(f, i)| row(f, i).1).map(|&(f, i)| Line::New(f, i)));
        hunk.clear();
    };
    for &line in lines {
        match line {
            Line::Row(f, i) if row(f, i).2 => hunk.push((f, i)),
            other => {
                flush(&mut hunk, &mut out);
                out.push(other);
            }
        }
    }
    flush(&mut hunk, &mut out);
    out
}

/// Indices of the rows where each change block starts.
fn hunk_starts(lines: &[Line], changed: impl Fn(&Line) -> bool) -> Vec<usize> {
    (0..lines.len()).filter(|&i| changed(&lines[i]) && (i == 0 || !changed(&lines[i - 1]))).collect()
}

/// Jump target from row `cursor` (`None` = never jumped yet) to the next/previous
/// change; wraps around at the ends like VS Code.
fn next_hunk(starts: &[usize], cursor: Option<usize>, forward: bool) -> Option<usize> {
    match forward {
        true => starts.iter().find(|&&s| cursor.is_none_or(|c| s > c)).or(starts.first()).copied(),
        false => starts.iter().rev().find(|&&s| cursor.is_some_and(|c| s < c)).or(starts.last()).copied(),
    }
}

/// Filler rows for one side of a side-by-side diff: each run of diff lines with no line on this side
/// becomes (this side's next line, row count); after the last line = its line count.
fn pad_zones(rows: &[DiffRow], side: impl Fn(&DiffRow) -> Option<usize>) -> Vec<(usize, usize)> {
    let (mut zones, mut pending, mut count) = (Vec::new(), 0, 0);
    for row in rows {
        match side(row) {
            None => pending += 1,
            Some(n) => {
                if pending > 0 {
                    zones.push((n, pending));
                }
                (pending, count) = (0, n + 1);
            }
        }
    }
    if pending > 0 {
        zones.push((count, pending));
    }
    zones
}

/// Changed lines on this side, and their character highlights in char columns (`text` = the side's content).
fn changed_lines(rows: &[DiffRow], text: &str, side: impl Fn(&DiffRow) -> (Option<usize>, &[Range<usize>])) -> (Vec<usize>, Vec<(usize, Range<usize>)>) {
    let raw: Vec<&str> = text.lines().collect();
    let (mut lines, mut marks) = (Vec::new(), Vec::new());
    for row in rows.iter().filter(|r| r.changed) {
        let (Some(n), ranges) = side(row) else { continue };
        lines.push(n);
        let line = raw.get(n).copied().unwrap_or_default();
        let col = |b: usize| line.get(..b).map_or(0, |s| s.chars().count());
        marks.extend(ranges.iter().map(|r| (n, col(r.start)..col(r.end))));
    }
    (lines, marks)
}

/// Decorations of the left (old side) and right (new side) editors of a side-by-side diff: filler rows
/// so paired lines line up, plus one filler at the end of the shorter
/// side (the empty line after the last `\n` exists on only one side).
fn side_by_side_decor(rows: &[DiffRow], before: &str, after: &str) -> (DiffDecor, DiffDecor) {
    let mut zones = [pad_zones(rows, |r| r.old), pad_zones(rows, |r| r.new)];
    let lines = [before.split('\n').count(), after.split('\n').count()];
    let total = |i: usize, zones: &[Vec<(usize, usize)>; 2]| lines[i] + zones[i].iter().map(|z| z.1).sum::<usize>();
    let (a, b) = (total(0, &zones), total(1, &zones));
    let (short, n) = if a < b { (0, b - a) } else { (1, a - b) };
    if n > 0 {
        match zones[short].last_mut() {
            Some(z) if z.0 == lines[short] => z.1 += n,
            _ => zones[short].push((lines[short], n)),
        }
    }
    let [old_zones, new_zones] = zones.map(|z| z.into_iter().map(|(l, n)| (l, vec![None; n])).collect::<Vec<_>>());
    let (old_lines, old_marks) = changed_lines(rows, before, |r| (r.old, &r.old_marks));
    let (new_lines, new_marks) = changed_lines(rows, after, |r| (r.new, &r.new_marks));
    (
        DiffDecor { zones: old_zones, lines: old_lines, marks: old_marks, removed: true },
        DiffDecor { zones: new_zones, lines: new_lines, marks: new_marks, removed: false },
    )
}

/// New-side editor zones in inline mode: the old lines of each change block, above the first new
/// line of that block (or the next line, if the block only deletes).
fn inline_zones(file: &FileDiff) -> Vec<(usize, Vec<Option<ZoneLine>>)> {
    let rows = &file.rows;
    let count = rows.iter().filter_map(|r| r.new).count();
    let mut zones = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        if !rows[i].changed {
            i += 1;
            continue;
        }
        let end = (i..rows.len()).find(|&j| !rows[j].changed).unwrap_or(rows.len());
        let old: Vec<Option<ZoneLine>> = (i..end)
            .filter_map(|j| {
                let o = rows[j].old?;
                let line = file.old.lines.get(o)?;
                Some(Some(ZoneLine { text: line.text().to_string(), spans: file.old.spans[o].clone(), marks: file.marks[j].0.clone() }))
            })
            .collect();
        if !old.is_empty() {
            zones.push((rows[i..].iter().find_map(|r| r.new).unwrap_or(count), old));
        }
        i = end;
    }
    zones
}

/// Editable working file diff editors: old side (read-only) and new side (the file's document).
struct Editors {
    left: Entity<EditorView>,
    right: Entity<EditorView>,
    /// Last vertical scroll synchronized to both sides.
    scroll: Pixels,
    _observe: [Subscription; 2],
}

pub(crate) struct DiffView {
    /// Editors for both sides when the working file diff is editable (`attach`); `None` = row list.
    editors: Option<Editors>,
    /// Marker of what opened this tab (e.g. a Claude tool id), so it's only opened once.
    pub(crate) key: String,
    /// Right side label ("Claude's changes", "Proposed changes"), or the refactor preview title.
    label: SharedString,
    files: Vec<FileDiff>,
    lines: Vec<Line>,
    /// The inline version of `lines`, and the displayed mode (`diffEditor.renderSideBySide`).
    inline: Vec<Line>,
    side_by_side: bool,
    /// Start of the change block last targeted by Next/Previous Change.
    cursor: Option<usize>,
    /// The working file shown on the new side (double click opens it at that line).
    open_path: Option<PathBuf>,
    /// Old side content of a single-file diff (the base for `BlockAction`).
    before: String,
    tab_size: usize,
    /// `EditorView::diff_key` of the open document last followed (see `follow`).
    synced: Option<(u64, u64)>,
    /// Refactor preview: titles per file and only the lines around changes.
    preview: bool,
    /// Button labels (cancel, main) that send `DiffDecision`.
    actions: Option<(&'static str, &'static str)>,
    /// Left side description after the path ("original", snapshot time).
    old_label: SharedString,
    /// Project folder, for relative paths in preview file titles.
    root: Option<PathBuf>,
    stats: (usize, usize),
    theme: Theme,
    /// Style per TextMate scope, filled when a scope is first displayed (see `token`).
    tokens: RefCell<HashMap<&'static str, HighlightStyle>>,
    mono: SharedString,
    font_size: f32,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// The chat owning an edit still waiting for permission; `None` if nothing needs answering.
    owner: Option<WeakEntity<AgentView>>,
    _watch: Option<Subscription>,
}

impl DiffView {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        key: String,
        path: PathBuf,
        before: &str,
        after: &str,
        label: &str,
        settings: &Settings,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Self {
        let file = FileDiff::new(path, before, after, None, settings.tab_size);
        let lines = (0..file.rows.len()).map(|i| Line::Row(0, i)).collect();
        let mut this = Self::build(key, label, vec![file], lines, false, None, settings, theme, cx);
        this.before = before.to_string();
        this
    }

    /// The working file diff follows the document open in the editor (called by the workspace every
    /// render): `key` = `EditorView::diff_key`, `before` = the editor's diff base (index), `after` =
    /// the document content, possibly unsaved. Only recomputed if `key` changes.
    pub(crate) fn follow(&mut self, key: (u64, u64), before: &str, after: &str, cx: &mut Context<Self>) {
        if self.synced == Some(key) || self.preview {
            return;
        }
        self.synced = Some(key);
        if before == self.before && self.files.first().is_some_and(|f| f.after == after) {
            return;
        }
        let path = self.path().to_path_buf();
        // `self.before` is the text `files[0].old` was built from.
        let old = self.files.pop().filter(|_| before == self.before).map(|f| f.old);
        self.before = before.to_string();
        // With editors attached the new side is drawn by its editor: its own colors are never shown.
        self.files = vec![FileDiff::build(path, before, after, None, self.tab_size, old, self.editors.is_none())];
        self.lines = (0..self.files[0].rows.len()).map(|i| Line::Row(0, i)).collect();
        self.relayout();
        self.cursor = self.cursor.filter(|&c| c < self.visible().len());
        self.decorate(cx);
        cx.notify();
    }

    /// Make this working file diff editable: `right` = the working file's document editor (created by the
    /// workspace, may share the document with other tabs), the old side becomes a read-only editor.
    // ponytail: the row position of block buttons and Next/Previous Change = diff line index × line
    // height, so both editors are forced to have no word wrap/folds/code lens; if those are needed,
    // take row positions from the right editor's `Rows`.
    pub(crate) fn attach(&mut self, right: Entity<EditorView>, settings: &Settings, theme: &Theme, cx: &mut Context<Self>) {
        let editor = Editor::new(Buffer::from_text(&self.before), Some(self.path().to_path_buf()));
        let left = cx.new(|cx| {
            let mut view = EditorView::new(editor, settings, theme, cx);
            view.set_diff_side(true);
            view
        });
        right.update(cx, |v, _| v.set_diff_side(false));
        let observe = [&left, &right].map(|e| cx.observe(e, |this, e, cx| this.sync_scroll(&e, cx)));
        self.editors = Some(Editors { left, right, scroll: px(0.), _observe: observe });
        self.decorate(cx);
    }

    /// The working file's document editor in this tab (if editable).
    pub(crate) fn editor(&self) -> Option<Entity<EditorView>> {
        self.editors.as_ref().map(|e| e.right.clone())
    }

    /// One side scrolled: the other side follows to the same position (both rows are aligned).
    fn sync_scroll(&mut self, source: &Entity<EditorView>, cx: &mut Context<Self>) {
        let Some(e) = &mut self.editors else { return };
        let y = source.read(cx).scroll_y();
        if y != e.scroll {
            e.scroll = y;
            let other = if *source == e.left { e.right.clone() } else { e.left.clone() };
            other.update(cx, |v, cx| v.set_scroll_y(y, cx));
        }
        cx.notify();
    }

    /// Update the old side content and both editors' decorations from the current diff.
    fn decorate(&mut self, cx: &mut Context<Self>) {
        let (Some(e), Some(file)) = (&self.editors, self.files.first()) else { return };
        let (left, right) = (e.left.clone(), e.right.clone());
        let (old, mut new) = side_by_side_decor(&file.rows, &self.before, &file.after);
        if !self.side_by_side {
            new.zones = inline_zones(file);
        }
        let before = self.before.clone();
        left.update(cx, |v, cx| {
            if v.editor.text() != before {
                v.editor.reload(&before);
            }
            v.set_diff_decor(old, cx);
        });
        right.update(cx, |v, cx| v.set_diff_decor(new, cx));
    }

    /// Recompute the inline view and statistics from `files` and `lines`.
    fn relayout(&mut self) {
        let files = &self.files;
        self.inline = inline_lines(&self.lines, |f, i| {
            let r = &files[f].rows[i];
            (r.old.is_some(), r.new.is_some(), r.changed)
        });
        self.stats = files.iter().fold((0, 0), |(a, r), f| (a + f.stats.0, r + f.stats.1));
    }

    /// Display row `i` is the start of a change block.
    fn starts_hunk(&self, i: usize) -> bool {
        let lines = self.visible();
        self.is_changed(&lines[i]) && (i == 0 || !self.is_changed(&lines[i - 1]))
    }

    /// Refactor preview of `files` (Apply/Discard); only lines around changes are shown.
    pub(crate) fn preview(
        key: String,
        label: &str,
        files: Vec<PreviewFile>,
        root: Option<PathBuf>,
        settings: &Settings,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::changes(key, label, files, root, settings, theme, cx).with_actions("Discard", "Apply")
    }

    /// Multi-file changes at once (stash contents, commit); only lines around changes
    /// are shown, without action buttons.
    pub(crate) fn changes(
        key: String,
        label: &str,
        files: Vec<PreviewFile>,
        root: Option<PathBuf>,
        settings: &Settings,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Self {
        let files: Vec<FileDiff> = files.into_iter().map(|f| FileDiff::new(f.path, &f.before, &f.after, f.note, settings.tab_size)).collect();
        let changed: Vec<Vec<bool>> = files.iter().map(|f| f.rows.iter().map(|r| r.changed).collect()).collect();
        let lines = preview_lines(&changed, PREVIEW_CONTEXT);
        Self::build(key, label, files, lines, true, root, settings, theme, cx)
    }

    /// Show `no`/`yes` buttons that send `DiffDecision`.
    pub(crate) fn with_actions(mut self, no: &'static str, yes: &'static str) -> Self {
        self.actions = Some((no, yes));
        self
    }

    pub(crate) fn with_old_label(mut self, label: String) -> Self {
        self.old_label = label.into();
        self
    }

    /// The new side is the content of working file `path` (not an old git version).
    pub(crate) fn with_open_path(mut self, path: PathBuf) -> Self {
        self.open_path = Some(path);
        self
    }

    /// The working file this diff follows and the last `diff_key` followed.
    pub(crate) fn following(&self) -> Option<(&Path, Option<(u64, u64)>)> {
        Some((self.open_path.as_deref()?, self.synced))
    }

    fn visible(&self) -> &[Line] {
        if self.side_by_side { &self.lines } else { &self.inline }
    }

    fn is_changed(&self, line: &Line) -> bool {
        match *line {
            Line::Row(f, i) => self.files[f].rows[i].changed,
            Line::Old(..) | Line::New(..) => true,
            Line::File(_) | Line::Gap => false,
        }
    }

    /// Next/Previous Change (Alt+F5 / Shift+Alt+F5, also Alt+F3).
    pub(crate) fn go_to_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        let starts = hunk_starts(self.visible(), |l| self.is_changed(l));
        let Some(target) = next_hunk(&starts, self.cursor, forward) else { return };
        self.cursor = Some(target);
        let line = self.new_line_at(target);
        if let Some(e) = &mut self.editors {
            // Display row = diff line index (both sides aligned), so the block is placed a bit
            // below the top edge, then the cursor goes to its new line.
            let lh = e.right.read(cx).row_height();
            let y = (lh * target as f32 - lh * 3.).max(px(0.));
            e.scroll = y;
            for v in [e.left.clone(), e.right.clone()] {
                v.update(cx, |v, cx| v.set_scroll_y(y, cx));
            }
            if let Some(line) = line {
                e.right.update(cx, |v, cx| {
                    let at = {
                        let buffer = v.editor.buffer();
                        buffer.line_start(line.min(buffer.len_lines().saturating_sub(1)))
                    };
                    v.select_range(at..at, cx);
                });
            }
        }
        self.scroll.scroll_to_item(target, gpui::ScrollStrategy::Center);
        cx.notify();
    }

    /// Toggle side-by-side ↔ inline view.
    pub(crate) fn toggle_inline(&mut self, cx: &mut Context<Self>) {
        self.side_by_side = !self.side_by_side;
        self.cursor = None;
        self.decorate(cx);
        cx.notify();
    }

    /// Display row `i` belongs to the change block last targeted by Next/Previous Change.
    fn in_current_hunk(&self, i: usize) -> bool {
        let lines = self.visible();
        self.cursor.is_some_and(|c| c <= i && lines[c..=i.min(lines.len() - 1)].iter().all(|l| self.is_changed(l)))
    }

    /// Working file line for display row `i` (new side, or the nearest new line).
    fn new_line_at(&self, i: usize) -> Option<usize> {
        match *self.visible().get(i)? {
            Line::Row(f, r) | Line::New(f, r) | Line::Old(f, r) => {
                let rows = &self.files[f].rows;
                rows[r..].iter().find_map(|row| row.new).or_else(|| rows[..r].iter().rev().find_map(|row| row.new.map(|n| n + 1)))
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        key: String,
        label: &str,
        files: Vec<FileDiff>,
        lines: Vec<Line>,
        preview: bool,
        root: Option<PathBuf>,
        settings: &Settings,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            editors: None,
            key,
            label: label.to_string().into(),
            files,
            lines,
            inline: Vec::new(),
            side_by_side: settings.diff_side_by_side,
            cursor: None,
            open_path: None,
            before: String::new(),
            tab_size: settings.tab_size,
            synced: None,
            preview,
            actions: None,
            old_label: "original".into(),
            root,
            stats: (0, 0),
            theme: theme.clone(),
            tokens: RefCell::default(),
            mono: settings.primary_font().to_string().into(),
            font_size: settings.font_size,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            owner: None,
            _watch: None,
        };
        this.relayout();
        this.set_theme(theme, cx);
        this
    }

    /// Follow edit permission `key` in `owner`: show Accept/Reject, then ask for the tab to be closed as soon as
    /// the permission is answered from anywhere (this tab, the card in the chat, or canceled by the CLI).
    pub(crate) fn watch(&mut self, owner: &Entity<AgentView>, cx: &mut Context<Self>) {
        self.owner = Some(owner.downgrade());
        self._watch = Some(cx.observe(owner, |this, owner, cx| {
            if this.owner.is_some() && !owner.read(cx).awaiting(&this.key) {
                this.owner = None;
                cx.emit(CloseDiff);
            }
        }));
    }

    fn decide(&mut self, allow: bool, cx: &mut Context<Self>) {
        if self.actions.is_some() {
            return cx.emit(DiffDecision(allow));
        }
        let Some(owner) = self.owner.as_ref().and_then(WeakEntity::upgrade) else { return };
        let key = self.key.clone();
        owner.update(cx, |c, cx| c.decide(&key, allow, false, cx));
    }

    fn button(&self, id: &'static str, label: &'static str, primary: bool, cx: &Context<Self>, allow: bool) -> impl IntoElement {
        let (bg, fg, hover) = match primary {
            true => (self.color("button.background"), self.color("button.foreground"), self.color("button.hoverBackground")),
            false => (self.color("toolbar.activeBackground"), self.color("foreground"), self.color("toolbar.hoverBackground")),
        };
        div()
            .id(id)
            .flex_none()
            .px_2()
            .py(px(2.))
            .rounded(px(4.))
            .cursor_pointer()
            .bg(bg)
            .text_color(fg)
            .hover(move |s| s.bg(hover))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| this.decide(allow, cx)))
    }

    /// The (first) displayed file, for the tab icon.
    pub(crate) fn path(&self) -> &Path {
        self.files.first().map_or(Path::new(""), |f| &f.path)
    }

    pub(crate) fn title(&self) -> SharedString {
        if self.preview {
            return self.label.clone();
        }
        let path = self.path();
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into());
        format!("{name} ↔ {}", self.label).into()
    }

    /// Syntax style for `scope`, computed from the theme when first requested.
    fn token(&self, scope: &'static str) -> HighlightStyle {
        *self.tokens.borrow_mut().entry(scope).or_insert_with(|| {
            let style = self.theme.token_style(scope);
            HighlightStyle {
                color: style.foreground.map(|c| rgba(c).into()),
                font_weight: style.bold.then_some(FontWeight::BOLD),
                font_style: style.italic.then_some(FontStyle::Italic),
                ..Default::default()
            }
        })
    }

    pub(crate) fn set_theme(&mut self, theme: &Theme, cx: &mut Context<Self>) {
        self.theme = theme.clone();
        self.tokens.get_mut().clear();
        if let Some(e) = &self.editors {
            for v in [e.left.clone(), e.right.clone()] {
                v.update(cx, |v, cx| v.set_theme(theme, cx));
            }
        }
        cx.notify();
    }

    pub(crate) fn set_settings(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        self.mono = settings.primary_font().to_string().into();
        self.font_size = settings.font_size;
        if let Some(e) = &self.editors {
            for v in [e.left.clone(), e.right.clone()] {
                v.update(cx, |v, cx| v.set_settings(settings, cx));
            }
        }
        cx.notify();
    }

    fn color(&self, key: &str) -> Hsla {
        rgba(self.theme.color(key)).into()
    }

    fn line_height(&self) -> f32 {
        (self.font_size * 1.5).round()
    }

    fn render_row(&self, i: usize) -> Div {
        let row = div().w_full().h(px(self.line_height())).flex();
        let muted = self.color("descriptionForeground");
        let (f, i) = match self.visible()[i] {
            Line::Row(f, i) if !self.side_by_side => return self.render_inline(row, f, i, None),
            Line::Old(f, i) => return self.render_inline(row, f, i, Some(false)),
            Line::New(f, i) => return self.render_inline(row, f, i, Some(true)),
            Line::Row(f, i) => (f, i),
            Line::Gap => return row.items_center().pl_3().text_color(muted).child("⋯"),
            Line::File(f) => {
                let file = &self.files[f];
                let rel = self.root.as_ref().and_then(|r| file.path.strip_prefix(r).ok()).unwrap_or(&file.path);
                let glyph = crate::icons::file_icon(rel);
                return row
                    .items_center()
                    .gap_2()
                    .px_3()
                    .font_family(".SystemUIFont")
                    .text_size(px(12.))
                    .bg(self.color("editorWidget.background"))
                    .border_t_1()
                    .border_color(self.color("editorGroup.border"))
                    .child(glyph.element(14.))
                    .child(rel.display().to_string())
                    .when_some(file.note.clone(), |d, note| d.child(div().text_color(muted).child(note)))
                    .child(div().text_color(self.color("gitDecoration.addedResourceForeground")).child(format!("+{}", file.stats.0)))
                    .child(div().text_color(self.color("gitDecoration.deletedResourceForeground")).child(format!("-{}", file.stats.1)));
            }
        };
        let file = &self.files[f];
        let r = &file.rows[i];
        let (old_marks, new_marks) = &file.marks[i];
        let removed = ("diffEditor.removedLineBackground", "diffEditor.removedTextBackground", '-');
        let inserted = ("diffEditor.insertedLineBackground", "diffEditor.insertedTextBackground", '+');
        row.child(self.render_half(file, &file.old, r.old, old_marks, r.changed, removed))
            .child(div().w(px(1.)).h_full().flex_none().bg(self.color("editorGroup.border")))
            .child(self.render_half(file, &file.new, r.new, new_marks, r.changed, inserted))
    }

    /// Revert Block / Stage Block buttons on the first line of each change block of a working file diff:
    /// at the end of the old side (side by side) or the right end of the line (inline).
    fn block_buttons(&self, i: usize, cx: &Context<Self>) -> Option<Div> {
        let path = self.open_path.clone().filter(|_| self.starts_hunk(i))?;
        let line = self.new_line_at(i)?;
        let (bg, hover, fg) = (self.color("editorWidget.background"), self.color("toolbar.hoverBackground"), self.color("icon.foreground"));
        let button = |id: &'static str, glyph: crate::icons::Icon, tip: &'static str, stage: bool| {
            let path = path.clone();
            div()
                .id((id, i))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(18.))
                .rounded(px(3.))
                .cursor_pointer()
                .bg(bg)
                .hover(move |s| s.bg(hover))
                .occlude()
                .child(crate::icons::icon(glyph, 12., fg))
                .tooltip(crate::workspace::tooltip(tip.into(), platform::default_ui_font().into(), &self.theme))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(BlockAction { path: path.clone(), line, stage, base: this.before.clone() });
                }))
        };
        let buttons = div()
            .absolute()
            .top_0()
            .h_full()
            .flex()
            .items_center()
            .gap(px(2.))
            .map(|d| match (self.editors.is_some(), self.side_by_side) {
                // Left of the new side editor's scrollbar.
                (true, _) => d.right(px(24.)),
                (false, true) => d.left(gpui::relative(0.5)).ml(px(-44.)),
                (false, false) => d.right(px(8.)),
            })
            .child(button("diff-revert-block", crate::icons::Icon::Discard, "Revert Block", false))
            .child(button("diff-stage-block", crate::icons::Icon::Plus, "Stage Block", true));
        Some(buttons)
    }

    /// One inline mode line: old and new line numbers, sign, text. `new` = `None` for an unchanged
    /// line, `Some(false)` the old side of a deleted/changed line, `Some(true)` its new side.
    fn render_inline(&self, row: Div, f: usize, i: usize, new: Option<bool>) -> Div {
        let file = &self.files[f];
        let r = &file.rows[i];
        let (old_marks, new_marks) = &file.marks[i];
        let digits = file.rows.len().max(1).ilog10() as f32 + 1.;
        let number_width = px(digits * self.font_size * 0.62 + 12.);
        let muted = self.color("editorLineNumber.foreground");
        let number = |n: Option<usize>| div().flex_none().w(number_width).pr_2().text_right().text_color(muted).child(n.map(|n| (n + 1).to_string()).unwrap_or_default());
        let (side, line, marks, colors) = match new {
            Some(false) => (&file.old, r.old, old_marks, Some(("diffEditor.removedLineBackground", "diffEditor.removedTextBackground", '-'))),
            Some(true) => (&file.new, r.new, new_marks, Some(("diffEditor.insertedLineBackground", "diffEditor.insertedTextBackground", '+'))),
            None => (&file.new, r.new, new_marks, None),
        };
        let Some(n) = line else { return row };
        let display = &side.lines[n];
        let syntax = side.spans[n].iter().map(|(r, scope)| (r.clone(), self.token(scope)));
        let text_bg = colors.map(|c| self.color(c.1));
        let emphasis = marks.iter().filter(|_| text_bg.is_some()).map(|r| (r.clone(), HighlightStyle { background_color: text_bg, ..Default::default() }));
        let text = StyledText::new(display.text().to_string()).with_highlights(combine_highlights(syntax, emphasis));
        let (old_n, new_n) = match new {
            Some(false) => (r.old, None),
            Some(true) => (None, r.new),
            None => (r.old, r.new),
        };
        row.overflow_hidden()
            .when_some(colors, |d, c| d.bg(self.color(c.0)))
            .child(number(old_n))
            .child(number(new_n))
            .child(div().flex_none().w(px(self.font_size)).text_color(muted).child(colors.map(|c| c.2.to_string()).unwrap_or_default()))
            .child(div().whitespace_nowrap().child(text))
    }

    /// One side of a row: line number, +/- sign, and its text. Empty `line` = a filler row.
    fn render_half(&self, file: &FileDiff, side: &Side, line: Option<usize>, marks: &[Range<usize>], changed: bool, colors: (&str, &str, char)) -> Div {
        let (line_bg, text_bg, sign) = colors;
        let half = div().flex_1().min_w_0().h_full().flex().overflow_hidden();
        let Some(n) = line else { return half.bg(self.color("diffEditor.diagonalFill")) };
        let digits = file.rows.len().max(1).ilog10() as f32 + 1.;
        let muted = self.color("editorLineNumber.foreground");
        let display = &side.lines[n];
        let syntax = side.spans[n].iter().map(|(r, scope)| (r.clone(), self.token(scope)));
        let emphasis = marks.iter().map(|r| (r.clone(), HighlightStyle { background_color: Some(self.color(text_bg)), ..Default::default() }));
        let text = StyledText::new(display.text().to_string()).with_highlights(combine_highlights(syntax, emphasis));
        half.when(changed, |d| d.bg(self.color(line_bg)))
            .child(div().flex_none().w(px(digits * self.font_size * 0.62 + 12.)).pr_2().text_right().text_color(muted).child((n + 1).to_string()))
            .child(div().flex_none().w(px(self.font_size)).text_color(muted).child(if changed { sign.to_string() } else { String::new() }))
            // ponytail: long lines are truncated; add horizontal scrolling per side if needed.
            .child(div().whitespace_nowrap().child(text))
    }
}

impl Focusable for DiffView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.editors {
            Some(e) => e.right.focus_handle(cx),
            None => self.focus.clone(),
        }
    }
}

impl Render for DiffView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = self.color("descriptionForeground");
        let (added, removed) = self.stats;
        let label = |text: SharedString| div().flex_1().px_3().truncate().child(text);
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(28.))
            .text_size(px(12.))
            .text_color(muted)
            .border_b_1()
            .border_color(self.color("editorGroup.border"))
            .when(!self.preview, |d| d.child(label(format!("{} ({})", self.path().display(), self.old_label).into())))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(label(match self.preview {
                        true => format!("{} — {}", self.label, crate::workspace::plural(self.files.len(), "file")).into(),
                        false => self.label.clone(),
                    }))
                    .child(div().flex_none().text_color(self.color("gitDecoration.addedResourceForeground")).child(format!("+{added}")))
                    .child(div().flex_none().pr_3().text_color(self.color("gitDecoration.deletedResourceForeground")).child(format!("-{removed}")))
                    .when(self.owner.is_some(), |d| {
                        d.child(self.button("diff-reject", "Reject", false, cx, false)).child(div().pr_3().child(self.button("diff-accept", "Accept", true, cx, true)))
                    })
                    .when_some(self.actions, |d, (no, yes)| {
                        d.child(self.button("diff-no", no, false, cx, false)).child(div().pr_3().child(self.button("diff-yes", yes, true, cx, true)))
                    }),
            );
        let icon_button = |id: &'static str, glyph: crate::icons::Icon, tip: &'static str, run: fn(&mut Self, &mut Context<Self>)| {
            let hover = self.color("toolbar.hoverBackground");
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded(px(4.))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(crate::icons::icon(glyph, 14., self.color("icon.foreground")))
                .tooltip(crate::workspace::tooltip(tip.into(), platform::default_ui_font().into(), &self.theme))
                .on_click(cx.listener(move |this, _, _, cx| run(this, cx)))
        };
        let header = header.child(
            div()
                .flex()
                .flex_none()
                .gap(px(2.))
                .pr_2()
                .child(icon_button("diff-prev", crate::icons::Icon::ArrowUp, "Previous Change", |this, cx| this.go_to_change(false, cx)))
                .child(icon_button("diff-next", crate::icons::Icon::ArrowDown, "Next Change", |this, cx| this.go_to_change(true, cx)))
                .child(icon_button(
                    "diff-mode",
                    if self.side_by_side { crate::icons::Icon::ListFlat } else { crate::icons::Icon::Split },
                    if self.side_by_side { "Inline View" } else { "Side by Side View" },
                    |this, cx| this.toggle_inline(cx),
                ))
                .when(self.open_path.is_some(), |d| {
                    d.child(icon_button("diff-open", crate::icons::Icon::File, "Open File", |this, cx| {
                        let line = match &this.editors {
                            Some(e) => {
                                let v = e.right.read(cx);
                                v.editor.buffer().char_to_line(v.editor.primary().head)
                            }
                            None => this.cursor.and_then(|c| this.new_line_at(c)).unwrap_or(0),
                        };
                        if let Some(path) = this.open_path.clone() {
                            cx.emit(OpenLocation(path, line));
                        }
                    }))
                }),
        );
        if let Some(e) = &self.editors {
            let lh = e.right.read(cx).row_height();
            let border = self.color("editorGroup.border");
            // Block buttons on the first row of each visible block (row = display row index).
            let buttons: Vec<Div> = (0..self.visible().len())
                .filter_map(|i| {
                    let y = lh * i as f32 - e.scroll;
                    if y < -lh || y > px(4000.) {
                        return None;
                    }
                    let b = self.block_buttons(i, cx)?;
                    Some(div().absolute().left_0().right_0().top(y).h(lh).child(b))
                })
                .collect();
            let body = div()
                .flex_1()
                .min_h_0()
                .relative()
                .flex()
                .overflow_hidden()
                .when(self.side_by_side, |d| {
                    d.child(div().flex_1().min_w_0().h_full().child(e.left.clone())).child(div().w(px(1.)).h_full().flex_none().bg(border))
                })
                .child(div().flex_1().min_w_0().h_full().child(e.right.clone()))
                .children(buttons);
            return div()
                .track_focus(&self.focus)
                .size_full()
                .flex()
                .flex_col()
                .bg(self.color("editor.background"))
                .text_color(self.color("editor.foreground"))
                .child(header)
                .child(body);
        }
        let count = self.visible().len();
        let list = uniform_list("diff-rows", count, cx.processor(|this, range: Range<usize>, _, cx| {
            range
                .map(|i| {
                    let accent = this.color("focusBorder");
                    this.render_row(i)
                        .relative()
                        .when_some(this.block_buttons(i, cx), |d, b| d.child(b))
                        .when(this.in_current_hunk(i), |d| d.border_l_2().border_color(accent)).when(this.open_path.is_some(), |d| {
                        d.on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                            if e.click_count == 2
                                && let (Some(path), Some(line)) = (this.open_path.clone(), this.new_line_at(i))
                            {
                                cx.emit(OpenLocation(path, line));
                            }
                        }))
                    })
                })
                .collect()
        }))
            .track_scroll(&self.scroll)
            .flex_1()
            .min_h_0();
        div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(self.color("editor.background"))
            .text_color(self.color("editor.foreground"))
            .child(header)
            .child(div().flex_1().min_h_0().flex().flex_col().font_family(self.mono.clone()).text_size(px(self.font_size)).child(list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_follow_tab_expansion() {
        let side = Side::new("\tx = 1\nfoo\n", Path::new("a.txt"), 4, true);
        assert_eq!(side.lines[0].text(), "    x = 1");
        // Byte 1 (`x`) in the original line → byte 4 after the tab becomes 4 spaces.
        assert_eq!(side.to_display(0, "\tx = 1", &[1..2]), vec![4..5]);
        assert_eq!(side.to_display(9, "", &[0..1]), Vec::<Range<usize>>::new(), "line outside the text");
    }

    #[test]
    fn inline_lines_and_change_navigation() {
        use Line::*;
        // Lines 1-2 changed (old/new pairs), line 3 only added, line 5 deleted.
        let rows = [(true, true, false), (true, true, true), (true, true, true), (false, true, true), (true, true, false), (true, false, true)];
        let lines: Vec<Line> = (0..rows.len()).map(|i| Row(0, i)).collect();
        let inline = inline_lines(&lines, |_, i| rows[i]);
        assert_eq!(inline, [Row(0, 0), Old(0, 1), Old(0, 2), New(0, 1), New(0, 2), New(0, 3), Row(0, 4), Old(0, 5)]);
        let changed = |l: &Line| !matches!(l, Row(..));
        let starts = hunk_starts(&inline, changed);
        assert_eq!(starts, [1, 7]);
        assert_eq!(next_hunk(&starts, None, true), Some(1));
        assert_eq!(next_hunk(&starts, Some(1), true), Some(7));
        assert_eq!(next_hunk(&starts, Some(7), true), Some(1), "wraps around to the start");
        assert_eq!(next_hunk(&starts, None, false), Some(7));
        assert_eq!(next_hunk(&starts, Some(7), false), Some(1));
        assert_eq!(next_hunk(&[], None, true), None);
    }

    #[test]
    fn editable_diff_pads_keep_both_sides_aligned() {
        // Line bx changed, c deleted, e added at the end; the new side has no final newline.
        let (before, after) = ("a\nbx\nc\nd\n", "a\nBx\nd\ne");
        let rows = git::side_by_side(before, after);
        let (old, new) = side_by_side_decor(&rows, before, after);
        let rows_of = |text: &str, d: &DiffDecor| text.split('\n').count() + d.zones.iter().map(|z| z.1.len()).sum::<usize>();
        assert_eq!(rows_of(before, &old), rows_of(after, &new), "both sides have the same row count");
        assert_eq!(new.zones.iter().map(|(l, r)| (*l, r.len())).collect::<Vec<_>>(), [(2, 1), (4, 1)], "filler for c, then the end");
        assert_eq!(old.zones.iter().map(|(l, r)| (*l, r.len())).collect::<Vec<_>>(), [(4, 1)], "filler for e before the final empty line");
        assert_eq!((old.lines.as_slice(), new.lines.as_slice()), (&[1, 2][..], &[1, 3][..]));
        assert_eq!(new.marks, [(1, 0..1)], "character highlight bx → Bx");
        assert!(old.removed && !new.removed);
    }

    #[test]
    fn inline_zones_sit_above_the_new_lines_of_each_block() {
        let (before, after) = ("a\nb\nc\nd\n", "a\nB\nd\n");
        let file = FileDiff::new(PathBuf::from("x.txt"), before, after, None, 4);
        let zones = inline_zones(&file);
        let texts: Vec<(usize, Vec<String>)> = zones.iter().map(|(l, r)| (*l, r.iter().flatten().map(|z| z.text.clone()).collect())).collect();
        assert_eq!(texts, [(1, vec!["b".to_string(), "c".to_string()])]);
        let tail = FileDiff::new(PathBuf::from("x.txt"), "a\nb\n", "a\n", None, 4);
        assert_eq!(inline_zones(&tail).iter().map(|(l, _)| *l).collect::<Vec<_>>(), [1], "delete at the end: above the last empty line");
    }

    #[test]
    fn reused_old_side_and_uncolored_new_side_give_the_same_diff() {
        let (before, after) = ("fn a() {}\n\tlet b = 1;\n", "fn a() {}\n\tlet c = 2;\nfn d() {}\n");
        let path = PathBuf::from("x.rs");
        let full = FileDiff::new(path.clone(), before, after, None, 4);
        assert!(full.new.spans.iter().any(|s| !s.is_empty()));
        let old = FileDiff::new(path.clone(), before, "", None, 4).old;
        let fast = FileDiff::build(path, before, after, None, 4, Some(old), false);
        assert_eq!((&fast.marks, fast.stats, &fast.old.spans), (&full.marks, full.stats, &full.old.spans));
        let texts = |s: &Side| s.lines.iter().map(|l| l.text().to_string()).collect::<Vec<_>>();
        assert_eq!((texts(&fast.old), texts(&fast.new)), (texts(&full.old), texts(&full.new)));
        assert!(fast.new.spans.iter().all(Vec::is_empty) && fast.new.spans.len() == full.new.spans.len());
    }

    #[test]
    fn preview_keeps_context_around_changes() {
        let mut a = vec![false; 12];
        a[5] = true;
        let lines = preview_lines(&[a, vec![true, false]], 1);
        use Line::*;
        assert_eq!(lines, [File(0), Row(0, 4), Row(0, 5), Row(0, 6), File(1), Row(1, 0), Row(1, 1)]);
        let mut b = vec![false; 12];
        (b[1], b[10]) = (true, true);
        assert_eq!(preview_lines(&[b], 1)[3..5], [Row(0, 2), Gap], "hidden rows between two changes");
    }
}
