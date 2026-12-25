//! Activity bar: the icons that open the side bar views. Icons are dragged up and down to reorder them (the picked
//! up icon lifts and follows the mouse, the others glide aside) and hidden or shown from the right-click menu; both
//! are kept in settings.json (`tubruk.activityBar.order` / `.hidden`, `SidebarView::key`). The gear stays put.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, BoxShadow, Context, FontWeight, Hsla, MouseButton, MouseDownEvent, Pixels, Point, Transformation, Window, div,
    point, prelude::*, px, size,
};

use super::chrome::{ACTIVITY_BAR_WIDTH, CHECKED, MenuEntry, Tip, badge_label, item};
use super::context_menu::Target;
use super::{OpenSettingsUi, ShowExplorer, SidebarView, ToggleSidebar, Workspace};
use crate::agent_view::Agent;
use crate::anim::{self, Glide};
use crate::icons::{Icon, icon};

/// Height of one icon's row.
const ROW: f32 = 48.;
/// Mouse travel before a press becomes a drag.
const DRAG_THRESHOLD: f32 = 4.;
/// Icons gliding to their place, and appearing/leaving.
const MOVE: Duration = Duration::from_millis(260);
const SHOW: Duration = Duration::from_millis(220);
/// The dragged icon lifting off the bar.
const LIFT: Duration = Duration::from_millis(180);

/// Views with an icon, in their default order.
const VIEWS: [SidebarView; 8] = [
    SidebarView::Explorer,
    SidebarView::Search,
    SidebarView::Git,
    SidebarView::Debug,
    SidebarView::Extensions,
    SidebarView::Sessions(Agent::Claude),
    SidebarView::Sessions(Agent::Codex),
    SidebarView::Sessions(Agent::Gemini),
];

/// Where an icon is drawn; everything glides to its target, so reordering, hiding and showing all animate.
struct Motion {
    view: SidebarView,
    /// Top of the row, from the first row.
    y: Glide,
    /// 0 = hidden, 1 = shown.
    shown: Glide,
    /// 1 = picked up.
    lift: Glide,
}

struct Drag {
    view: SidebarView,
    /// Mouse position minus the row's top.
    grab: f32,
    start: f32,
    mouse: f32,
    /// Past the threshold: a drag, not a click.
    moved: bool,
}

#[derive(Default)]
pub(super) struct ActivityBar {
    motion: Vec<Motion>,
    drag: Option<Drag>,
}

impl ActivityBar {
    pub(super) fn pressed(&self) -> bool {
        self.drag.is_some()
    }

    pub(super) fn dragging(&self) -> bool {
        self.drag.as_ref().is_some_and(|d| d.moved)
    }
}

/// All views in the saved order `keys`; unknown and repeated keys are skipped, views not mentioned come last.
fn ordered(keys: &[String]) -> Vec<SidebarView> {
    let mut order: Vec<SidebarView> = Vec::new();
    for view in keys.iter().filter_map(|k| VIEWS.into_iter().find(|v| v.key() == *k)).chain(VIEWS) {
        if !order.contains(&view) {
            order.push(view);
        }
    }
    order
}

/// `order` with `view` moved to place `to` among the views that aren't hidden. Hidden views keep their neighbors.
fn moved(order: &[SidebarView], hidden: &[SidebarView], view: SidebarView, to: usize) -> Vec<SidebarView> {
    let mut out: Vec<SidebarView> = order.iter().copied().filter(|v| *v != view).collect();
    let visible: Vec<usize> = (0..out.len()).filter(|i| !hidden.contains(&out[*i])).collect();
    let at = visible.get(to).copied().or(visible.last().map(|i| i + 1)).unwrap_or(0);
    out.insert(at, view);
    out
}

/// Place among `count` icons for a dragged icon whose top is at `y`.
fn place(y: f32, count: usize) -> usize {
    ((y / ROW).round().max(0.) as usize).min(count.saturating_sub(1))
}

impl Workspace {
    fn activity_order(&self) -> Vec<SidebarView> {
        ordered(&self.settings.activity_bar_order)
    }

    fn activity_hidden(&self) -> Vec<SidebarView> {
        VIEWS.into_iter().filter(|v| self.settings.activity_bar_hidden.contains(&v.key())).collect()
    }

