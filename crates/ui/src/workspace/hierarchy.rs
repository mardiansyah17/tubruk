//! Call hierarchy and type hierarchy: a tree of "called by"/"calls" or
//! supertypes/subtypes of the symbol at the cursor, in the sidebar. Each node expands per level (a new LSP
//! request per node), and the direction can be flipped with the same root.

use std::path::PathBuf;

use gpui::{AnyElement, Context, MouseButton, SharedString, Window, div, prelude::*, px, uniform_list};
use serde_json::{Value, json};

use super::Workspace;
use super::chrome::{MenuEntry, item};
use super::context_menu::{Target, copy_item};
use super::picker::symbol_icon;
use super::sidebar::SidebarView;
use crate::icons::{Icon, icon};

const ROW_HEIGHT: f32 = 22.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum HierarchyKind {
    Call,
    Type,
}

impl HierarchyKind {
    /// Child requests of a node: (the "upward" direction = callers/supertypes, the opposite direction).
    fn method(self, up: bool) -> &'static str {
        match (self, up) {
            (Self::Call, true) => "callHierarchy/incomingCalls",
            (Self::Call, false) => "callHierarchy/outgoingCalls",
            (Self::Type, true) => "typeHierarchy/supertypes",
            (Self::Type, false) => "typeHierarchy/subtypes",
        }
    }
}

/// One tree row (the tree is stored flat, in display order, with depth).
#[derive(Clone, Debug, PartialEq)]
struct Node {
    /// `CallHierarchyItem` / `TypeHierarchyItem`.
    item: Value,
    depth: usize,
    /// `None`: children not requested yet; `Some(false)`: being requested; `Some(true)`: expanded.
    expanded: Option<bool>,
    /// Children were requested and turned out empty.
    leaf: bool,
}

pub(super) struct Hierarchy {
    kind: HierarchyKind,
    /// Document the tree was created in: child requests are sent to its server.
    source: PathBuf,
    /// Callers/supertypes (`true`) or callees/subtypes.
    up: bool,
    nodes: Vec<Node>,
}

/// Child request result → child items. `incomingCalls` wraps them in `from`, `outgoingCalls`
/// in `to`; type hierarchy returns items directly.
fn child_items(result: &Value) -> Vec<Value> {
    result
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| c.get("from").or(c.get("to")).unwrap_or(c).clone())
        .collect()
}

/// Insert `children` under node `i` (which becomes expanded, or a leaf if empty).
fn insert_children(nodes: &mut Vec<Node>, i: usize, children: Vec<Value>) {
    let depth = nodes[i].depth + 1;
    nodes[i].leaf = children.is_empty();
    nodes[i].expanded = Some(true);
    let rows = children.into_iter().map(|item| Node { item, depth, expanded: None, leaf: false });
    nodes.splice(i + 1..i + 1, rows);
}

/// Collapse node `i`: drop all its descendants (expanding again = requested again).
fn collapse(nodes: &mut Vec<Node>, i: usize) {
    let depth = nodes[i].depth;
    let end = nodes[i + 1..].iter().position(|n| n.depth <= depth).map_or(nodes.len(), |p| i + 1 + p);
    nodes.drain(i + 1..end);
    nodes[i].expanded = None;
}

