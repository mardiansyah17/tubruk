//! Find bar (Ctrl+F / Ctrl+H) in the top right corner of the active editor, or the active Markdown Preview / agent
//! tab (search only, no replace).

use editor::Query;
use gpui::{Animation, AnimationExt, Context, Div, Entity, EntityId, Focusable, IntoElement, SpringAnimation, Stateful, Transformation, Window, div, point, prelude::*, px, radians};

use super::{FindNext, FindPrevious, Item, ReplaceOne, SearchOption, SearchOptions, Workspace};
use crate::EditorView;
use crate::agent_view::AgentView;
use crate::markdown_preview::MarkdownPreview;
use crate::anim;
use crate::editor_view::{CollapseCursors, Newline, Tab};
use crate::icons::{Icon, icon};

pub(super) struct FindBar {
    pub(super) visible: bool,
    replace_visible: bool,
    pub(super) query: Entity<EditorView>,
    pub(super) replace: Entity<EditorView>,
    options: SearchOptions,
    /// Compiled input contents; `Err` holds the invalid regex message.
    compiled: Option<Result<Query, String>>,
    /// (pattern, options, visible) last applied to the views, so it isn't repeated.
    applied: Option<(String, SearchOptions, bool)>,
    /// Just closed: fades out with its last status text (matches are already removed
    /// from the editor, so the status can't be recomputed).
    closing: Option<anim::Closing<(String, bool)>>,
    wrapped: Option<anim::Closing<bool>>,
    replaced: Option<anim::Closing<EntityId>>,
    /// Opened from an agent in the right side bar: that is what gets searched (and the find bar shows there).
    pub(super) dock: Option<gpui::WeakEntity<AgentView>>,
}

impl FindBar {
    pub(super) fn new(query: Entity<EditorView>, replace: Entity<EditorView>) -> Self {
        Self {
            visible: false,
            replace_visible: false,
            query,
            replace,
            options: SearchOptions::default(),
            compiled: None,
            applied: None,
            closing: None,
            wrapped: None,
            replaced: None,
            dock: None,
        }
    }

    /// The query currently highlighted in the editor (only while the find bar is open).
    pub(super) fn active_query(&self) -> Option<Query> {
        match &self.compiled {
            Some(Ok(q)) if self.visible => Some(q.clone()),
            _ => None,
        }
    }
}

impl Workspace {
    /// Recompile the query and apply its highlights to all views.
    pub(super) fn update_find(&mut self, cx: &mut Context<Self>) {
        let pattern = self.find.query.read(cx).text();
        let key = (pattern.clone(), self.find.options, self.find.visible);
        if self.find.applied.as_ref() == Some(&key) {
            return;
        }
        self.find.applied = Some(key);
        self.find.wrapped = None;
        self.find.replaced = None;
        self.find.compiled = self.find.options.query(&pattern);
        let query = self.find.active_query();
        for view in self.views() {
            view.update(cx, |view, cx| view.set_search(query.clone(), cx));
        }
        for preview in self.markdown_previews() {
            preview.update(cx, |p, cx| p.set_search(query.clone(), cx));
        }
        for agent in self.claude_views() {
            agent.update(cx, |a, cx| a.set_search(query.clone(), cx));
        }
        cx.notify();
    }

    /// Markdown Preview in the active tab.
    fn active_preview(&self) -> Option<Entity<MarkdownPreview>> {
        match self.pane(self.active).active_item() {
            Some(Item::Preview(p)) => Some(p.clone()),
            _ => None,
        }
    }

    /// The agent tab being searched: the right side bar if the find bar was opened from there, or the active tab.
    pub(super) fn active_agent(&self) -> Option<Entity<AgentView>> {
        if let Some(dock) = self.find.dock.as_ref().and_then(|d| d.upgrade()) {
            return Some(dock);
        }
        match self.pane(self.active).active_item() {
            Some(Item::Claude(a)) => Some(a.clone()),
            _ => None,
        }
    }