    /// Top of the dragged icon: under the mouse, but never off the row of icons.
    fn activity_drag_top(&self, drag: &Drag) -> f32 {
        let count = VIEWS.len() - self.activity_hidden().len();
        (drag.mouse - drag.grab).clamp(0., count.saturating_sub(1) as f32 * ROW)
    }

    /// Order to show now: the saved one, with the dragged icon at the place it would be dropped.
    fn activity_preview(&self) -> Vec<SidebarView> {
        let order = self.activity_order();
        match self.activity.drag.as_ref().filter(|d| d.moved) {
            Some(drag) => {
                let hidden = self.activity_hidden();
                moved(&order, &hidden, drag.view, place(self.activity_drag_top(drag), VIEWS.len() - hidden.len()))
            }
            None => order,
        }
    }

    fn press_activity(&mut self, view: SidebarView, event: &MouseDownEvent) {
        let Some(m) = self.activity.motion.iter().find(|m| m.view == view) else { return };
        let mouse = f32::from(event.position.y);
        self.activity.drag = Some(Drag { view, grab: mouse - m.y.value(), start: mouse, mouse, moved: false });
    }

    /// Mouse moved with an icon pressed.
    pub(super) fn drag_activity(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.activity.drag else { return };
        drag.mouse = f32::from(position.y);
        drag.moved |= (drag.mouse - drag.start).abs() > DRAG_THRESHOLD;
        if drag.moved {
            // Not `cx.notify()`: only the bar moves, so the panes keep their cache (`Workspace::embed`).
            self.frame.update(cx, |_, cx| cx.notify());
        }
    }

    /// Button released: save the new order. `true` if it was a drag, not a click.
    pub(super) fn drop_activity(&mut self, cx: &mut Context<Self>) -> bool {
        let order = self.activity_preview();
        let Some(drag) = self.activity.drag.take() else { return false };
        if drag.moved {
            if order != self.activity_order() {
                self.settings.activity_bar_order = order.iter().map(|v| v.key()).collect();
                self.update_setting("tubruk.activityBar.order", self.settings.activity_bar_order.clone().into(), cx);
            }
            cx.notify();
        }
        drag.moved
    }

    fn toggle_activity(&mut self, view: SidebarView, window: &mut Window, cx: &mut Context<Self>) {
        let mut hidden = self.activity_hidden();
        match hidden.iter().position(|v| *v == view) {
            Some(i) => _ = hidden.remove(i),
            None => {
                hidden.push(view);
                // Without its icon there would be nothing left to close the view with.
                if self.sidebar_visible && self.sidebar_view == view {
                    self.toggle_sidebar(&ToggleSidebar, window, cx);
                }
            }
        }
        self.settings.activity_bar_hidden = hidden.iter().map(|v| v.key()).collect();
        self.update_setting("tubruk.activityBar.hidden", self.settings.activity_bar_hidden.clone().into(), cx);
        cx.notify();
    }

    /// Right-click menu; `on` = the icon that was clicked.
    pub(super) fn activity_menu(&self, on: Option<SidebarView>) -> Vec<MenuEntry> {
        let hidden = self.activity_hidden();
        let mut entries = Vec::new();
        if let Some(view) = on {
            entries.push(item(format!("Hide '{}'", activity_label(view)), None, move |this, window, cx| this.toggle_activity(view, window, cx)));
            entries.push(None);
        }
        entries.extend(self.activity_order().into_iter().map(|view| {
            let mark = (!hidden.contains(&view)).then(|| CHECKED.to_string());
            item(activity_label(view), mark, move |this, window, cx| this.toggle_activity(view, window, cx))
        }));
        let (label, side) = if self.settings.sidebar_right() { ("Move Primary Side Bar Left", "left") } else { ("Move Primary Side Bar Right", "right") };
        entries.extend([
            None,
            item(label, None, move |this, _, cx| this.save_setting("workbench.sideBar.location", side, cx)),
            item("Hide Activity Bar", None, |this, _, cx| this.save_setting("workbench.activityBar.location", "hidden", cx)),
        ]);
        entries
    }

