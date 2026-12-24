//! Problems panel: all language server diagnostics (error, warning, info) grouped per
//! file, plus F8/Shift+F8 to jump to the next/previous problem across all files.
//! File groups can be collapsed and the list can be filtered by text (message, source, or path).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use gpui::{AnyElement, Context, MouseButton, SharedString, Window, div, prelude::*, px, uniform_list};
use serde_json::Value;

use super::Workspace;
use super::chrome::{MenuEntry, item};
use super::context_menu::{Target, copy_item};
use super::panel::PanelTab;
use super::peek::Row;
use crate::icons::{Icon, file_icon, icon};

const ROW_HEIGHT: f32 = 22.;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Problem {
    pub(super) path: PathBuf,
    /// 1 error, 2 warning, 3 info (hints don't go in the panel, like VS Code).
    severity: u64,
    message: String,
    /// `source(code)`, e.g. `rustc(E0308)`.
    source: String,
    /// LSP start position (0-based, UTF-16 column).
    line: u64,
    character: u64,
    /// Raw LSP range, for opening its location.
    range: Value,
}

/// Raw diagnostics per file → Problems list, sorted by path then position.
pub(super) fn problems(all: &HashMap<PathBuf, Value>) -> Vec<Problem> {
    let mut out: Vec<Problem> = all
        .iter()
        .flat_map(|(path, raw)| raw.as_array().into_iter().flatten().map(move |d| (path, d)))
        .filter_map(|(path, d)| {
            let severity = d["severity"].as_u64().unwrap_or(1);
            if severity > 3 {
                return None;
            }
            Some(Problem {
                path: path.clone(),
                severity,
                message: d["message"].as_str()?.to_string(),
                source: source_label(d),
                line: d["range"]["start"]["line"].as_u64()?,
                character: d["range"]["start"]["character"].as_u64()?,
                range: d["range"].clone(),
            })
        })
        .collect();
    out.sort_by(|a, b| (&a.path, a.line, a.character).cmp(&(&b.path, b.line, b.character)));
    out
}

/// LSP diagnostic source and code as `source(code)`, e.g. `rustc(E0308)`; empty if absent.
pub(super) fn source_label(d: &Value) -> String {
    let code = match &d["code"] {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    match (d["source"].as_str(), code) {
        (Some(s), Some(c)) => format!("{s}({c})"),
        (Some(s), None) => s.to_string(),
        (None, Some(c)) => c,
        (None, None) => String::new(),
    }
}

/// The problem after (or before, `forward = false`) LSP position `(line, character)` in `path`,
/// wrapping around to the other end of the list. `problems` is already sorted.
fn next_problem<'a>(problems: &'a [Problem], path: &Path, line: u64, character: u64, forward: bool) -> Option<&'a Problem> {
    let here = (path, line, character);
    let key = |p: &'a Problem| (p.path.as_path(), p.line, p.character);
    match forward {
        true => problems.iter().find(|p| key(p) > here).or(problems.first()),
        false => problems.iter().rev().find(|p| key(p) < here).or(problems.last()),
    }
}

/// Panel rows: a header per file (number of problems passing `filter`) then its problems, except
/// files whose group is collapsed. `filter` is matched case-insensitively against message, source, and path.
fn problem_rows(problems: &[Problem], filter: &str, collapsed: &HashSet<PathBuf>) -> Vec<Row> {
    let needle = filter.trim().to_lowercase();
    let keep = |p: &Problem| {
        needle.is_empty()
            || [p.message.as_str(), p.source.as_str(), &p.path.to_string_lossy()].iter().any(|t| t.to_lowercase().contains(&needle))
    };
    let kept: Vec<usize> = (0..problems.len()).filter(|&i| keep(&problems[i])).collect();
    let mut out = Vec::new();
    for group in kept.chunk_by(|&a, &b| problems[a].path == problems[b].path) {
        let path = &problems[group[0]].path;
        out.push(Row::File(path.clone(), group.len()));
        if !collapsed.contains(path) {
            out.extend(group.iter().map(|&i| Row::Item(i)));
        }
    }
    out
}

/// Icon and theme color key per severity.
fn severity_icon(severity: u64) -> (Icon, &'static str) {
    match severity {
        1 => (Icon::CircleX, "editorError.foreground"),
        2 => (Icon::Warning, "editorWarning.foreground"),
        _ => (Icon::Info, "editorInfo.foreground"),
    }
}

impl Workspace {
    /// Ctrl+Shift+M: show the Problems panel, or hide it if already shown.
    pub(super) fn toggle_problems(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel.visible && self.panel.tab == PanelTab::Problems {
            self.toggle_panel(window, cx);
        } else {
            self.show_panel(PanelTab::Problems, window, cx);
        }
    }

