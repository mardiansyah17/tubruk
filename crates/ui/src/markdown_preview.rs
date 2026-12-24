//! Markdown Preview: a tab that shows a Markdown file as a rendered document and follows its source
//! editor. Its contents update while typing (from any editor that opens the document),
//! editor and preview scroll follow each other, links are clickable (URLs, relative files, `#heading`),
//! task checkboxes change the source, text (table cells too) can be selected and copied: drag,
//! double click = word, triple click = block. Show Source (Ctrl+Shift+V) goes back to the editor at the block
//! that is visible/selected. The workspace find bar (Ctrl+F) searches the displayed text (not the
//! Markdown source): matches are highlighted, F3/Enter selects and scrolls to the next match. The source editor is held by the preview, so the preview keeps following the file
//! even if its editor tab is closed (the workspace reloads it from disk and attaches it again). Code blocks are colored from the source editor's highlights (the
//! Markdown grammar already injects the code block languages). Local images are drawn directly; https images
//! are first downloaded to a cache folder (the OS's built-in `curl`). SVG images are drawn at the width they are shown at.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable, FontStyle, FontWeight, HighlightStyle, Hsla, InteractiveText, ListAlignment, ListOffset, ListScrollEvent, ListState,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParsedSvg, Pixels, Point, Render, RenderImage, ScrollEvent, ScrollHandle, SharedString, StyledText,
    Subscription, Task, TextLayout, Window, canvas, combine_highlights, div, img, prelude::*, px, rgba,
};
use editor::{Editor, Query};
use settings::Settings;
use theme::Theme;

use crate::agent_view::OpenFile;
use crate::asset_view::{SVG_PAUSE, draw_svg, fit_scale, svg_scale};
use crate::editor_view::{Copy, EditorView, SelectAll};
use crate::icons::{Icon, icon};
use crate::markdown::{self, Block, Inline, Source};
use crate::scrollbar;

impl EventEmitter<OpenFile> for MarkdownPreview {}

const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "svg", "webp", "bmp", "ico"];

/// Text position in the preview: (block index, byte in the block text).
pub(crate) type Spot = (usize, usize);

/// https image: downloading, ready at the cache path, or failed (shown as a link).
enum Remote {
    Loading,
    Ready(PathBuf),
    Failed,
}

/// An SVG image drawn at the size it is shown at: `img(path)` always draws at twice the SVG's own size, and the GPU
/// shrinks that without mipmaps, so a large diagram loses its thin lines.
#[derive(Default)]
struct SvgImage {
    /// Parsed document and its size, kept so resizing doesn't parse again.
    parsed: Option<(Arc<ParsedSvg>, (f32, f32))>,
    /// The picture and its raster scale.
    drawn: Option<(f32, Arc<RenderImage>)>,
    /// Not an SVG, or a broken one: left to `img(path)`.
    failed: bool,
    /// The drawing in progress, one at a time.
    task: Option<Task<()>>,
}

pub(crate) struct MarkdownPreview {
    source: Entity<EditorView>,
    path: Option<PathBuf>,
    /// Source text currently displayed and its document version.
    text: String,
    version: Option<u64>,
    blocks: Vec<Block>,
    sources: Vec<Source>,
    /// Start line (0-based) of each block.
    lines: Vec<usize>,
    /// Syntax highlights of code blocks (byte in the block text, scope); empty for other blocks.
    code: Vec<Vec<(Range<usize>, &'static str)>>,
    /// Top line of the source editor last followed.
    top_line: Option<usize>,
    /// When the preview was last scrolled by the user: shortly after that, editor scrolling (driven by the
    /// preview) doesn't scroll the preview back.
    user_scroll_at: Option<Instant>,
    /// Text selection (anchor, head) and whether the mouse is dragging.
    selection: Option<(Spot, Spot)>,
    selecting: bool,
    /// Text layout of each block in the last frame along with its offset in the block's plain text
    /// ([`plain`]; one per table cell, empty for blocks without selectable text), to
    /// turn a mouse position into a [`Spot`].
    layouts: RefCell<Vec<Vec<(usize, TextLayout)>>>,
    /// Blocks painted in the last frame: only their layouts have bounds (`TextLayout::bounds` panics before
    /// prepaint, and the list also renders blocks just to measure them).
    painted: Rc<RefCell<HashSet<usize>>>,
    remote: HashMap<String, Remote>,
    svgs: HashMap<PathBuf, SvgImage>,
    /// Width available to images at the last frame.
    image_width: Rc<Cell<f32>>,
    /// Find bar query and its matches (block, byte in the block's plain text), sorted.
    search: Option<Query>,
    matches: Vec<(usize, Range<usize>)>,
    theme: Theme,
    tokens: RefCell<HashMap<&'static str, HighlightStyle>>,
    mono: SharedString,
    font_size: f32,
    focus: FocusHandle,
    /// One item per block: only the blocks on screen are rendered. All of them are measured once (and again
    /// when the width changes), so the scroll bar knows the document's height.
    list: ListState,
    code_scroll: HashMap<usize, ScrollHandle>,
    scroll_drag: scrollbar::Drag,
    _observe: Subscription,
    _release: Subscription,
}

impl MarkdownPreview {
    pub(crate) fn new(source: &Entity<EditorView>, settings: &Settings, theme: &Theme, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            source: source.clone(),
            path: None,
            text: String::new(),
            version: None,
            blocks: Vec::new(),
            sources: Vec::new(),
            lines: Vec::new(),
            code: Vec::new(),
            top_line: None,
            user_scroll_at: None,
            selection: None,
            selecting: false,
            layouts: RefCell::default(),
            painted: Rc::default(),
            remote: HashMap::new(),
            svgs: HashMap::new(),
            image_width: Rc::default(),
            search: None,
            matches: Vec::new(),
            theme: theme.clone(),
            tokens: RefCell::default(),
            mono: settings.primary_font().to_string().into(),
            font_size: settings.font_size,
            focus: cx.focus_handle(),
            list: ListState::new(0, ListAlignment::Top, px(600.)).measure_all(),
            code_scroll: HashMap::new(),
            scroll_drag: scrollbar::Drag::default(),
            _observe: cx.observe(source, |this, source, cx| this.sync(&source, cx)),
            _release: cx.on_release(|this, cx| {
                for (_, image) in this.svgs.drain().filter_map(|(_, svg)| svg.drawn) {
                    cx.drop_image(image, None);
                }
            }),
        };
        this.list.set_scroll_handler(cx.listener(|this, _: &ListScrollEvent, window, cx| this.preview_scrolled(window, cx)));
        this.sync(source, cx);
        this
    }