    /// One frame of the icons' movement (called every render).
    pub(super) fn step_activity_bar(&mut self, window: &Window, cx: &Context<Self>) {
        let (order, hidden, reduce) = (self.activity_preview(), self.activity_hidden(), cx.reduce_motion());
        let held = self.activity.drag.as_ref().filter(|d| d.moved).map(|d| (d.view, self.activity_drag_top(d)));
        let mut row = 0.;
        for view in order {
            let shown = !hidden.contains(&view);
            let (y, show, lift) = (row * ROW, f32::from(u8::from(shown)), held.filter(|h| h.0 == view));
            row += show;
            let i = self.activity.motion.iter().position(|m| m.view == view).unwrap_or_else(|| {
                // First frame: already in place.
                self.activity.motion.push(Motion { view, y: Glide::new(y, MOVE), shown: Glide::new(show, SHOW), lift: Glide::new(0., LIFT) });
                self.activity.motion.len() - 1
            });
            let m = &mut self.activity.motion[i];
            match lift {
                Some((_, top)) => m.y.jump(top),
                None => _ = m.y.drive(y, reduce, window, &self.frame),
            }
            m.shown.drive(show, reduce, window, &self.frame);
            m.lift.drive(f32::from(u8::from(lift.is_some())), reduce, window, &self.frame);
        }
    }