    /// F8 / Shift+F8: go to the next/previous problem (across files) and show its message.
    pub(super) fn go_to_problem(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let here = self.active_view().and_then(|view| {
            let v = view.read(cx);
            let (line, character) = v.editor.buffer().offset_to_utf16(v.editor.primary().head);
            Some((v.editor.path()?, line as u64, character as u64))
        });
        let (path, line, character) = here.unwrap_or_default();
        let Some(p) = next_problem(&self.lsp.problems, &path, line, character, forward) else {
            return self.show_message("No problems have been detected in the workspace.".into(), cx);
        };
        let (path, range) = (p.path.clone(), p.range.clone());
        self.open_highlighted_location(path, &range, window, cx);
        if let Some(view) = self.active_view() {
            view.update(cx, |v, cx| {
                let head = v.editor.primary().head;
                v.show_hover(head, None, cx);
            });
        }
    }

    /// Collapse all groups, or expand all if they are all already collapsed.
    pub(super) fn toggle_all_problem_groups(&mut self, cx: &mut Context<Self>) {
        let all: HashSet<PathBuf> = self.lsp.problems.iter().map(|p| p.path.clone()).collect();
        self.panel.collapsed = if all.is_subset(&self.panel.collapsed) { HashSet::new() } else { all };
        cx.notify();
    }

