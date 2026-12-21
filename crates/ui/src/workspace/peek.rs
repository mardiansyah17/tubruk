//! Peek: language server result locations (references, implementations, multiple definitions) in a panel
//! floating right below the cursor line. Left: code preview of the selected location (selected line in
//! the middle). Right: list per file. ↑/↓ select, Enter / double-click / clicking the preview opens,
//! Esc or clicking outside closes. Similar to JetBrains "Show Usages".
// ponytail: the panel covers the lines below the cursor instead of pushing them down like VS Code's peek;
// a real insertion needs variable-height lines in `EditorView` (layout, scroll, hit-test).

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;

use editor::{Buffer, Editor};
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, FontWeight, IntoElement, MouseButton, MouseDownEvent, ScrollStrategy,
    UniformListScrollHandle, Window, anchored, deferred, div, prelude::*, px, uniform_list,
};
use serde_json::Value;

use super::Workspace;
use super::language::navigation_range;
use crate::EditorView;
use crate::editor_view::{CollapseCursors, EditorEvent, MoveDown, MoveUp, Newline};
use crate::icons::{Icon, file_icon, icon};

const HEIGHT: f32 = 300.;
const ROW_HEIGHT: f32 = 22.;
const LIST_WIDTH: f32 = 340.;

pub(super) struct Peek {
    /// Editor where the peek was opened; the peek closes when this editor is no longer active.
    pub(super) source: Entity<EditorView>,
    title: &'static str,
    highlight_destination: bool,
    items: Vec<PeekItem>,
    rows: Vec<Row>,
    /// Index into `items`.
    selected: usize,
    /// Preview of the selected location's file (reused as long as the file is the same).
    preview: Option<(PathBuf, Entity<EditorView>)>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
}

#[derive(Debug, PartialEq)]
struct PeekItem {
    path: PathBuf,
    /// Raw LSP range.
    range: Value,
    line: usize,
    text: String,
}

#[derive(Debug, PartialEq)]
pub(super) enum Row {
    /// File title and its number of locations.
    File(PathBuf, usize),
    Item(usize),
}

/// List rows: each file followed by its items. `items` is already sorted by path (also used by
/// the Problems panel).
pub(super) fn rows<T>(items: &[T], path: impl Fn(&T) -> &PathBuf) -> Vec<Row> {
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i == 0 || path(&items[i - 1]) != path(item) {
            let count = items[i..].iter().take_while(|x| path(x) == path(item)).count();
            out.push(Row::File(path(item).clone(), count));
        }
        out.push(Row::Item(i));
    }
    out
}

/// Sorts by file then position, dropping duplicate locations.
fn sort_items(items: &mut Vec<PeekItem>) {
    let key = |i: &PeekItem| (i.path.clone(), i.line, i.range["start"]["character"].as_u64());
    items.sort_by_key(key);
    items.dedup_by(|a, b| a.path == b.path && a.range == b.range);
}

impl Workspace {
    /// Text of the start line of each LSP location: from the tab that has the file open, otherwise from disk.
    // ponytail: files that aren't open are read synchronously on the UI thread, once per file; move to the
    // background executor if locations are spread across thousands of files.
    pub(super) fn location_lines(&self, locations: &[(PathBuf, Value)], cx: &App) -> Vec<String> {
        let views = self.views();
        let mut disk: HashMap<PathBuf, Vec<String>> = HashMap::new();
        locations
            .iter()
            .map(|(path, range)| {
                let line = range["start"]["line"].as_u64().unwrap_or(0) as usize;
                match views.iter().find(|v| v.read(cx).editor.path().as_deref() == Some(path)) {
                    Some(v) => {
                        let buffer = v.read(cx).editor.buffer();
                        if line < buffer.len_lines() { buffer.line(line) } else { String::new() }
                    }
                    None => disk
                        .entry(path.clone())
                        .or_insert_with(|| std::fs::read_to_string(path).map(|t| t.lines().map(str::to_string).collect()).unwrap_or_default())
                        .get(line)
                        .cloned()
                        .unwrap_or_default(),
                }
            })
            .collect()
    }

    /// Shows `locations` in the active editor's peek. A location on the cursor line (usually
    /// the symbol itself) is selected first.
    pub(super) fn show_peek(
        &mut self,
        title: &'static str,
        locations: Vec<(PathBuf, Value)>,
        highlight_destination: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.active_view() else { return };
        let texts = self.location_lines(&locations, cx);
        let mut items: Vec<PeekItem> = locations
            .into_iter()
            .zip(texts)
            .map(|((path, range), text)| {
                let line = range["start"]["line"].as_u64().unwrap_or(0) as usize;
                PeekItem { path, range, line, text: text.trim().chars().take(200).collect() }
            })
            .collect();
        sort_items(&mut items);
        if items.is_empty() {
            return;
        }
        let (here, line) = {
            let editor = &source.read(cx).editor;
            (editor.path(), editor.buffer().char_to_line(editor.primary().head))
        };
        let selected = items.iter().position(|i| here.as_ref() == Some(&i.path) && i.line == line).unwrap_or(0);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.peek = Some(Peek {
            source,
            title,
            highlight_destination,
            rows: rows(&items, |i| &i.path),
            items,
            selected,
            preview: None,
            focus,
            scroll: UniformListScrollHandle::new(),
        });
        self.update_peek_preview(cx);
    }