    /// The source editor; may no longer have a tab (closed by the user).
    pub(crate) fn source(&self) -> &Entity<EditorView> {
        &self.source
    }

    /// Replace the source editor (another tab of the same document, when its source tab is closed).
    pub(crate) fn set_source(&mut self, source: &Entity<EditorView>, cx: &mut Context<Self>) {
        self._observe = cx.observe(source, |this, source, cx| this.sync(&source, cx));
        self.source = source.clone();
        self.top_line = None;
        self.sync(source, cx);
    }

    /// Char offset in the source for Show Source: start of the selected block, or the top visible
    /// block.
    pub(crate) fn source_offset(&self) -> usize {
        let block = self.selection.map_or_else(|| self.list.logical_scroll_top().item_ix, |((a, _), (b, _))| a.min(b));
        self.sources.get(block).map_or(0, |s| self.text[..s.start].chars().count())
    }

    pub(crate) fn title(&self) -> SharedString {
        let name = self.path.as_ref().and_then(|p| p.file_name()).map_or_else(|| "Untitled".into(), |n| n.to_string_lossy());
        format!("Preview {name}").into()
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Recheck the source editor; called by the workspace when any editor changes, because
    /// typing in another split of the same document doesn't notify this source editor.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        let source = self.source.clone();
        self.sync(&source, cx);
    }