    /// Context menu for a single problem.
    pub(super) fn problem_menu(&self, p: &Problem) -> Vec<MenuEntry> {
        let root = self.project.as_ref().map(|p| p.root.clone()).unwrap_or_default();
        let rel = p.path.strip_prefix(&root).unwrap_or(&p.path).display().to_string();
        let severity = match p.severity {
            1 => "Error",
            2 => "Warning",
            _ => "Info",
        };
        let source = if p.source.is_empty() { String::new() } else { format!(" [{}]", p.source) };
        let full = format!("{rel}:{}:{}: {severity}: {}{source}", p.line + 1, p.character + 1, p.message);
        let go = |quick_fix: bool| {
            let (path, range) = (p.path.clone(), p.range.clone());
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.focus_active(window, cx);
                this.open_highlighted_location(path.clone(), &range, window, cx);
                if quick_fix {
                    this.quick_fix(window, cx);
                }
            }
        };
        vec![
            item("Go to Problem", None, go(false)),
            item("Quick Fix…", None, go(true)),
            None,
            copy_item("Copy", full),
            copy_item("Copy Message", p.message.clone()),
        ]
    }

    /// Context menu for a file heading in Problems.
    pub(super) fn problem_file_menu(&self, path: &Path) -> Vec<MenuEntry> {
        let mut entries = vec![item("Open File", None, {
            let path = path.to_path_buf();
            move |this, window, cx| this.open_path(path.clone(), window, cx)
        })];
        entries.push(None);
        entries.extend(self.path_items(path));
        entries.extend([
            None,
            item("Collapse All", None, |this, _, cx| {
                this.panel.collapsed = this.lsp.problems.iter().map(|p| p.path.clone()).collect();
                cx.notify();
            }),
            item("Expand All", None, |this, _, cx| {
                this.panel.collapsed.clear();
                cx.notify();
            }),
        ]);
        entries
    }

    pub(super) fn render_problems(&self, cx: &Context<Self>) -> AnyElement {
        let problems = &self.lsp.problems;
        if problems.is_empty() {
            return div()
                .flex_1()
                .px_3()
                .text_size(px(12.))
                .text_color(self.color("descriptionForeground"))
                .child("No problems have been detected in the workspace.")
                .into_any_element();
        }
        let filter = self.panel.problems_filter.read(cx).text();
        let count = problem_rows(problems, &filter, &self.panel.collapsed).len();
        if count == 0 {
            return div()
                .flex_1()
                .px_3()
                .text_size(px(12.))
                .text_color(self.color("descriptionForeground"))
                .child("No results found with provided filter criteria.")
                .into_any_element();
        }
        uniform_list(
            "problems-list",
            count,
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let problems = &this.lsp.problems;
                // ponytail: rows recomputed every frame (O(n)); store them in `Lsp` if the list has thousands.
                let filter = this.panel.problems_filter.read(cx).text();
                let rows = problem_rows(problems, &filter, &this.panel.collapsed);
                let root = this.project.as_ref().map(|p| p.root.clone()).unwrap_or_default();
                let muted = this.color("descriptionForeground");
                let hover = this.color("list.hoverBackground");
                range
                    .filter_map(|i| Some((i, rows.get(i)?)))
                    .map(|(i, row)| match row {
                        Row::File(path, count) => {
                            let folded = this.panel.collapsed.contains(path);
                            let toggle = path.clone();
                            let menu_path = path.clone();
                            let rel = path.strip_prefix(&root).unwrap_or(path);
                            let glyph = file_icon(rel);
                            let name = rel.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                            let dir = rel.parent().map_or_else(String::new, |d| d.display().to_string());
                            div()
                                .id(i)
                                .h(px(ROW_HEIGHT))
                                .px_2()
                                .flex()
                                .items_center()
                                .gap_1()
                                .whitespace_nowrap()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .child(icon(if folded { Icon::ChevronRight } else { Icon::ChevronDown }, 14., muted))
                                .child(glyph.element(14.))
                                .child(div().flex_none().child(name))
                                .child(div().text_color(muted).child(dir))
                                .child(
                                    div()
                                        .ml_1()
                                        .px(px(6.))
                                        .rounded_full()
                                        .text_size(px(11.))
                                        .bg(this.color("badge.background"))
                                        .text_color(this.color("badge.foreground"))
                                        .child(count.to_string()),
                                )
                                .on_mouse_down(MouseButton::Right, cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                                    this.open_context_menu(Target::ProblemFile(menu_path.clone()), e.position, cx)
                                }))
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| {
                                    if !this.panel.collapsed.remove(&toggle) {
                                        this.panel.collapsed.insert(toggle.clone());
                                    }
                                    cx.notify();
                                }))
                                .into_any_element()
                        }
                        Row::Item(n) => {
                            let p = &problems[*n];
                            let (glyph, color) = severity_icon(p.severity);
                            let first = p.message.lines().next().unwrap_or_default().to_string();
                            let (path, range) = (p.path.clone(), p.range.clone());
                            let menu_problem = p.clone();
                            div()
                                .id(i)
                                .h(px(ROW_HEIGHT))
                                .pl(px(44.))
                                .pr_2()
                                .flex()
                                .items_center()
                                .gap_2()
                                .whitespace_nowrap()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .child(icon(glyph, 14., this.color(color)))
                                .child(div().min_w_0().truncate().child(first))
                                .when(!p.source.is_empty(), |d| d.child(div().flex_none().text_color(muted).child(p.source.clone())))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(muted)
                                        .child(format!("[Ln {}, Col {}]", p.line + 1, p.character + 1)),
                                )
                                .tooltip(this.tooltip(SharedString::from(p.message.clone()).into()))
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                                    this.focus_active(window, cx);
                                    this.open_highlighted_location(path.clone(), &range, window, cx);
                                }))
                                .on_mouse_down(MouseButton::Right, cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                                    this.open_context_menu(Target::Problem(menu_problem.clone()), e.position, cx)
                                }))
                                .into_any_element()
                        }
                    })
                    .collect()
            }),
        )
        .flex_1()
        .min_h_0()
        .text_size(px(12.))
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn diag(line: u64, character: u64, severity: u64) -> Value {
        let at = json!({"line": line, "character": character});
        json!({"range": {"start": at, "end": at}, "severity": severity, "message": "m", "source": "rustc", "code": "E1"})
    }

    #[test]
    fn problems_sorted_and_navigated_across_files() {
        let all = HashMap::from([
            (PathBuf::from("b.rs"), json!([diag(9, 0, 1), diag(2, 4, 2), diag(5, 0, 4)])),
            (PathBuf::from("a.rs"), json!([diag(3, 1, 3)])),
            (PathBuf::from("c.rs"), json!([])),
        ]);
        let list = problems(&all);
        let at: Vec<(&str, u64)> = list.iter().map(|p| (p.path.to_str().unwrap(), p.line)).collect();
        assert_eq!(at, [("a.rs", 3), ("b.rs", 2), ("b.rs", 9)], "hints dropped, sorted by path then position");
        assert_eq!(list[0].source, "rustc(E1)");
        let none = HashSet::new();
        assert_eq!(problem_rows(&list, "", &none), [Row::File("a.rs".into(), 1), Row::Item(0), Row::File("b.rs".into(), 2), Row::Item(1), Row::Item(2)]);
        let folded = HashSet::from([PathBuf::from("b.rs")]);
        assert_eq!(problem_rows(&list, "", &folded), [Row::File("a.rs".into(), 1), Row::Item(0), Row::File("b.rs".into(), 2)]);
        assert_eq!(problem_rows(&list, " B.RS", &none), [Row::File("b.rs".into(), 2), Row::Item(1), Row::Item(2)], "path, case-insensitive");
        assert_eq!(problem_rows(&list, "rustc(e1)", &none).len(), 5, "source");
        assert!(problem_rows(&list, "zzz", &none).is_empty());

        let next = |path: &str, line, ch, fwd| next_problem(&list, Path::new(path), line, ch, fwd).map(|p| (p.path.to_str().unwrap(), p.line));
        assert_eq!(next("b.rs", 2, 4, true), Some(("b.rs", 9)), "position right at a problem: move to the next");
        assert_eq!(next("b.rs", 9, 0, true), Some(("a.rs", 3)), "wraps to the start");
        assert_eq!(next("a.rs", 0, 0, false), Some(("b.rs", 9)), "backward wraps to the end");
        assert_eq!(next("b.rs", 5, 0, false), Some(("b.rs", 2)));
        assert_eq!(next("", 0, 0, true), Some(("a.rs", 3)), "no active file: first problem");
        assert_eq!(next_problem(&[], Path::new("a.rs"), 0, 0, true), None);
    }
}