    /// Preview of the selected location: an open file shares its document with its tab (own
    /// selection), otherwise it's read from disk.
    fn update_peek_preview(&mut self, cx: &mut Context<Self>) {
        let Some(p) = &self.peek else { return };
        let item = &p.items[p.selected];
        let (path, range) = (item.path.clone(), item.range.clone());
        let row = p.rows.iter().position(|r| *r == Row::Item(p.selected));
        let reuse = p.preview.as_ref().filter(|(shown, _)| *shown == path).map(|(_, v)| v.clone());
        let preview = match reuse {
            Some(view) => view,
            None => {
                let open = self.views().into_iter().find(|v| v.read(cx).editor.path().as_deref() == Some(&path));
                let editor = match open {
                    Some(v) => v.read(cx).editor.new_view(),
                    None => {
                        let text = std::fs::read_to_string(&path).unwrap_or_default();
                        Editor::new(Buffer::from_text(&text), Some(path.clone()))
                    }
                };
                let mut settings = self.settings.clone();
                // The selected line is always in the middle of the preview.
                settings.cursor_surrounding_lines = 1000;
                settings.minimap = false;
                let theme = self.theme.clone();
                let view = cx.new(|cx| EditorView::new(editor, &settings, &theme, cx));
                // The preview isn't the active tab, so the editor menu's language server commands don't
                // apply here; an edit menu like inputs is enough.
                cx.subscribe(&view, |this, _, event, cx| {
                    if let EditorEvent::ContextMenu(position, _) = event {
                        this.open_context_menu(super::context_menu::Target::Input, *position, cx);
                    }
                })
                .detach();
                view
            }
        };
        preview.update(cx, |v, cx| {
            let target = navigation_range(&v.editor.buffer(), &range);
            if let Some(target) = target {
                v.select_peek_target(target, cx);
            }
        });
        if let Some(p) = &mut self.peek {
            p.preview = Some((path, preview));
            if let Some(row) = row {
                p.scroll.scroll_to_item(row, ScrollStrategy::Center);
            }
        }
        cx.notify();
    }

    fn select_peek(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(p) = &mut self.peek else { return };
        let index = index.min(p.items.len() - 1);
        if p.selected == index { return }
        p.selected = index;
        self.update_peek_preview(cx);
    }

    fn move_peek(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(p) = &self.peek else { return };
        let index = (p.selected as isize + delta).rem_euclid(p.items.len() as isize) as usize;
        self.select_peek(index, cx);
    }