    pub(super) fn render_activity_bar(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        // The lifted icon is drawn last, above the ones it passes.
        let mut icons: Vec<&Motion> = self.activity.motion.iter().filter(|m| m.shown.value() > 0.01).collect();
        icons.sort_by(|a, b| a.lift.value().total_cmp(&b.lift.value()));
        div()
            .w(px(ACTIVITY_BAR_WIDTH))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .justify_between()
            .bg(self.color("activityBar.background"))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, _, cx| this.open_context_menu(Target::ActivityBar(None), e.position, cx)),
            )
            .child(div().relative().flex_1().mt_1().children(icons.into_iter().map(|m| self.render_activity_icon(m, window, cx))))
            .child(
                div().flex_none().pb_1().child(
                    self.activity_row("act-settings", Icon::Settings, false, 0., 1.)
                        .tooltip(self.tooltip(self.hint("Settings", &OpenSettingsUi)))
                        .on_click(cx.listener(|this, _, window, cx| this.open_settings_ui(window, cx))),
                ),
            )
    }

    fn render_activity_icon(&self, m: &Motion, window: &Window, cx: &Context<Self>) -> AnyElement {
        let view = m.view;
        let (id, glyph) = match view {
            SidebarView::Search => ("act-search", Icon::Search),
            SidebarView::Git => ("act-scm", Icon::Git),
            SidebarView::Debug => ("act-debug", Icon::Debug),
            SidebarView::Extensions => ("act-extensions", Icon::Extensions),
            SidebarView::Sessions(Agent::Claude) => ("act-claude", Icon::ClaudeLogo),
            SidebarView::Sessions(Agent::Codex) => ("act-codex", Icon::Codex),
            SidebarView::Sessions(Agent::Gemini) => ("act-gemini", Icon::Gemini),
            SidebarView::Explorer | SidebarView::Hierarchy => ("act-explorer", Icon::Files),
        };
        let active = self.sidebar_visible && self.sidebar_view == view;
        let shown = m.shown.value().clamp(0., 1.);
        let changes = if view == SidebarView::Git { self.git.change_count() } else { 0 };
        self.activity_row(id, glyph, active, m.lift.value(), shown)
            .absolute()
            .left_0()
            .top(px(m.y.value()))
            .opacity(shown)
            .when(changes > 0, |d| {
                // Badge in the bottom-right corner of the tile. Anchored from the right so long
                // numbers ("999") widen to the left, not clipped by the bar edge.
                d.child(
                    div()
                        .absolute()
                        .top(px(22.))
                        .right(px(6.))
                        .min_w(px(20.))
                        .h(px(20.))
                        .px(px(3.))
                        .border_2()
                        .border_color(self.color("activityBar.background"))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(self.color("activityBarBadge.background"))
                        .text_color(self.color("activityBarBadge.foreground"))
                        .text_size(px(9.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(self.rolling("scm-badge", changes, 15., badge_label, window, cx)),
                )
            })
            // No tooltip over the icon while it is held.
            .when(!self.activity.pressed(), |d| d.tooltip(self.tooltip(self.activity_tip(view))))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, e: &MouseDownEvent, _, _| this.press_activity(view, e)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_context_menu(Target::ActivityBar(Some(view)), e.position, cx)
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                // Letting go of a dragged icon is not a click on it.
                if !this.drop_activity(cx) {
                    this.activity_click(view, window, cx);
                }
            }))
            .into_any_element()
    }

    /// A row as wide as the bar (holding the accent line and badge), its content a 40x40 rounded tile.
    /// `lift` 0..1 = picked up by the mouse, `shown` 0..1 = how far it has appeared.
    fn activity_row(&self, id: &'static str, glyph: Icon, active: bool, lift: f32, shown: f32) -> gpui::Stateful<gpui::Div> {
        let bright: Hsla = self.color("activityBar.foreground").into();
        let fg = anim::mix(self.color(if active { "activityBar.foreground" } else { "activityBar.inactiveForeground" }), self.color("activityBar.foreground"), lift);
        let hover = self.color("toolbar.hoverBackground");
        let pressed = self.color("toolbar.activeBackground");
        // Icons passed by the dragged one don't light up.
        let still = !self.activity.dragging();
        let scale = (0.6 + 0.4 * shown) * (1. + 0.12 * lift);
        div()
            .id(id)
            .group(id)
            .cursor_pointer()
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .w_full()
            .h(px(ROW))
            .when(active, |d| {
                // The accent line grows from the middle when the item becomes active.
                d.child(
                    div()
                        .absolute()
                        .w(px(2.))
                        .opacity(1. - lift.clamp(0., 1.))
                        // Accent line on the edge facing the side bar.
                        .map(|d| match self.settings.sidebar_right() {
                            true => d.right_0().rounded_l(px(2.)),
                            false => d.left_0().rounded_r(px(2.)),
                        })
                        .bg(self.color("activityBar.activeBorder"))
                        .with_animation("act-indicator", Animation::new(Duration::from_millis(240)).with_easing(anim::ease_out_back), |d, t| {
                            let inset = 24. - 12. * t;
                            d.top(px(inset)).bottom(px(inset))
                        }),
                )
            })
            .child(
                div()
                    .id("tile")
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(40.))
                    .rounded_md()
                    .map(|d| match active {
                        true => d.bg(self.color("activityBar.activeBackground")),
                        false => d.when(still, |d| d.group_hover(id, move |s| s.bg(hover))),
                    })
                    .when(still, |d| d.group_active(id, move |s| s.bg(pressed)))
                    // Picked up: a solid card under the icon, with a shadow and the accent color around it.
                    .when(lift > 0.01, |d| {
                        let accent: Hsla = self.color("focusBorder").into();
                        d.child(
                            div()
                                .absolute()
                                .size_full()
                                .rounded_md()
                                .opacity(lift.clamp(0., 1.))
                                .border_1()
                                .border_color(accent.opacity(0.55))
                                .bg(self.color("menu.background"))
                                .shadow(vec![
                                    BoxShadow { color: gpui::black().opacity(0.35), offset: point(px(0.), px(6.)), blur_radius: px(14.), spread_radius: px(-2.), inset: false },
                                    BoxShadow { color: accent.opacity(0.25), offset: point(px(0.), px(0.)), blur_radius: px(10.), spread_radius: px(0.), inset: false },
                                ]),
                        )
                    })
                    .child({
                        let glyph = icon(glyph, 24., fg).when(still, |d| d.group_hover(id, move |s| s.text_color(bright)));
                        // The icon of a newly active item "pops" slightly, following its accent line.
                        match active {
                            true => glyph
                                .with_animation("act-pop", Animation::new(Duration::from_millis(280)).with_easing(anim::ease_out_back), move |svg, t| {
                                    let s = (0.82 + 0.18 * t) * scale;
                                    svg.with_transformation(Transformation::scale(size(s, s)))
                                })
                                .into_any_element(),
                            false => glyph.when(scale != 1., |svg| svg.with_transformation(Transformation::scale(size(scale, scale)))).into_any_element(),
                        }
                    }),
            )
    }

    fn activity_tip(&self, view: SidebarView) -> Tip {
        let label = activity_label(view);
        match view {
            SidebarView::Explorer | SidebarView::Hierarchy => self.hint(label, &ShowExplorer),
            SidebarView::Search => self.hint(label, &super::FindInFiles),
            SidebarView::Git => self.hint(label, &super::ShowScm),
            SidebarView::Debug => self.hint(label, &super::ShowDebug),
            SidebarView::Extensions => self.hint(label, &super::ShowExtensions),
            SidebarView::Sessions(Agent::Claude) => self.hint(label, &super::ShowClaudeSessions),
            SidebarView::Sessions(Agent::Codex) => self.hint(label, &super::ShowCodexSessions),
            SidebarView::Sessions(Agent::Gemini) => self.hint(label, &super::ShowGeminiSessions),
        }
    }

    /// Click on an activity bar icon: open that view, or close the sidebar if that view is already shown.
    fn activity_click(&mut self, view: SidebarView, window: &mut Window, cx: &mut Context<Self>) {
        if self.sidebar_visible && self.sidebar_view == view {
            return self.toggle_sidebar(&ToggleSidebar, window, cx);
        }
        match view {
            SidebarView::Search => self.find_in_files(false, window, cx),
            SidebarView::Git => self.show_scm(window, cx),
            SidebarView::Explorer | SidebarView::Hierarchy => self.show_sidebar(view, cx),
            SidebarView::Debug => self.show_debug(cx),
            SidebarView::Extensions => self.show_extensions(cx),
            SidebarView::Sessions(agent) => self.show_sessions(agent, cx),
        }
    }
}