impl Workspace {
    /// Shift+Alt+H / Show Type Hierarchy: prepare the item for the symbol at the cursor, then show its tree
    /// with the root expanded one level.
    pub(super) fn show_hierarchy(&mut self, kind: HierarchyKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else { return };
        let (provider, prepare, label) = match kind {
            HierarchyKind::Call => ("callHierarchyProvider", "textDocument/prepareCallHierarchy", "call"),
            HierarchyKind::Type => ("typeHierarchyProvider", "textDocument/prepareTypeHierarchy", "type"),
        };
        self.sync_lsp(cx);
        if self.server_for(&view, Some(provider), cx).is_some_and(|s| s.client.capabilities().is_some() && !s.client.supports(provider)) {
            return self.show_message(format!("The language server does not support {label} hierarchy"), cx);
        }
        let Some(source) = view.read(cx).editor.path() else { return };
        let Some(request) = self.lsp_request(&view, prepare, json!({}), None, cx) else { return self.no_server(cx) };
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update_in(cx, |this, window, cx| {
                let Some(root) = result.ok().and_then(|r| r.as_array()?.first().cloned()) else {
                    return this.show_message(format!("No {label} hierarchy at this position"), cx);
                };
                let up = this.hierarchy.as_ref().filter(|h| h.kind == kind).is_none_or(|h| h.up);
                this.hierarchy = Some(Hierarchy { kind, source, up, nodes: vec![Node { item: root, depth: 0, expanded: None, leaf: false }] });
                this.show_sidebar(SidebarView::Hierarchy, cx);
                this.toggle_hierarchy_node(0, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Flip the tree's direction (callers ↔ callees, supertypes ↔ subtypes) with the same root.
    fn flip_hierarchy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(h) = &mut self.hierarchy else { return };
        h.up = !h.up;
        h.nodes.truncate(1);
        h.nodes[0].expanded = None;
        self.toggle_hierarchy_node(0, window, cx);
    }

    /// Make node `i` the new root with direction `up`, like Show Incoming/Outgoing Calls in
    /// VS Code's right-click menu.
    fn reroot_hierarchy(&mut self, i: usize, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(h) = &mut self.hierarchy else { return };
        let Some(node) = h.nodes.get(i) else { return };
        h.nodes = vec![Node { item: node.item.clone(), depth: 0, expanded: None, leaf: false }];
        h.up = up;
        self.toggle_hierarchy_node(0, window, cx);
    }

    /// Right-click menu for node `i` of the hierarchy tree.
    pub(super) fn hierarchy_menu(&self, i: usize) -> Vec<MenuEntry> {
        let Some((h, node)) = self.hierarchy.as_ref().and_then(|h| Some((h, h.nodes.get(i)?))) else { return Vec::new() };
        let path: Option<PathBuf> = node.item["uri"].as_str().and_then(lsp::uri_to_path);
        let mut entries = Vec::new();
        if let Some(path) = path.clone() {
            let range = node.item["selectionRange"].clone();
            entries.push(item("Go to Symbol", None, move |this, window, cx| {
                this.focus_active(window, cx);
                this.open_location(path.clone(), &range, window, cx);
            }));
        }
        if !node.leaf {
            let label = if node.expanded == Some(true) { "Collapse" } else { "Expand" };
            entries.push(item(label, None, move |this, window, cx| this.toggle_hierarchy_node(i, window, cx)));
        }
        let (up, down) = match h.kind {
            HierarchyKind::Call => ("Show Incoming Calls", "Show Outgoing Calls"),
            HierarchyKind::Type => ("Show Supertypes", "Show Subtypes"),
        };
        entries.extend([
            None,
            item(up, None, move |this, window, cx| this.reroot_hierarchy(i, true, window, cx)),
            item(down, None, move |this, window, cx| this.reroot_hierarchy(i, false, window, cx)),
            None,
            copy_item("Copy Name", node.item["name"].as_str().unwrap_or("").to_string()),
        ]);
        if let Some(path) = &path {
            entries.extend(self.path_items(path));
        }
        entries
    }

    /// Expand (request its children) or collapse node `i`.
    fn toggle_hierarchy_node(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(h) = &mut self.hierarchy else { return };
        let Some(node) = h.nodes.get(i) else { return };
        match node.expanded {
            Some(true) => {
                collapse(&mut h.nodes, i);
                return cx.notify();
            }
            Some(false) => return,
            None => {}
        }
        let (method, item, source) = (h.kind.method(h.up), node.item.clone(), h.source.clone());
        h.nodes[i].expanded = Some(false);
        // The `textDocument` added alongside is ignored by servers; what matters is which server.
        let Some(request) = self.lsp_request_path(&source, method, json!({"item": item.clone()})) else {
            if let Some(h) = &mut self.hierarchy {
                h.nodes[i].expanded = None;
            }
            return self.no_server(cx);
        };
        let item_key = Some(item);
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                // Tree replaced/flipped while waiting: the result is discarded.
                let Some(h) = &mut this.hierarchy else { return };
                if h.nodes.get(i).map(|n| &n.item) != item_key.as_ref() || h.nodes[i].expanded != Some(false) {
                    return;
                }
                match result {
                    Ok(r) => insert_children(&mut h.nodes, i, child_items(&r)),
                    Err(e) => {
                        h.nodes[i].expanded = None;
                        this.show_message(format!("Hierarchy request failed: {e}"), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(super) fn hierarchy_title(&self) -> &'static str {
        match self.hierarchy.as_ref().map(|h| (h.kind, h.up)) {
            Some((HierarchyKind::Type, true)) => "TYPE HIERARCHY: SUPERTYPES",
            Some((HierarchyKind::Type, false)) => "TYPE HIERARCHY: SUBTYPES",
            Some((HierarchyKind::Call, false)) => "CALL HIERARCHY: CALLS FROM",
            _ => "CALL HIERARCHY: CALLERS OF",
        }
    }

    pub(super) fn hierarchy_actions(&self, cx: &Context<Self>) -> Vec<gpui::Stateful<gpui::Div>> {
        let Some(h) = &self.hierarchy else { return Vec::new() };
        let tip = match (h.kind, h.up) {
            (HierarchyKind::Call, true) => "Show Outgoing Calls",
            (HierarchyKind::Call, false) => "Show Incoming Calls",
            (HierarchyKind::Type, true) => "Show Subtypes",
            (HierarchyKind::Type, false) => "Show Supertypes",
        };
        let glyph = if h.up { Icon::ArrowDown } else { Icon::ArrowUp };
        vec![self.icon_button("sb-hierarchy-flip", glyph, tip.into(), cx, |this, window, cx| this.flip_hierarchy(window, cx))]
    }

    pub(super) fn render_hierarchy(&self, cx: &Context<Self>) -> AnyElement {
        let Some(h) = &self.hierarchy else {
            return div()
                .px_4()
                .text_size(px(12.))
                .text_color(self.color("descriptionForeground"))
                .child("Place the cursor on a symbol and run Show Call Hierarchy or Show Type Hierarchy.")
                .into_any_element();
        };
        uniform_list(
            "hierarchy-list",
            h.nodes.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let Some(h) = &this.hierarchy else { return Vec::new() };
                let muted = this.color("descriptionForeground");
                let hover = this.color("list.hoverBackground");
                range
                    .filter_map(|i| Some((i, h.nodes.get(i)?)))
                    .map(|(i, node)| {
                        let item = &node.item;
                        let (glyph, color) = symbol_icon(item["kind"].as_u64().unwrap_or(0));
                        let name = item["name"].as_str().unwrap_or("").to_string();
                        let detail = item["detail"].as_str().unwrap_or("").to_string();
                        let chevron = match (node.expanded, node.leaf) {
                            (_, true) => None,
                            (Some(_), false) => Some(Icon::ChevronDown),
                            (None, false) => Some(Icon::ChevronRight),
                        };
                        let path: Option<PathBuf> = item["uri"].as_str().and_then(lsp::uri_to_path);
                        let file = path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let range = item["selectionRange"].clone();
                        div()
                            .id(i)
                            .h(px(ROW_HEIGHT))
                            .pl(px(8. + node.depth as f32 * 12.))
                            .pr_2()
                            .flex()
                            .items_center()
                            .gap_1()
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .child(
                                div()
                                    .id(("hierarchy-chevron", i))
                                    .w(px(16.))
                                    .flex_none()
                                    .when_some(chevron, |d, c| d.child(icon(c, 14., muted)))
                                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.toggle_hierarchy_node(i, window, cx);
                                    })),
                            )
                            .child(icon(glyph, 14., this.color(color)))
                            .child(div().flex_none().child(name))
                            .child(div().min_w_0().truncate().text_color(muted).child(if detail.is_empty() { file.clone() } else { format!("{detail} · {file}") }))
                            .tooltip(this.tooltip(SharedString::from(path.as_ref().map(|p| p.display().to_string()).unwrap_or_default()).into()))
                            .on_mouse_down(MouseButton::Right, cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                                this.open_context_menu(Target::Hierarchy(i), event.position, cx)
                            }))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                                if let Some(path) = path.clone() {
                                    this.focus_active(window, cx);
                                    this.open_location(path, &range, window, cx);
                                }
                                if event.click_count == 2 {
                                    this.toggle_hierarchy_node(i, window, cx);
                                }
                            }))
                            .into_any_element()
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
    use super::*;

    fn node(name: &str, depth: usize) -> Node {
        Node { item: json!({"name": name}), depth, expanded: None, leaf: false }
    }

    #[test]
    fn expands_and_collapses_flat_tree() {
        let calls = json!([{"from": {"name": "a"}, "fromRanges": []}, {"from": {"name": "b"}, "fromRanges": []}]);
        assert_eq!(child_items(&calls), [json!({"name": "a"}), json!({"name": "b"})]);
        assert_eq!(child_items(&json!([{"to": {"name": "c"}}])), [json!({"name": "c"})]);
        assert_eq!(child_items(&json!([{"name": "T"}])), [json!({"name": "T"})], "type hierarchy: items directly");
        assert!(child_items(&Value::Null).is_empty());

        let mut nodes = vec![node("root", 0)];
        insert_children(&mut nodes, 0, child_items(&calls));
        insert_children(&mut nodes, 1, vec![json!({"name": "a1"})]);
        insert_children(&mut nodes, 3, Vec::new());
        let names = |nodes: &[Node]| nodes.iter().map(|n| (n.item["name"].as_str().unwrap().to_string(), n.depth)).collect::<Vec<_>>();
        assert_eq!(names(&nodes), [("root".into(), 0), ("a".into(), 1), ("a1".into(), 2), ("b".into(), 1)]);
        assert!(nodes[3].leaf && nodes[3].expanded == Some(true));

        collapse(&mut nodes, 1);
        assert_eq!(names(&nodes), [("root".into(), 0), ("a".into(), 1), ("b".into(), 1)]);
        assert_eq!(nodes[1].expanded, None);
        collapse(&mut nodes, 0);
        assert_eq!(nodes.len(), 1);
        assert_eq!(HierarchyKind::Type.method(false), "typeHierarchy/subtypes");
    }
}