    /// Take the new text if the document changed, and follow the editor's scroll.
    fn sync(&mut self, source: &Entity<EditorView>, cx: &mut Context<Self>) {
        let view = source.read(cx);
        let version = view.editor.version();
        let mut changed = self.version != Some(version);
        if changed {
            // While the initial background parse isn't done, code block colors are still empty: the version
            // isn't recorded, so the notify after the tree is installed rebuilds the preview.
            self.version = (!view.editor.parse_pending()).then_some(version);
            self.path = view.editor.path();
            self.text = view.text();
            let (blocks, sources) = markdown::parse_with_sources(&self.text);
            // Blocks that didn't change keep their place in the list (and their measured height).
            let (replaced, count) = changed_blocks(&self.blocks, &blocks);
            let top = self.list.logical_scroll_top();
            self.list.splice(replaced.clone(), count);
            // Replacing the block at the top of the view moves the view to that block's start: put it back.
            if replaced.contains(&top.item_ix) && top.item_ix < blocks.len() {
                self.list.scroll_to(top);
            }
            (self.blocks, self.sources) = (blocks, sources);
            let breaks: Vec<usize> = self.text.match_indices('\n').map(|(i, _)| i).collect();
            self.lines = self.sources.iter().map(|s| breaks.partition_point(|b| *b < s.start)).collect();
            self.code = self.blocks.iter().zip(&self.sources).map(|(block, source)| code_highlights(&self.text, block, source, &view.editor)).collect();
            self.code_scroll.retain(|i, _| matches!(self.blocks.get(*i), Some(Block::Code { .. })));
            for (i, block) in self.blocks.iter().enumerate() {
                if matches!(block, Block::Code { .. }) {
                    self.code_scroll.entry(i).or_default();
                }
            }
            self.selection = None;
            self.refresh_matches();
            self.fetch_images(cx);
        }
        let top = source.read(cx).visible_lines(cx).start;
        if self.top_line != Some(top) {
            self.top_line = Some(top);
            if self.user_scroll_at.is_none_or(|t| t.elapsed() > Duration::from_millis(400)) {
                self.scroll_to_block(self.lines.partition_point(|l| *l <= top).saturating_sub(1));
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
    }

    /// Highlight all matches of `query` in the displayed text (`None` clears the highlights).
    pub(crate) fn set_search(&mut self, query: Option<Query>, cx: &mut Context<Self>) {
        self.search = query;
        self.refresh_matches();
        cx.notify();
    }

    fn refresh_matches(&mut self) {
        self.matches = match &self.search {
            Some(query) => find_matches(&self.blocks, query),
            None => Vec::new(),
        };
    }

    /// Index of the currently selected match and the total number of matches (find bar status).
    pub(crate) fn match_status(&self) -> (Option<usize>, usize) {
        let current = self.selection.and_then(|(a, b)| self.matches.iter().position(|(block, r)| (a, b) == ((*block, r.start), (*block, r.end))));
        (current, self.matches.len())
    }

    /// F3/Enter: select the next (or previous) match from the current selection, wrapping
    /// at the ends, then scroll its block into view.
    // ponytail: the block is scrolled into view, not the line; a match deep inside a very long
    // code block can stay off screen. Upgrade: line position from `TextLayout`.
    pub(crate) fn select_match(&mut self, forward: bool, cx: &mut Context<Self>) {
        let at = self.selection.map(|(a, b)| if a <= b { (a, b) } else { (b, a) });
        let spot = |m: &(usize, Range<usize>)| ((m.0, m.1.start), (m.0, m.1.end));
        let next = if forward {
            let from = at.map_or((0, 0), |(start, end)| if start == end { start } else { end });
            self.matches.iter().find(|m| (m.0, m.1.start) >= from && Some(spot(m)) != at).or(self.matches.first())
        } else {
            let from = at.map_or((usize::MAX, 0), |(start, _)| start);
            self.matches.iter().rev().find(|m| (m.0, m.1.start) < from).or(self.matches.last())
        };
        let Some(m) = next.cloned() else { return };
        self.selection = Some(spot(&m));
        self.list.scroll_to_reveal_item(m.0);
        cx.notify();
    }

    /// Download https images not yet in the cache (once per URL).
    fn fetch_images(&mut self, cx: &mut Context<Self>) {
        for block in &self.blocks {
            let Block::Image { url, .. } = block else { continue };
            let Some(path) = remote_image_path(url) else { continue };
            if self.remote.contains_key(url) {
                continue;
            }
            if path.is_file() {
                self.remote.insert(url.clone(), Remote::Ready(path));
                continue;
            }
            self.remote.insert(url.clone(), Remote::Loading);
            let url = url.clone();
            cx.spawn(async move |this, cx| {
                let (u, p) = (url.clone(), path.clone());
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let bytes = platform::http_get(&u)?;
                        std::fs::create_dir_all(p.parent().unwrap_or(Path::new(".")))?;
                        platform::write_atomic(&p, &bytes)
                    })
                    .await;
                this.update(cx, |this, cx| {
                    this.remote.insert(url, if result.is_ok() { Remote::Ready(path) } else { Remote::Failed });
                    this.list.remeasure_items(0..this.blocks.len());
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    /// File shown for image `url`; `None` while downloading, or if it isn't available.
    fn image_path(&self, url: &str) -> Option<PathBuf> {
        match self.remote.get(url) {
            Some(Remote::Ready(path)) => Some(path.clone()),
            Some(_) => None,
            None => self.resolve(url).filter(|p| p.is_file()),
        }
    }

    /// Draw the SVG images that are new or shown at another scale than they were drawn at, in the background, and
    /// free those no longer in the document. Called on render, so a hidden tab does nothing.
    fn update_svgs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let urls = self.blocks.iter().filter_map(|b| if let Block::Image { url, .. } = b { Some(url) } else { None });
        let paths: Vec<PathBuf> = urls.filter_map(|url| self.image_path(url)).filter(|p| may_be_svg(p)).collect();
        for (_, svg) in self.svgs.extract_if(|p, _| !paths.contains(p)) {
            if let Some((_, image)) = svg.drawn {
                cx.drop_image(image, Some(window));
            }
        }
        let (width, dpr) = (self.image_width.get(), window.scale_factor());
        if width <= 0. {
            return;
        }
        for path in paths {
            let svg = self.svgs.entry(path.clone()).or_default();
            let current = svg.parsed.as_ref().zip(svg.drawn.as_ref()).is_some_and(|((_, dims), (scale, _))| svg_scale(*dims, shown_scale(*dims, width, dpr)) == *scale);
            if current || svg.failed || svg.task.is_some() {
                continue;
            }
            let pause = if svg.drawn.is_some() { SVG_PAUSE } else { Duration::ZERO };
            svg.task = Some(cx.spawn_in(window, async move |this, cx| {
                if !pause.is_zero() {
                    cx.background_executor().timer(pause).await;
                }
                let Ok((parsed, width, dpr, renderer)) = this.update_in(cx, |this, window, cx| {
                    (this.svgs.get(&path).and_then(|s| s.parsed.clone()), this.image_width.get(), window.scale_factor(), cx.svg_renderer())
                }) else {
                    return;
                };
                let text = if parsed.is_some() {
                    Ok(String::new())
                } else {
                    let path = path.clone();
                    cx.background_executor().spawn(async move { std::fs::read_to_string(path) }).await
                };
                let result = match text {
                    Ok(text) => draw_svg(renderer, parsed, text, move |dims| shown_scale(dims, width, dpr)).await,
                    Err(e) => Err(e.to_string()),
                };
                this.update_in(cx, |this, window, cx| {
                    let Some(svg) = this.svgs.get_mut(&path) else { return };
                    svg.task = None;
                    match result {
                        Ok((parsed, dims, scale, image)) => {
                            svg.parsed = Some((parsed, dims));
                            if let Some((_, old)) = svg.drawn.replace((scale, image)) {
                                cx.drop_image(old, Some(window));
                            }
                        }
                        Err(_) => svg.failed = true,
                    }
                    cx.notify();
                })
                .ok();
            }));
        }
    }

    fn scroll_to_block(&self, block: usize) {
        self.list.scroll_to(ListOffset { item_ix: block, offset_in_item: px(0.) });
    }

    fn preview_scrolled(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.user_scroll_at = Some(Instant::now());
        cx.on_next_frame(window, |this, _, cx| this.follow_preview(cx));
    }

    /// Preview scrolled by the user: scroll the editor to the line aligned with the top of the preview
    /// (interpolated within a block).
    fn follow_preview(&mut self, cx: &mut Context<Self>) {
        let view = self.source.clone();
        let ListOffset { item_ix: i, offset_in_item: offset } = self.list.logical_scroll_top();
        let (Some(&start), Some(bounds)) = (self.lines.get(i), self.list.bounds_for_item(i)) else { return };
        let end = self.lines.get(i + 1).copied().unwrap_or_else(|| self.text.matches('\n').count() + 1);
        let fraction = if bounds.size.height > px(0.) { (offset / bounds.size.height).clamp(0., 1.) } else { 0. };
        let line = start as f32 + fraction * end.saturating_sub(start) as f32;
        view.update(cx, |v, cx| v.scroll_to_line(line, cx));
    }

    /// Text spot under the mouse position: the first text block whose bottom is below the mouse
    /// (in the gap between blocks: start of the next block), or the end of the last text block.
    /// In a table block: the cell in the mouse's row that is horizontally closest.
    fn hit(&self, position: Point<Pixels>) -> Option<Spot> {
        let layouts = self.layouts.borrow();
        let painted = self.painted.borrow();
        let mut last = None;
        for (i, parts) in layouts.iter().enumerate().filter(|(i, _)| painted.contains(i)) {
            let (Some(first), Some(end)) = (parts.first(), parts.last()) else { continue };
            if position.y < first.1.bounds().top() {
                return Some((i, first.0));
            }
            let bottom = parts.iter().map(|(_, l)| l.bounds().bottom()).fold(end.1.bounds().bottom(), Pixels::max);
            if position.y <= bottom {
                // Cell row under the mouse (or the next row if the mouse is on the line between rows).
                let row = parts.iter().find(|(_, l)| position.y <= l.bounds().bottom()).map_or(end.1.bounds().top(), |(_, l)| l.bounds().top());
                let (offset, layout) = parts
                    .iter()
                    .filter(|(_, l)| l.bounds().top() == row)
                    .min_by(|(_, a), (_, b)| distance_x(a, position).total_cmp(&distance_x(b, position)))
                    .unwrap_or(first);
                let clamped = Point::new(position.x, position.y.max(layout.bounds().top()).min(layout.bounds().bottom() - px(1.)));
                return Some((i, offset + layout.index_for_position(clamped).unwrap_or_else(|i| i)));
            }
            last = Some((i, end.0 + end.1.len()));
        }
        last
    }

    /// Double click: the word at `spot`; triple click: the whole block.
    fn select_unit(&mut self, spot: Spot, clicks: usize) {
        let Some(block) = self.blocks.get(spot.0) else { return };
        let text = plain(block);
        let range = if clicks == 2 { word_at(&text, spot.1) } else { 0..text.len() };
        self.selection = Some(((spot.0, range.start), (spot.0, range.end)));
    }

    pub(crate) fn selected_text(&self) -> String {
        let Some(selection) = self.selection else { return String::new() };
        let parts = self.blocks.iter().enumerate().filter_map(|(i, block)| {
            let text = plain(block);
            let range = selected_range(selection, i, text.len())?;
            Some(text[range].to_string())
        });
        parts.collect::<Vec<_>>().join("\n")
    }

    pub(crate) fn set_theme(&mut self, theme: &Theme, cx: &mut Context<Self>) {
        self.theme = theme.clone();
        self.tokens.get_mut().clear();
        cx.notify();
    }

    pub(crate) fn set_settings(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        self.mono = settings.primary_font().to_string().into();
        self.font_size = settings.font_size;
        self.list.remeasure_items(0..self.blocks.len());
        cx.notify();
    }

    fn color(&self, key: &str) -> Hsla {
        rgba(self.theme.color(key)).into()
    }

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

    /// File path for a link target relative to this Markdown file (`#…` and `%20` dropped).
    fn resolve(&self, target: &str) -> Option<PathBuf> {
        let target = target.split('#').next()?.replace("%20", " ");
        if target.is_empty() || target.contains("://") {
            return None;
        }
        let path = Path::new(&target);
        Some(if path.is_absolute() { path.to_path_buf() } else { self.path.as_ref()?.parent()?.join(path) })
    }

    /// URLs in the browser, `#heading` in this preview, images in the OS default app, other files in the editor.
    fn open_target(&mut self, target: &str, cx: &mut Context<Self>) {
        if ["https://", "http://", "mailto:"].iter().any(|p| target.starts_with(p)) {
            return cx.open_url(target);
        }
        if let Some(anchor) = target.strip_prefix('#') {
            let heading = self.blocks.iter().position(|b| matches!(b, Block::Heading(_, inline) if markdown::slug(&inline.text) == anchor));
            if let Some(i) = heading {
                self.scroll_to_block(i);
                cx.notify();
            }
            return;
        }
        let Some(path) = self.resolve(target).filter(|p| p.is_file()) else { return };
        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if IMAGE_EXTENSIONS.contains(&ext.as_str()) {
            cx.open_with_system(&path);
        } else {
            cx.emit(OpenFile { path, line: None, column: None });
        }
    }

    /// Task checkbox click: `[ ]` ↔ `[x]` in the source.
    fn toggle_task(&mut self, block: usize, cx: &mut Context<Self>) {
        let Some(at) = self.sources.get(block).and_then(|s| s.task) else { return };
        let view = self.source.clone();
        let mark = if self.text[at..].starts_with("[ ]") { "x" } else { " " };
        let c = self.text[..at].chars().count() + 1;
        view.update(cx, |v, cx| v.apply_edits_in_place(vec![(c..c + 1, mark.into())], cx));
    }

    /// Inline code background: a very transparent text color, so it shows in any theme.
    fn code_background(&self) -> Hsla {
        let mut color = self.color("editor.foreground");
        color.a = 0.12;
        color
    }

    /// Text `text` of block `block` (starting at byte `offset` of its block's plain text) with its selection;
    /// its layout is recorded for [`Self::hit`].
    fn selectable(&self, block: usize, offset: usize, text: String, highlights: Vec<(Range<usize>, HighlightStyle)>) -> StyledText {
        let end = offset + text.len();
        let selection = self.selection.and_then(|s| selected_range(s, block, end)).and_then(|r| {
            let r = r.start.max(offset) - offset..r.end.min(end).saturating_sub(offset);
            (r.start < r.end).then_some(r)
        });
        let background = self.color("editor.selectionBackground");
        let selected = selection.map(|r| (r, HighlightStyle { background_color: Some(background), ..Default::default() }));
        let found = HighlightStyle { background_color: Some(self.color("editor.findMatchHighlightBackground")), ..Default::default() };
        let found = self
            .matches
            .iter()
            .filter(|(b, r)| *b == block && r.start < end && r.end > offset)
            .map(|(_, r)| (r.start.max(offset) - offset..r.end.min(end) - offset, found));
        let text = StyledText::new(text).with_highlights(combine_highlights(combine_highlights(highlights, found), selected));
        if let Some(slot) = self.layouts.borrow_mut().get_mut(block) {
            slot.push((offset, text.layout().clone()));
        }
        text
    }

    /// Text of one block or table cell (`block` = (block, offset in its plain text); `None`: not
    /// selectable); links and bare URLs are clickable.
    fn styled(&self, id: SharedString, block: Option<(usize, usize)>, inline: &Inline, cx: &Context<Self>) -> AnyElement {
        let mut targets = inline.links.clone();
        targets.extend(markdown::bare_urls(inline));
        let highlights = markdown::highlights(inline, &targets, (self.code_background(), None), self.color("textLink.foreground"));
        let text = match block {
            Some((block, offset)) => self.selectable(block, offset, inline.text.clone(), highlights),
            None => StyledText::new(inline.text.clone()).with_highlights(highlights),
        };
        if targets.is_empty() {
            return text.into_any_element();
        }
        let view = cx.weak_entity();
        let (ranges, targets): (Vec<_>, Vec<_>) = targets.into_iter().unzip();
        InteractiveText::new(id, text)
            .on_click(ranges, move |i, _, cx| {
                view.update(cx, |this, cx| this.open_target(&targets[i], cx)).ok();
            })
            .into_any_element()
    }

    /// One list item: block `i` in the centered column, marked in `painted` once it is drawn.
    fn render_item(&self, i: usize, cx: &Context<Self>) -> AnyElement {
        let Some(block) = self.blocks.get(i) else { return div().into_any_element() };
        // A block rendered twice in a frame (measured, then drawn) keeps only its last layouts.
        if let Some(slot) = self.layouts.borrow_mut().get_mut(i) {
            slot.clear();
        }
        // List items are packed tightly; full spacing after other blocks.
        let item = |b: Option<&Block>| matches!(b, Some(Block::Item { .. }));
        let tight = item(Some(block)) && item(self.blocks.get(i + 1));
        let painted = self.painted.clone();
        div()
            .relative()
            .w_full()
            .flex()
            .justify_center()
            .px_6()
            .child(div().w_full().max_w(px(860.)).pb(px(if tight { 6. } else { 12. })).child(self.render_block(i, block, cx)))
            .child(canvas(|_, _, _| (), move |_, _, _, _| {
                painted.borrow_mut().insert(i);
            }).absolute().size_0())
            .into_any_element()
    }

    fn render_block(&self, i: usize, block: &Block, cx: &Context<Self>) -> AnyElement {
        let id = SharedString::from(format!("md-{i}"));
        let muted = self.color("descriptionForeground");
        let border = self.color("widget.border");
        let code_bg = self.color("editorWidget.background");
        match block {
            Block::Heading(level, inline) => div()
                .pt(px(if *level <= 2 { 14. } else { 8. }))
                .font_weight(FontWeight::BOLD)
                .text_size(px(match level {
                    1 => 28.,
                    2 => 22.,
                    3 => 18.,
                    4 => 16.,
                    5 => 14.,
                    _ => 13.,
                }))
                .when(*level <= 2, |d| d.pb_1().border_b_1().border_color(border))
                .when(*level == 6, |d| d.text_color(muted))
                .child(self.styled(id, Some((i, 0)), inline, cx))
                .into_any_element(),
            Block::Paragraph(inline) => div().child(self.styled(id, Some((i, 0)), inline, cx)).into_any_element(),
            Block::Item { depth, marker, body } => {
                let task = self.sources[i].task.is_some();
                let done = marker == "☑";
                let marker: AnyElement = if task {
                    div()
                        .id(SharedString::from(format!("md-task-{i}")))
                        .mt(px(3.))
                        .size(px(15.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(3.))
                        .border_1()
                        .border_color(if done { self.color("button.background") } else { muted })
                        .when(done, |d| d.bg(self.color("button.background")))
                        .cursor_pointer()
                        .when(done, |d| d.child(icon(Icon::Check, 12., self.color("button.foreground"))))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_task(i, cx)))
                        .into_any_element()
                } else {
                    div().text_color(muted).child(marker.clone()).into_any_element()
                };
                div()
                    .flex()
                    .gap_2()
                    .pl(px(*depth as f32 * 22. + 6.))
                    .child(div().flex_none().min_w(px(16.)).child(marker))
                    .child(div().flex_1().min_w_0().when(done, |d| d.text_color(muted)).child(self.styled(id, Some((i, 0)), body, cx)))
                    .into_any_element()
            }
            Block::Quote(inline) => div()
                .border_l_4()
                .border_color(self.color("widget.border"))
                .pl_3()
                .py_1()
                .text_color(muted)
                .child(self.styled(id, Some((i, 0)), inline, cx))
                .into_any_element(),
            Block::Code { lang, text } => {
                let scroll = self.code_scroll[&i].clone();
                let wheel_scroll = scroll.clone();
                let syntax = self.code[i].iter().map(|(r, scope)| (r.clone(), self.token(scope))).collect::<Vec<_>>();
                div()
                    .relative()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(border)
                    .bg(code_bg)
                    .on_scroll(cx.listener(move |_, event: &ScrollEvent, _, cx| {
                        let delta = event.delta.pixel_delta(px(22.));
                        if event.modifiers.shift && delta.x == px(0.) && wheel_scroll.max_offset().x > px(0.) {
                            let mut offset = wheel_scroll.offset();
                            offset.x = code_scroll_x(offset.x, delta.y, wheel_scroll.max_offset().x);
                            wheel_scroll.set_offset(offset);
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .id(id)
                            .flex()
                            .overflow_x_scroll()
                            .restrict_scroll_to_axis()
                            .track_scroll(&scroll)
                            .px_3()
                            .py_2()
                            .font_family(self.mono.clone())
                            .text_size(px(self.font_size))
                            .whitespace_nowrap()
                            .child(div().flex_none().child(self.selectable(i, 0, text.clone(), syntax))),
                    )
                    .when(!lang.is_empty(), |d| d.child(div().absolute().top_1().right_2().text_size(px(11.)).text_color(muted).child(lang.clone())))
                    .into_any_element()
            }
            Block::Table(rows) => {
                // Offset of each cell in the table's plain text (cells separated by tabs, rows by newlines).
                let mut offsets = Vec::new();
                let mut at = 0;
                for row in rows {
                    offsets.push(row.iter().map(|cell| {
                        let start = at;
                        at += cell.text.len() + 1;
                        start
                    }).collect::<Vec<_>>());
                }
                div()
                .flex()
                .flex_col()
                .border_1()
                .border_color(border)
                .children(rows.iter().enumerate().map(|(r, row)| {
                    div()
                        .flex()
                        .when(r > 0, |d| d.border_t_1().border_color(border))
                        .when(r == 0, |d| d.font_weight(FontWeight::BOLD).bg(code_bg))
                        .when(r > 0 && r % 2 == 0, |d| d.bg(self.color("list.hoverBackground")))
                        .children(row.iter().enumerate().map(|(c, cell)| {
                            div()
                                .flex_1()
                                .min_w_0()
                                .px_2()
                                .py_1()
                                .when(c > 0, |d| d.border_l_1().border_color(border))
                                .child(self.styled(format!("md-{i}-{r}-{c}").into(), Some((i, offsets[r][c])), cell, cx))
                        }))
                }))
                .into_any_element()
            }
            Block::Rule => div().my_2().h(px(2.)).bg(border).into_any_element(),
            Block::Image { url, alt } => {
                let fallback = |text: String| {
                    let text = if text.is_empty() { url.clone() } else { text };
                    Inline { links: vec![(0..text.len(), url.clone())], text, ..Default::default() }
                };
                // http images (not https) and those that failed to download are shown as links.
                if matches!(self.remote.get(url), Some(Remote::Loading)) {
                    return div().h(px(22.)).text_color(muted).child(format!("Loading {url}…")).into_any_element();
                }
                match self.image_path(url) {
                    Some(path) if may_be_svg(&path) && self.svgs.get(&path).is_none_or(|s| !s.failed) => {
                        let (view, width) = (cx.weak_entity(), self.image_width.clone());
                        let measure = canvas(
                            move |bounds, _, cx| {
                                // The width is only known after layout: render again to draw at the new one.
                                if width.replace(bounds.size.width.into()) != f32::from(bounds.size.width) {
                                    cx.defer(move |cx| {
                                        view.update(cx, |_, cx| cx.notify()).ok();
                                    });
                                }
                            },
                            |_, _, _, _| {},
                        );
                        let picture = self.svgs.get(&path).and_then(|s| Some((s.parsed.as_ref()?.1.0, s.drawn.as_ref()?.1.clone())));
                        div()
                            .relative()
                            .w_full()
                            .child(measure.absolute().size_full())
                            .children(picture.map(|(w, image)| img(image).w(px(w)).max_w_full()))
                            .into_any_element()
                    }
                    Some(path) => {
                        let alt = alt.clone();
                        div()
                            .child(img(path).max_w_full().with_fallback(move || div().text_color(muted).child(format!("[{alt}]")).into_any_element()))
                            .into_any_element()
                    }
                    None => div().child(self.styled(id, None, &fallback(alt.clone()), cx)).into_any_element(),
                }
            }
        }
    }
}

/// Syntax highlights of the code block contents, taken from the source editor. Empty if the contents are not
/// contiguous in the source (code blocks inside a quote/list: each line prefixed with `>` or spaces).
fn code_highlights(text: &str, block: &Block, source: &Source, editor: &Editor) -> Vec<(Range<usize>, &'static str)> {
    let (Block::Code { text: code, .. }, Some(at)) = (block, source.code) else { return Vec::new() };
    if code.is_empty() || text.get(at..at + code.len()) != Some(code.as_str()) {
        return Vec::new();
    }
    // `text` is the editor's text: the rope knows the char offset without counting from the start.
    let start = editor.buffer().rope().byte_to_char(at);
    let bytes: Vec<usize> = code.char_indices().map(|(b, _)| b).chain([code.len()]).collect();
    let end = start + bytes.len() - 1;
    editor
        .highlights(start..end)
        .into_iter()
        .map(|(r, scope)| (bytes[r.start.max(start) - start]..bytes[r.end.min(end) - start], scope))
        .filter(|(r, _)| !r.is_empty())
        .collect()
}

/// Matches of `query` in each block's plain text (the same as what is copied).
/// Space above the first and below the last block.
const LIST_PAD: f32 = 16.;

/// List items to replace when the blocks `old` become `new`: (old items, number of new items). The equal
/// blocks around them keep their items; one more block in front is replaced, because a block's spacing
/// depends on the block after it.
fn changed_blocks(old: &[Block], new: &[Block]) -> (Range<usize>, usize) {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..].iter().rev().zip(new[prefix..].iter().rev()).take_while(|(a, b)| a == b).count();
    let start = prefix.saturating_sub(1);
    (start..old.len() - suffix, new.len() - suffix - start)
}

fn find_matches(blocks: &[Block], query: &Query) -> Vec<(usize, Range<usize>)> {
    blocks.iter().enumerate().flat_map(|(i, block)| query.find(&plain(block)).filter(|r| !r.is_empty()).map(move |r| (i, r)).collect::<Vec<_>>()).collect()
}

/// Horizontal distance from the mouse position to the text layout (0 if inside it).
fn distance_x(layout: &TextLayout, position: Point<Pixels>) -> f32 {
    let bounds = layout.bounds();
    f32::from((bounds.left() - position.x).max(position.x - bounds.right()).max(px(0.)))
}

/// Range of the word (letters, digits, `_`) at byte `at`; one character if outside a word.
fn word_at(text: &str, at: usize) -> Range<usize> {
    let at = (0..=at.min(text.len())).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0);
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let start = text[..at].char_indices().rev().take_while(|(_, c)| word(*c)).last().map_or(at, |(i, _)| i);
    let end = text[at..].char_indices().find(|(_, c)| !word(*c)).map_or(text.len(), |(i, _)| at + i);
    if start < end {
        return start..end;
    }
    let next = text[at..].chars().next().map_or(at, |c| at + c.len_utf8());
    at..next
}

/// Plain text of a block for selection and copy (items without markers, tables separated by tabs).
fn plain(block: &Block) -> String {
    match block {
        Block::Heading(_, inline) | Block::Paragraph(inline) | Block::Quote(inline) | Block::Item { body: inline, .. } => inline.text.clone(),
        Block::Code { text, .. } => text.clone(),
        Block::Table(rows) => rows.iter().map(|row| row.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join("\t")).collect::<Vec<_>>().join("\n"),
        Block::Image { alt, .. } => alt.clone(),
        Block::Rule => String::new(),
    }
}

/// The part of block `block` (text length `len`) covered by the selection `(anchor, head)`.
pub(crate) fn selected_range((a, b): (Spot, Spot), block: usize, len: usize) -> Option<Range<usize>> {
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    if start == end || block < start.0 || block > end.0 {
        return None;
    }
    let from = if block == start.0 { start.1.min(len) } else { 0 };
    let to = if block == end.0 { end.1.min(len) } else { len };
    (from < to).then_some(from..to)
}

/// Whether `path` is worth trying as an SVG: by extension, or a download whose URL has none (badges).
fn may_be_svg(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("svg") || e == "img")
}

/// Device pixels per SVG unit for an image of `dims` in a column `width` wide (shrunk to fit, never enlarged).
fn shown_scale(dims: (f32, f32), width: f32, dpr: f32) -> f32 {
    fit_scale(dims, (width, f32::INFINITY)) * dpr
}

/// Cache path for https image `url` (name = URL hash, extension from its path if any); `None`
/// for other URLs. GPUI recognizes the format from the file contents, so the extension is optional.
fn remote_image_path(url: &str) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    if !url.starts_with("https://") {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).filter(|e| IMAGE_EXTENSIONS.contains(&e.as_str()));
    let name = format!("{:016x}.{}", hasher.finish(), ext.as_deref().unwrap_or("img"));
    Some(std::env::temp_dir().join("tubruk-images").join(name))
}

fn code_scroll_x(offset: Pixels, delta: Pixels, max_offset: Pixels) -> Pixels {
    (offset + delta).clamp(-max_offset, px(0.))
}

impl Focusable for MarkdownPreview {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MarkdownPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update_svgs(window, cx);
        *self.layouts.borrow_mut() = vec![Vec::new(); self.blocks.len()];
        self.painted.borrow_mut().clear();
        let preview = cx.weak_entity();
        let content = match self.blocks.is_empty() {
            true => div().size_full().flex().justify_center().px_6().py_4().child(div().text_color(self.color("descriptionForeground")).child("Empty document")).into_any_element(),
            false => {
                let view = preview.clone();
                gpui::list(self.list.clone(), move |i, _, cx| view.update(cx, |this, cx| this.render_item(i, cx)).unwrap_or_else(|_| div().into_any_element()))
                    .size_full()
                    .py(px(LIST_PAD))
                    .into_any_element()
            }
        };
        div()
            .track_focus(&self.focus)
            .key_context("MarkdownPreview")
            .on_action(cx.listener(|this, _: &Copy, _, cx| {
                let text = this.selected_text();
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                let last = this.blocks.len().checked_sub(1);
                this.selection = last.map(|last| ((0, 0), (last, plain(&this.blocks[last]).len())));
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    let Some(spot) = this.hit(e.position) else { return };
                    match e.click_count {
                        1 => this.selection = Some((spot, spot)),
                        n => this.select_unit(spot, n.min(3)),
                    }
                    this.selecting = e.click_count == 1;
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if this.selecting && e.pressed_button == Some(MouseButton::Left)
                    && let (Some((anchor, _)), Some(head)) = (this.selection, this.hit(e.position))
                {
                    this.selection = Some((anchor, head));
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, _| this.selecting = false))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, _| this.selecting = false))
            .size_full()
            .relative()
            .cursor_text()
            .bg(self.color("editor.background"))
            .text_color(self.color("editor.foreground"))
            .font_family(platform::default_ui_font())
            .text_size(px(14.))
            .line_height(px(22.))
            .child(content)
            .child(scrollbar::vertical(
                self.list.clone(),
                self.scroll_drag.clone(),
                LIST_PAD * 2.,
                scrollbar::Colors {
                    thumb: rgba(self.theme.color("scrollbarSlider.background")),
                    hover: rgba(self.theme.color("scrollbarSlider.hoverBackground")),
                    active: rgba(self.theme.color("scrollbarSlider.activeBackground")),
                },
                move |window, cx| {
                    let _ = preview.update(cx, |this, cx| this.preview_scrolled(window, cx));
                },
            ))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn typing_replaces_only_the_list_items_around_the_edit() {
        let blocks = |text: &str| markdown::parse_with_sources(text).0;
        let old = blocks("# Title\n\none\n\ntwo\n\nthree\n");
        // Nothing changed: nothing to replace besides the empty range.
        assert_eq!(changed_blocks(&old, &old).1, changed_blocks(&old, &old).0.len());
        // One paragraph edited: it and the block before it.
        assert_eq!(changed_blocks(&old, &blocks("# Title\n\none\n\ntwo!\n\nthree\n")), (1..3, 2));
        // A block added in the middle, one removed at the end, and from/to an empty document.
        assert_eq!(changed_blocks(&old, &blocks("# Title\n\none\n\nnew\n\ntwo\n\nthree\n")), (1..2, 2));
        assert_eq!(changed_blocks(&old, &blocks("# Title\n\none\n\ntwo\n")), (2..4, 1));
        assert_eq!(changed_blocks(&[], &old), (0..0, 4));
        assert_eq!(changed_blocks(&old, &[]), (0..4, 0));
        // Applying the answer to a list of that length always gives the new length.
        for new in [blocks("x\n"), blocks("# Title\n\nthree\n"), blocks("one\n\none\n\none\n\none\n\none\n")] {
            let (range, count) = changed_blocks(&old, &new);
            assert!(range.start <= range.end && range.end <= old.len());
            assert_eq!(old.len() - range.len() + count, new.len());
        }
    }

    #[test]
    fn code_scroll_stays_within_the_long_line() {
        let shift = |offset, delta| super::code_scroll_x(gpui::px(offset), gpui::px(delta), gpui::px(100.));
        assert_eq!(shift(0., -30.), gpui::px(-30.));
        assert_eq!(shift(-30., -90.), gpui::px(-100.));
        assert_eq!(shift(-30., 50.), gpui::px(0.));
    }

    use super::*;
    use editor::Buffer;

    #[test]
    fn find_searches_the_rendered_text_not_the_markdown() {
        let blocks = markdown::parse_with_sources("# Title **bold**\n\nBody `code` and title\n\n| a | title |\n|---|---|\n").0;
        let query = Query::new("title", false, false, false).unwrap();
        let found = find_matches(&blocks, &query);
        assert_eq!(found.iter().map(|(b, _)| *b).collect::<Vec<_>>(), vec![0, 1, 2]);
        // Markdown markup is not included: "bold" is searched without `**`.
        let bold = Query::new("Title bold", true, false, false).unwrap();
        assert_eq!(find_matches(&blocks, &bold), vec![(0, 0..10)]);
    }

    #[test]
    fn double_click_selects_the_word_under_the_mouse() {
        let text = "test world_wide, café!";
        assert_eq!(&text[word_at(text, 7)], "world_wide");
        assert_eq!(&text[word_at(text, 0)], "test");
        assert_eq!(&text[word_at(text, 4)], "test");
        // Safe in the middle of a multibyte character too.
        assert_eq!(&text[word_at(text, 20)], "café");
        assert_eq!(&text[word_at(text, 16)], " ");
        assert_eq!(&"final"[word_at("final", 5)], "final");
        assert_eq!(word_at("", 0), 0..0);
    }

    #[test]
    fn table_cell_offsets_match_the_copied_text() {
        let blocks = markdown::parse_with_sources("| a | bb |\n|---|---|\n| ccc | d |\n").0;
        let Block::Table(rows) = &blocks[0] else { panic!("not a table: {blocks:?}") };
        let text = plain(&blocks[0]);
        let mut at = 0;
        for row in rows {
            for cell in row {
                assert_eq!(&text[at..at + cell.text.len()], cell.text);
                at += cell.text.len() + 1;
            }
        }
        // Selection from the second cell of the first row to the first cell of the second row.
        assert_eq!(selected_range(((0, 2), (0, 8)), 0, text.len()).map(|r| &text[r]), Some("bb\nccc"));
    }

    #[test]
    fn code_blocks_take_scopes_from_the_markdown_source() {
        let md = "# Á é\n\n```rust\nfn main() {}\n```\n\n> ```rust\n> fn x() {}\n> fn y() {}\n> ```\n";
        let editor = Editor::new(Buffer::from_text(md), Some("a.md".into()));
        let (blocks, sources) = markdown::parse_with_sources(md);
        let Block::Code { text, .. } = &blocks[1] else { panic!("{blocks:?}") };
        let spans = code_highlights(md, &blocks[1], &sources[1], &editor);
        assert!(spans.iter().any(|(r, s)| &text[r.clone()] == "fn" && s.starts_with("source.rust")), "{spans:?}");
        // Contents of a block inside a quote are not contiguous in the source (lines prefixed with `>`): no colors.
        assert!(code_highlights(md, &blocks[2], &sources[2], &editor).is_empty());
    }

    #[test]
    fn selection_spans_blocks_in_either_direction() {
        let sel = ((1, 3), (3, 2));
        assert_eq!(selected_range(sel, 0, 10), None);
        assert_eq!(selected_range(sel, 1, 10), Some(3..10));
        assert_eq!(selected_range(sel, 2, 10), Some(0..10), "a block in the middle is fully selected");
        assert_eq!(selected_range(sel, 3, 10), Some(0..2));
        assert_eq!(selected_range(((3, 2), (1, 3)), 1, 10), Some(3..10), "dragging upward");
        assert_eq!(selected_range(((2, 4), (2, 1)), 2, 10), Some(1..4));
        assert_eq!(selected_range(((2, 4), (2, 4)), 2, 10), None, "click without drag");
        let table = Block::Table(vec![vec![Inline { text: "A".into(), ..Default::default() }, Inline { text: "B".into(), ..Default::default() }]]);
        assert_eq!(plain(&table), "A\tB");
    }

    #[test]
    fn svg_images_are_drawn_at_the_width_shown() {
        let draw = |w: u32, h: u32| {
            let svg = format!("<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}'><rect width='9' height='9'/></svg>");
            let (_, _, _, image) = futures::executor::block_on(draw_svg(gpui::SvgRenderer::new(Arc::new(())), None, svg, |dims| shown_scale(dims, 700., 1.25))).unwrap();
            (image.size(0).width.0, image.size(0).height.0)
        };
        assert_eq!(draw(3500, 1000), (875, 250), "a wide diagram is drawn at the column width, not shrunk by the GPU");
        assert_eq!(draw(100, 2000), (125, 2500), "one that fits keeps its size, however tall");
        assert!(may_be_svg(Path::new("a/B.SVG")) && may_be_svg(&remote_image_path("https://img.shields.io/badge/x").unwrap()));
        assert!(!may_be_svg(Path::new("a.png")));
    }

    #[test]
    fn only_https_images_are_cached() {
        let a = remote_image_path("https://img.shields.io/badge/x.svg?style=flat").unwrap();
        assert_eq!(a.extension().unwrap(), "svg");
        assert_eq!(remote_image_path("https://img.shields.io/badge/x"), remote_image_path("https://img.shields.io/badge/x"));
        assert_ne!(remote_image_path("https://a.io/1.png"), remote_image_path("https://a.io/2.png"));
        assert_eq!(remote_image_path("https://a.io/b").unwrap().extension().unwrap(), "img");
        assert!(remote_image_path("http://a.io/1.png").is_none());
        assert!(remote_image_path("img/a.png").is_none());
    }
}