fn activity_label(view: SidebarView) -> &'static str {
    match view {
        SidebarView::Explorer => "Explorer",
        SidebarView::Search => "Search",
        SidebarView::Git => "Source Control",
        SidebarView::Debug => "Run and Debug",
        SidebarView::Extensions => "Extensions",
        SidebarView::Sessions(Agent::Claude) => "Claude Code: Sessions",
        SidebarView::Sessions(Agent::Codex) => "Codex: Sessions",
        SidebarView::Sessions(Agent::Gemini) => "Gemini: Sessions",
        SidebarView::Hierarchy => "Hierarchy",
    }
}

#[cfg(test)]
mod tests {
    use super::{ROW, SidebarView, VIEWS, moved, ordered, place};

    #[test]
    fn saved_order_is_completed_and_cleaned() {
        assert_eq!(ordered(&[]), VIEWS);
        let order = ordered(&["scm".into(), "nope".into(), "hierarchy".into(), "scm".into(), "sessions:codex".into()]);
        assert_eq!((order[0].key().as_str(), order[1].key().as_str(), order[2]), ("scm", "sessions:codex", SidebarView::Explorer));
        assert_eq!(order.len(), VIEWS.len());
    }

    #[test]
    fn moving_counts_only_visible_icons() {
        use SidebarView::{Debug, Explorer, Git, Search};
        let order = [Explorer, Search, Git, Debug];
        assert_eq!(moved(&order, &[], Explorer, 2), [Search, Git, Explorer, Debug]);
        assert_eq!(moved(&order, &[], Debug, 0), [Debug, Explorer, Search, Git]);
        // Search is hidden: visible are Explorer, Git, Debug.
        assert_eq!(moved(&order, &[Search], Debug, 1), [Explorer, Search, Debug, Git]);
        assert_eq!(moved(&order, &[Search], Explorer, 2), [Search, Git, Debug, Explorer]);
        assert_eq!(moved(&order, &[Search], Git, 1), order, "dropped where it was");
        assert_eq!(moved(&order, &[Explorer, Search, Debug], Git, 0).len(), 4, "the only visible icon");
    }

    #[test]
    fn dragged_icon_takes_a_place_past_the_middle() {
        assert_eq!((place(0.4 * ROW, 5), place(0.6 * ROW, 5), place(-20., 5), place(99. * ROW, 5), place(0., 0)), (0, 1, 0, 4, 0));
    }
}