    /// Opens location `index` (default the selected one) in its tab and closes the peek.
    fn confirm_peek(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut p) = self.peek.take() else { return };
        let item = p.items.swap_remove(index.unwrap_or(p.selected));
        self.focus_active(window, cx);
        if p.highlight_destination {
            self.open_highlighted_location(item.path, &item.range, window, cx);
        } else {
            self.open_location(item.path, &item.range, window, cx);
        }
    }

    pub(super) fn close_peek(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.peek.take().is_some() {
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    pub(super) fn render_peek(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let p = self.peek.as_ref()?;
        let (origin, width) = p.source.read(cx).peek_anchor()?;
        let (_, preview) = p.preview.as_ref()?;
        let root = self.project.as_ref().map(|p| p.root.clone()).unwrap_or_default();
        let muted = self.color("descriptionForeground");
        let border = self.color("widget.border");
        let accent = self.color("focusBorder");
        let selected = &p.items[p.selected];
        let rel = |path: &PathBuf| path.strip_prefix(&root).unwrap_or(path).to_path_buf();

        let list = uniform_list(
            "peek-rows",
            p.rows.len(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                let Some(p) = &this.peek else { return Vec::new() };
                let root = this.project.as_ref().map(|p| p.root.clone()).unwrap_or_default();
                let muted = this.color("descriptionForeground");
                let hover = this.color("list.hoverBackground");
                range
                    .map(|i| match &p.rows[i] {
                        Row::File(path, count) => {
                            let rel = path.strip_prefix(&root).unwrap_or(path);
                            let glyph = file_icon(rel);
                            let name = rel.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                            let dir = rel.parent().map_or_else(String::new, |d| d.display().to_string());
                            div()
                                .id(i)
                                .w_full()
                                .h(px(ROW_HEIGHT))
                                .px_2()
                                .flex()
                                .items_center()
                                .gap_1()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(glyph.element(14.))
                                .child(div().flex_none().child(name))
                                .child(div().flex_1().min_w_0().truncate().text_color(muted).child(dir))
                                .child(div().flex_none().text_color(muted).child(count.to_string()))
                                .into_any_element()
                        }
                        Row::Item(n) => {
                            let n = *n;
                            let item = &p.items[n];
                            div()
                                .id(i)
                                .w_full()
                                .h(px(ROW_HEIGHT))
                                .pl(px(26.))
                                .pr_2()
                                .flex()
                                .items_center()
                                .gap_2()
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .cursor_pointer()
                                .map(|d| match n == p.selected {
                                    true => d
                                        .bg(this.color("list.activeSelectionBackground"))
                                        .text_color(this.color("list.activeSelectionForeground")),
                                    false => d.hover(move |s| s.bg(hover)),
                                })
                                .child(div().flex_none().w(px(36.)).text_color(muted).child((item.line + 1).to_string()))
                                .child(div().flex_1().min_w_0().truncate().child(item.text.clone()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        match e.click_count >= 2 {
                                            true => this.confirm_peek(Some(n), window, cx),
                                            false => this.select_peek(n, cx),
                                        }
                                    }),
                                )
                                .into_any_element()
                        }
                    })
                    .collect()
            }),
        )
        .track_scroll(&p.scroll)
        .size_full();

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(28.))
            .px_3()
            .border_b_1()
            .border_color(border)
            .bg(self.color("editorWidget.background"))
            .text_size(px(12.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(p.title))
            .child(div().text_color(muted).child(format!("{}:{}", rel(&selected.path).display(), selected.line + 1)))
            .child(div().flex_1())
            .child(div().text_color(muted).child(match p.items.len() {
                1 => "1 result".to_string(),
                n => format!("{n} results"),
            }))
            .child(
                div()
                    .id("peek-close")
                    .cursor_pointer()
                    .rounded_sm()
                    .hover(|d| d.bg(self.color("list.hoverBackground")))
                    .child(icon(Icon::X, 14., muted))
                    .on_click(cx.listener(|this, _, window, cx| this.close_peek(window, cx))),
            );
        let body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .child(preview.clone())
                    // The preview is view-only (scrolling still works): a click opens its location.
                    .child(div().absolute().top_0().left_0().size_full().cursor_pointer().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.confirm_peek(None, window, cx)
                        }),
                    )),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(LIST_WIDTH))
                    .h_full()
                    .py_1()
                    .border_l_1()
                    .border_color(border)
                    .bg(self.color("editorWidget.background"))
                    .text_size(px(12.))
                    .child(list),
            );
        let panel = div()
            .id("peek")
            .key_context("Peek")
            .track_focus(&p.focus)
            .occlude()
            .relative()
            .child(crate::pets::solid("peek"))
            .w(width)
            .h(px(HEIGHT))
            .flex()
            .flex_col()
            .overflow_hidden()
            .border_y_2()
            .border_color(accent)
            .bg(self.color("editor.background"))
            .text_color(self.color("foreground"))
            .text_size(px(13.))
            .shadow_lg()
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_peek(-1, cx)))
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_peek(1, cx)))
            .on_action(cx.listener(|this, _: &Newline, window, cx| this.confirm_peek(None, window, cx)))
            .on_action(cx.listener(|this, _: &CollapseCursors, window, cx| this.close_peek(window, cx)))
            // A click in the preview's right-click menu (possibly outside this panel) is not a click outside the peek.
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                if !this.menu_open.get() {
                    this.close_peek(window, cx)
                }
            }))
            .child(header)
            .child(body);
        Some(deferred(anchored().position(origin).snap_to_window().child(panel)).with_priority(1).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(path: &str, line: usize, character: u64) -> PeekItem {
        let range = json!({"start": {"line": line, "character": character}, "end": {"line": line, "character": character + 1}});
        PeekItem { path: path.into(), range, line, text: String::new() }
    }

    #[test]
    fn items_are_sorted_deduped_and_grouped_per_file() {
        let mut items = vec![item("b.rs", 3, 0), item("a.rs", 9, 2), item("a.rs", 1, 0), item("a.rs", 9, 2)];
        sort_items(&mut items);
        let order: Vec<_> = items.iter().map(|i| (i.path.to_str().unwrap(), i.line)).collect();
        assert_eq!(order, [("a.rs", 1), ("a.rs", 9), ("b.rs", 3)], "duplicate locations dropped");
        assert_eq!(rows(&items, |i| &i.path), [Row::File("a.rs".into(), 2), Row::Item(0), Row::Item(1), Row::File("b.rs".into(), 1), Row::Item(2)]);
    }
}