    pub(super) fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Opened from the agent side bar (focus is there; an already open find bar also stays there).
        let focused_dock = self.visible_dock().filter(|d| d.read(cx).contains_focused(window, cx)).map(|d| d.downgrade());
        if focused_dock.is_some() || !self.find.query.focus_handle(cx).contains_focused(window, cx) {
            self.find.dock = focused_dock;
        }
        self.find.visible = true;
        self.find.closing = None;
        let preview = self.active_preview();
        let agent = self.active_agent();
        // Preview and agent transcripts are not editable: no replace row.
        self.find.replace_visible = replace && preview.is_none() && agent.is_none();
        // A single-line selection in the editor/preview/agent becomes the initial search text, like VS Code.
        let selected = match (&preview, &agent, self.active_view()) {
            (Some(p), ..) => Some(p.read(cx).selected_text()),
            (_, Some(a), _) => Some(a.read(cx).selected_text()),
            (.., Some(view)) => Some(view.read(cx).editor.selected_text()),
            _ => None,
        };
        if let Some(selected) = selected.filter(|s| !s.is_empty() && !s.contains('\n')) {
            self.find.query.update(cx, |q, cx| q.set_text(&selected, cx));
        }
        self.find.query.update(cx, |q, cx| q.select_all(cx));
        window.focus(&self.find.query.focus_handle(cx), cx);
        self.update_find(cx);
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.visible {
            self.find.closing = Some(anim::Closing::new(self.find_status(cx)));
        }
        self.find.visible = false;
        self.update_find(cx);
        match self.find.dock.take().and_then(|d| d.upgrade()) {
            Some(dock) => window.focus(&dock.focus_handle(cx), cx),
            None => self.focus_active(window, cx),
        }
    }

    /// F3 / Enter: select the next (or previous) match in the active editor.
    pub(super) fn find_step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.find.query.read(cx).text().is_empty() {
            return self.open_find(false, window, cx);
        }
        if !self.find.visible {
            self.find.visible = true;
            self.find.closing = None;
            self.update_find(cx);
        }
        let wrapped = if let Some(agent) = self.active_agent() {
            let (current, total) = agent.read(cx).match_status();
            agent.update(cx, |a, cx| a.select_match(forward, cx));
            at_find_edge(current, total, forward)
        } else if let Some(preview) = self.active_preview() {
            let (current, total) = preview.read(cx).match_status();
            preview.update(cx, |p, cx| p.select_match(forward, cx));
            at_find_edge(current, total, forward)
        } else if let Some(view) = self.active_view() {
            view.update(cx, |view, cx| view.select_match(forward, cx))
        } else {
            false
        };
        if wrapped || self.find.wrapped.is_some() {
            self.find.wrapped = (wrapped && !cx.reduce_motion()).then(|| anim::Closing::new(forward));
            cx.notify();
        }
    }

    fn find_replace_args(&self, cx: &Context<Self>) -> Option<(Query, String, Entity<EditorView>)> {
        let query = self.find.active_query()?;
        Some((query, self.find.replace.read(cx).text(), self.active_view()?))
    }

    pub(super) fn replace_one(&mut self, cx: &mut Context<Self>) {
        if let Some((query, replace, view)) = self.find_replace_args(cx) {
            view.update(cx, |view, cx| view.replace_one(&query, &replace, cx));
        }
    }

    pub(super) fn replace_all(&mut self, cx: &mut Context<Self>) {
        if let Some((query, replace, view)) = self.find_replace_args(cx) {
            let changed = view.update(cx, |view, cx| view.replace_all(&query, &replace, cx));
            if changed > 0 && !cx.reduce_motion() {
                self.find.replaced = Some(anim::Closing::new(view.entity_id()));
                cx.notify();
            }
        }
    }

    pub(super) fn toggle_option(&mut self, option: SearchOption, in_project: bool, cx: &mut Context<Self>) {
        if in_project {
            self.project_search.options.toggle(option);
            self.run_project_search(true, cx);
        } else {
            self.find.options.toggle(option);
            self.update_find(cx);
        }
    }

    /// Alt+C/W/R: applies to project search if its input is focused.
    pub(super) fn toggle_option_action(&mut self, option: SearchOption, window: &mut Window, cx: &mut Context<Self>) {
        let in_project = self.project_search.has_focus(window, cx);
        self.toggle_option(option, in_project, cx);
    }

    /// Status text ("3 of 12", "No results", ...) and whether it is an error.
    fn find_status(&self, cx: &Context<Self>) -> (String, bool) {
        let (current, total) = match (self.active_agent(), self.active_preview()) {
            (Some(a), _) => a.read(cx).match_status(),
            (_, Some(p)) => p.read(cx).match_status(),
            _ => self.active_view().map_or((None, 0), |v| v.read(cx).match_status()),
        };
        match &self.find.compiled {
            None => (String::new(), false),
            Some(Err(_)) => ("Invalid regex".to_string(), true),
            Some(Ok(_)) if total == 0 => ("No results".to_string(), true),
            Some(Ok(_)) => (current.map_or(super::sidebar::plural(total, "result"), |i| format!("{} of {total}", i + 1)), false),
        }
    }

    /// Exit progress of a just-closed find bar; `Some(None)` = open, `None` = not drawn.
    pub(super) fn find_bar_exit(&self, window: &Window, cx: &Context<Self>) -> Option<Option<f32>> {
        match &self.find.closing {
            _ if self.find.visible => Some(None),
            Some(c) => c.progress(cx.reduce_motion(), window).map(Some),
            None => None,
        }
    }

    pub(super) fn render_find_bar(&self, exit: Option<f32>, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let find = &self.find;
        let (status, is_error) = match (&find.closing, exit) {
            (Some(c), Some(_)) => c.value.clone(),
            _ => self.find_status(cx),
        };
        let options = find.options;
        let option = |id, label, on, opt| {
            self.button(id, label, on, cx, move |this, _, cx| this.toggle_option(opt, false, cx))
        };

        let reduce = cx.reduce_motion();
        let icon_color = self.color("icon.foreground");
        let toggle_icon = if reduce {
            icon(if find.replace_visible { Icon::ChevronDown } else { Icon::ChevronRight }, 16., icon_color).into_any_element()
        } else {
            icon(Icon::ChevronRight, 16., icon_color).with_spring(
                "replace-chevron",
                SpringAnimation::new(anim::SPRING).to(find.replace_visible),
                |svg, phase| svg.with_transformation(Transformation::rotate(radians(phase.0 * std::f32::consts::FRAC_PI_2))),
            ).into_any_element()
        };
        let step_icon = |forward| {
            let phase = find.wrapped.as_ref().filter(|pulse| pulse.value == forward && exit.is_none()).and_then(|pulse| pulse.progress(reduce, window));
            let y = phase.map_or(0., |t| (t * std::f32::consts::PI).sin() * if forward { 3. } else { -3. });
            icon(if forward { Icon::ArrowDown } else { Icon::ArrowUp }, 16., icon_color)
                .with_transformation(Transformation::translate(point(px(0.), px(y))))
        };
        let status_color = self.color(if is_error { "errorForeground" } else { "descriptionForeground" });
        let preview = self.active_preview().is_some() || self.active_agent().is_some();
        let status_accent = find.replaced.as_ref()
            .filter(|pulse| exit.is_none() && !preview && self.active_view().is_some_and(|v| v.entity_id() == pulse.value))
            .and_then(|pulse| pulse.progress(reduce, window));
        let find_row = div()
            .flex()
            .items_center()
            .gap_1()
            .when(!preview, |d| d.child(self.icon_button_with("toggle-replace", toggle_icon, "Toggle Replace".into(), cx, |this, window, cx| {
                this.find.replace_visible = !this.find.replace_visible;
                if !this.find.replace_visible && this.find.replace.focus_handle(cx).contains_focused(window, cx) {
                    window.focus(&this.find.query.focus_handle(cx), cx);
                }
                cx.notify();
            })))
            .child(
                self.input_box(&find.query, window, cx)
                    .child(option("case", "Aa", options.case_sensitive, SearchOption::Case))
                    .child(option("word", "ab", options.whole_word, SearchOption::Word))
                    .child(option("regex", ".*", options.regex, SearchOption::Regex)),
            )
            .child(
                div()
                    .w(px(84.))
                    .flex_none()
                    .px_1()
                    .text_size(px(12.))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_color(status_color)
                    .when_some(status_accent, |d, t| d.rounded_sm().bg(self.color("toolbar.activeBackground").opacity(t)))
                    .child(status),
            )
            .child(self.icon_button_with("prev", step_icon(false), self.hint(window, "Previous", &FindPrevious), cx, |this, window, cx| {
                this.find_step(false, window, cx)
            }))
            .child(self.icon_button_with("next", step_icon(true), self.hint(window, "Next", &FindNext), cx, |this, window, cx| {
                this.find_step(true, window, cx)
            }))
            .child(self.icon_button("close", Icon::X, "Close (Escape)".into(), cx, |this, window, cx| this.close_find(window, cx)));

        let replace_row = div()
            .flex()
            .items_center()
            .gap_1()
            .pl(px(30.))
            .child(self.input_box(&find.replace, window, cx))
            .child(self.icon_button("replace-one", Icon::Replace, self.hint(window, "Replace", &ReplaceOne), cx, |this, _, cx| {
                this.replace_one(cx)
            }))
            .child(self.button("replace-all", "All", false, cx, |this, _, cx| this.replace_all(cx)));

        div()
            .id("find-bar")
            .key_context("FindBar")
            .child(crate::pets::solid("find-bar"))
            // Clicks between buttons must not fall through to the editor below.
            .occlude()
            .absolute()
            .top(px(6.))
            .right(px(22.))
            .w(px(500.))
            .p(px(6.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .rounded_lg()
            .border_1()
            .border_color(self.color("widget.border"))
            .bg(self.color("editorWidget.background"))
            .text_color(self.color("editor.foreground"))
            .shadow_lg()
            // Enter/Esc/Tab from single-line inputs bubble up here.
            .on_action(cx.listener(|this, _: &Newline, window, cx| {
                if this.find.replace.focus_handle(cx).is_focused(window) {
                    this.replace_one(cx);
                } else {
                    this.find_step(true, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CollapseCursors, window, cx| this.close_find(window, cx)))
            .on_action(cx.listener(|this, _: &Tab, window, cx| {
                let target = if this.find.query.focus_handle(cx).is_focused(window) && this.find.replace_visible {
                    &this.find.replace
                } else {
                    &this.find.query
                };
                window.focus(&target.focus_handle(cx), cx);
            }))
            .child(find_row)
            .when(find.replace_visible && !preview, |d| {
                d.child(div().overflow_hidden().child(if reduce || exit.is_some() {
                    replace_row.into_any_element()
                } else {
                    replace_row.with_animation("replace-row-in", Animation::new(anim::ENTER).with_easing(anim::ease_out_cubic), |d, t| {
                        d.relative().top(px(-5. * (1. - t))).opacity(t)
                    }).into_any_element()
                }))
            })
            .map(|d| {
                // Slides down from the editor's top edge while fading in; exit is the reverse.
                let slide = |d: Stateful<Div>, t: f32| d.opacity(t).top(px(6. - 10. * (1. - t)));
                match exit {
                    None if reduce => d.into_any_element(),
                    None => d.with_animation("find-in", Animation::new(anim::ENTER).with_easing(anim::ease_out_cubic), slide).into_any_element(),
                    Some(t) => slide(d, t).into_any_element(),
                }
            })
    }
}

fn at_find_edge(current: Option<usize>, total: usize, forward: bool) -> bool {
    current.is_some_and(|i| if forward { i + 1 == total } else { i == 0 })
}

#[cfg(test)]
mod tests {
    use super::at_find_edge;

    #[test]
    fn find_wrap_respects_direction_and_needs_a_current_match() {
        assert!(at_find_edge(Some(2), 3, true));
        assert!(at_find_edge(Some(0), 3, false));
        assert!(!at_find_edge(Some(0), 3, true));
        assert!(!at_find_edge(None, 3, false));
    }
}
