//! Window frame: titlebar with menus and the command center, activity bar, cards (sidebar,
//! panes, panels) separated by draggable gaps, panes (tabs + breadcrumbs), status bar,
//! welcome screen, plus tooltips, icon buttons, and shortcut labels.

use std::path::{Component, Path};

use std::time::Duration;

use gpui::{
    Action, Animation, AnimationExt, AnyElement, AnyView, App, Axis, ClipboardItem, Context, Div, ElementId, Entity, FontWeight, Hsla,
    MouseButton, MouseDownEvent, Rgba, SharedString, SpringAnimation, Stateful, Transformation, Window, WindowControlArea, canvas,
    deferred, div, prelude::*, px, radians, relative, rgba, size, white,
};

use super::{
    CommandPalette, GoToSymbol, Item, Layout, NewFile, Open, OpenFolder, OpenSettingsUi, Pane, QuickOpen, ShowExplorer, SidebarView, SplitDrag, SplitRight, ToggleSidebar, Workspace,
};
use super::context_menu::Target;
use super::language::{Progress, crumbs};
use super::panel::PanelTab;
use super::picker::symbol_icon;
use super::scm::{BranchPick, Remote};
use crate::EditorView;
use crate::anim;
use crate::agent_view::Agent;
use crate::icons::{Icon, file_icon, icon};

pub(super) const TITLE_BAR_HEIGHT: f32 = 38.;

/// Command center width: 380 in wide windows, shrinking down to 160 in narrow windows.
fn command_center_width(window_width: f32) -> f32 {
    (window_width * 0.3).clamp(160., 380.)
}

/// The menu titles (`left` wide, including the logo) fit left of the command center, which sits in the
/// middle of the titlebar; if not, the menus are collapsed into a ☰ button.
fn menus_fit(window_width: f32, center_width: f32, left: f32) -> bool {
    left + 8. <= (window_width - center_width) / 2.
}
pub(super) const ACTIVITY_BAR_WIDTH: f32 = 48.;
pub(super) const STATUS_BAR_HEIGHT: f32 = 24.;
/// Gap between cards (px); also the drag area for resizing.
pub(super) const GAP: f32 = 6.;
/// Card corner radius; must not exceed `GAP` (see `card`).
const CARD_RADIUS: f32 = 6.;

/// Activity bar badge text like VS Code: whole numbers up to 999, then thousands abbreviated
/// ("1K", "1K+", "12K+") so the badge stays at most three or four characters.
fn badge_label(count: usize) -> String {
    match count {
        0..=999 => count.to_string(),
        _ if count.is_multiple_of(1000) => format!("{}K", count / 1000),
        _ => format!("{}K+", count / 1000),
    }
}

#[derive(Clone)]
pub(super) struct Tooltip {
    text: SharedString,
    font: SharedString,
    bg: Rgba,
    fg: Rgba,
    border: Rgba,
}

struct NoTooltip;

impl Render for NoTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Tooltip {
    fn card(&self) -> Div {
        div()
            .font_family(self.font.clone())
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(self.border)
            .bg(self.bg)
            .text_color(self.fg)
            .text_size(px(12.))
            .shadow_md()
    }
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.card()
            .max_w(px(420.))
            .child(self.text.clone())
            .with_animation(
                "tooltip-in",
                Animation::new(Duration::from_millis(140)).with_easing(anim::ease_out_cubic),
                |d, t| d.opacity(t).mt(px(4. * (1. - t))),
            )
    }
}

/// Tooltip for text of any length: scrolls once it is taller than its share of the window. Mount it with
/// `hoverable_tooltip`, so the mouse can move into it.
struct LongTooltip {
    tip: Tooltip,
    /// Empty space above and below the card, so it doesn't cover (and take the clicks of) the element.
    gap: f32,
}

impl Render for LongTooltip {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // GPUI opens a tooltip below the mouse or above it: half the window always fits on one side.
        let height = (window.viewport_size().height / 2. - px(2. * self.gap + 4.)).max(px(60.));
        div()
            .py(px(self.gap))
            .child(self.tip.card().id("long-tooltip").occlude().max_w(px(560.)).max_h(height).overflow_y_scroll().child(self.tip.text.clone()))
            .with_animation("tooltip-in", Animation::new(Duration::from_millis(140)).with_easing(anim::ease_out_cubic), |d, t| d.opacity(t))
    }
}

/// Text of a workspace tooltip. The shortcut of `Action` is looked up when the tooltip opens, not on
/// every render: a lookup walks the whole keymap, and a frame has dozens of buttons nobody hovers.
pub(super) enum Tip {
    Text(SharedString),
    /// Label, shown as `Label (Shortcut)` when the action has a binding.
    Action(SharedString, Box<dyn Action>),
}

impl Tip {
    fn text(&self, window: &Window) -> SharedString {
        match self {
            Tip::Text(text) => text.clone(),
            Tip::Action(label, action) => hint_text(label, binding_label(window, &**action)),
        }
    }
}

impl<T: Into<SharedString>> From<T> for Tip {
    fn from(text: T) -> Self {
        Tip::Text(text.into())
    }
}

fn hint_text(label: &SharedString, key: Option<String>) -> SharedString {
    match key {
        Some(key) => format!("{label} ({key})").into(),
        None => label.clone(),
    }
}

fn binding_label(window: &Window, action: &dyn Action) -> Option<String> {
    window
        .highest_precedence_binding_for_action(action)
        .map(|b| b.keystrokes().iter().map(|k| key_label(k.inner())).collect::<Vec<_>>().join(" "))
}

/// Workspace-styled tooltip; also used by other views (Claude tab).
pub(crate) fn tooltip(text: SharedString, font: SharedString, theme: &theme::Theme) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let tip = Tooltip::styled(text, font, theme);
    move |_, cx| cx.new(|_| tip.clone()).into()
}

/// See [`LongTooltip`].
pub(crate) fn long_tooltip(text: SharedString, font: SharedString, gap: f32, theme: &theme::Theme) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let tip = Tooltip::styled(text, font, theme);
    move |_, cx| cx.new(|_| LongTooltip { tip: tip.clone(), gap }).into()
}

impl Tooltip {
    fn styled(text: SharedString, font: SharedString, theme: &theme::Theme) -> Self {
        let color = |key: &str| rgba(theme.color(key));
        Tooltip { text, font, bg: color("editorWidget.background"), fg: color("foreground"), border: color("widget.border") }
    }
}

/// `ctrl-shift-p` → `Ctrl+Shift+P`, like shortcut labels in VS Code.
/// Action of a single dropdown menu item.
pub(super) type MenuRun = Box<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;
/// Dropdown menu item: label, shortcut, action; `None` = a separator.
pub(super) type MenuEntry = Option<(SharedString, Option<String>, MenuRun)>;

/// Menu item with a label, shortcut (may be empty), and action.
pub(super) fn item(
    label: impl Into<SharedString>,
    key: Option<String>,
    run: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) -> MenuEntry {
    Some((label.into(), key, Box::new(run)))
}

pub(super) fn key_label(k: &gpui::Keystroke) -> String {
    if platform::MACOS { mac_key_label(k) } else { pc_key_label(k) }
}

/// `cmd-shift-p` → `⇧⌘P`, like VS Code's shortcut labels on macOS (⌃⌥⇧⌘ order).
fn mac_key_label(k: &gpui::Keystroke) -> String {
    let m = &k.modifiers;
    let mut label: String = [(m.control, "⌃"), (m.alt, "⌥"), (m.shift, "⇧"), (m.platform, "⌘")]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, glyph)| *glyph)
        .collect();
    let key = match k.key.as_str() {
        "left" => "←".to_string(),
        "right" => "→".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        "enter" => "↩".into(),
        "backspace" => "⌫".into(),
        "delete" => "⌦".into(),
        "escape" => "⎋".into(),
        "tab" => "⇥".into(),
        "space" => "Space".into(),
        "pageup" => "PageUp".into(),
        "pagedown" => "PageDown".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        other => other.to_uppercase(),
    };
    label.push_str(&key);
    label
}

fn pc_key_label(k: &gpui::Keystroke) -> String {
    let m = &k.modifiers;
    let mut parts: Vec<String> = [(m.control, "Ctrl"), (m.alt, "Alt"), (m.shift, "Shift"), (m.platform, "Win")]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, name)| name.to_string())
        .collect();
    let mut key = k.key.clone();
    if let Some(first) = key.get(..1) {
        key = first.to_uppercase() + &key[1..];
    }
    parts.push(key);
    parts.join("+")
}

impl Workspace {
    /// The shortcut that applies to `action` from the currently focused element.
    pub(super) fn shortcut(&self, window: &Window, action: &dyn Action) -> Option<String> {
        binding_label(window, action)
    }

    /// Tooltip text: the label plus the shortcut of `action` if there is one.
    pub(super) fn hint(&self, label: &'static str, action: &dyn Action) -> Tip {
        Tip::Action(label.into(), action.boxed_clone())
    }

    /// Workspace tooltip. While a right-click menu is open tooltips aren't shown: a tooltip still
    /// waiting out its delay at the right click would appear on top of the menu.
    pub(super) fn tooltip(&self, tip: Tip) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        let base = Tooltip::styled(SharedString::default(), self.ui_font.clone(), &self.theme);
        let menu_open = self.menu_open.clone();
        move |window, cx| match menu_open.get() {
            true => cx.new(|_| NoTooltip).into(),
            false => cx.new(|_| Tooltip { text: tip.text(window), ..base.clone() }).into(),
        }
    }

    /// Square icon button with a tooltip.
    pub(super) fn icon_button(
        &self,
        id: impl Into<ElementId>,
        glyph: Icon,
        tooltip: Tip,
        cx: &Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        self.icon_button_with(id, icon(glyph, 16., self.color("icon.foreground")), tooltip, cx, on_click)
    }

    pub(super) fn icon_button_with(
        &self,
        id: impl Into<ElementId>,
        glyph: impl IntoElement,
        tooltip: Tip,
        cx: &Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let hover = self.color("toolbar.hoverBackground");
        let pressed = self.color("toolbar.activeBackground");
        div()
            .id(id)
            .cursor_pointer()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(26.))
            .rounded_md()
            .relative()
            .child(crate::pets::solid("icon-button"))
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
            .child(glyph)
            .tooltip(self.tooltip(tooltip))
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
    }

    /// Keyboard key label; chords (`Ctrl+K Ctrl+O`) become several chips.
    pub(super) fn kbd(&self, keys: &str) -> Div {
        div().flex().flex_none().gap(px(3.)).children(keys.split(' ').map(|chord| {
            div()
                .flex()
                .items_center()
                .h(px(20.))
                .px(px(5.))
                .rounded(px(4.))
                .border_1()
                .border_color(self.color("keybindingLabel.border"))
                .bg(self.color("keybindingLabel.background"))
                .text_color(self.color("keybindingLabel.foreground"))
                .text_size(px(11.))
                .child(chord.to_string())
        }))
    }

    /// Rounded card holding `content`. GPUI content masks are rectangular only, so the content's corners
    /// are covered by a ring in the window background color, `CARD_RADIUS` thick, painted on top
    /// (that ring falls into the gap between cards).
    pub(super) fn card(&self, content: impl IntoElement) -> Div {
        let r = CARD_RADIUS;
        div()
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(div().size_full().overflow_hidden().child(content))
            .child(
                div()
                    .absolute()
                    .top(px(-r))
                    .left(px(-r))
                    .right(px(-r))
                    .bottom(px(-r))
                    .rounded(px(2. * r))
                    .border(px(r))
                    .border_color(self.color("titleBar.activeBackground")),
            )
            .child(div().absolute().inset_0().rounded(px(r)).border_1().border_color(self.hairline()))
            .child({
                // Record the card bounds: its top/bottom edges become footholds for pets.
                let cards = self.card_bounds.clone();
                canvas(move |bounds, _, _| cards.borrow_mut().push(bounds), |_, _, _, _| {}).absolute().inset_0()
            })
    }

    /// Draggable gap between cards. `Axis::Horizontal` = cards laid out left-right.
    /// Its handle is `deferred` so it is painted and receives the mouse above the cards' corner rings.
    pub(super) fn sash(
        &self,
        id: impl Into<ElementId>,
        axis: Axis,
        dragging: bool,
        cx: &Context<Self>,
        on_down: impl Fn(&mut Self) + 'static,
    ) -> Div {
        let color = self.color("sash.hoverBorder");
        let horizontal = axis == Axis::Horizontal;
        let handle = div()
            .id(id)
            .group("sash")
            .occlude()
            .size_full()
            .p(px(1.))
            .map(|d| if horizontal { d.cursor_col_resize() } else { d.cursor_row_resize() })
            .child(div().size_full().rounded_full().when(dragging, |d| d.bg(color)).group_hover("sash", move |s| s.bg(color)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    on_down(this);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            // The handle covers the root (`occlude`), so button release is handled here too.
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.end_drag(cx)));
        div()
            .flex_none()
            .map(|d| if horizontal { d.w(px(GAP)).h_full() } else { d.h(px(GAP)).w_full() })
            .child(deferred(handle))
    }

    /// The area between the titlebar and the status bar: activity bar, sidebar, editor, and panel.
    pub(super) fn render_body(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let gap = px(GAP);
        // The sidebar and panel slide in/out: their content stays full size, the container
        // clips (`*_open` = 0..1). During the animation the card corners at the clipped edge are sharp.
        // Panel maximized: the editor is hidden, the panel fills the whole column.
        let maximized = self.panel.maximized && self.panel_open >= 1.;
        let panel = (self.panel_open > 0.).then(|| {
            if maximized {
                return div().flex_1().min_h_0().w_full().child(self.card(self.render_panel(window, cx)));
            }
            let full = self.panel.height + GAP;
            div()
                .flex_none()
                .w_full()
                .h(px(full * self.panel_open))
                .when(self.panel_open < 1., |d| d.overflow_hidden())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .h(px(full))
                        .child(self.sash("panel-sash", Axis::Vertical, self.panel.resizing, cx, |this| {
                            this.panel.resizing = true
                        }))
                        .child(div().flex_none().h(px(self.panel.height)).child(self.card(self.render_panel(window, cx)))),
                )
        });
        let column = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .when(!maximized, |d| {
                d.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(self.render_layout(&self.layout, Vec::new(), window, cx))
                        .children(self.render_debug_toolbar(window, cx)),
                )
            })
            .children(panel);
        // `workbench.sideBar.location`: the primary side bar (and activity bar) on the left or right;
        // the secondary side bar (Claude Code) is always on the opposite side.
        let right = self.settings.sidebar_right();
        let sidebar = (self.sidebar_open > 0.).then(|| {
            let content = div().flex_none().w(px(self.sidebar_width)).h_full().child(self.card(self.render_sidebar(window, cx)));
            let sash = self.sash("sidebar-sash", Axis::Horizontal, self.resizing_sidebar, cx, |this| this.resizing_sidebar = true);
            Self::side_slot(self.sidebar_width, self.sidebar_open, !right, content, sash)
        });
        let dock = self.dock(self.dock_agent).filter(|_| self.dock_open > 0.).map(|view| {
            let content = div().flex_none().w(px(self.dock_width)).h_full().child(self.card(self.render_dock(view, window, cx)));
            let sash = self.sash("dock-sash", Axis::Horizontal, self.resizing_dock, cx, |this| this.resizing_dock = true);
            Self::side_slot(self.dock_width, self.dock_open, right, content, sash)
        });
        let bar = self.settings.activity_bar_location != "hidden";
        let (left, right_slot) = if right { (dock, sidebar) } else { (sidebar, dock) };
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .pt(gap)
            .pb(gap)
            .when(!bar || right, |d| d.pl(gap))
            .when(!bar || !right, |d| d.pr(gap))
            .when(bar && !right, |d| d.child(self.render_activity_bar(window, cx)))
            .children(left)
            .child(column)
            .children(right_slot)
            .when(bar && right, |d| d.child(self.render_activity_bar(window, cx)))
    }

    /// Side bar container sliding in from the window edge according to `open` (0..1). `on_left`:
    /// content on the left and the sash on its right; otherwise, the sash on the left and the content stuck to the left edge
    /// of the widening container, so it slides in from the right.
    fn side_slot(width: f32, open: f32, on_left: bool, content: impl IntoElement, sash: impl IntoElement) -> impl IntoElement {
        let full = width + GAP;
        let shown = full * open;
        div().flex_none().h_full().w(px(shown)).when(open < 1., |d| d.overflow_hidden()).child(
            div()
                .relative()
                .when(on_left, |d| d.left(px(shown - full)))
                .flex()
                .w(px(full))
                .h_full()
                .map(|d| match on_left {
                    true => d.child(content).child(sash),
                    false => d.child(sash).child(content),
                }),
        )
    }

    /// Right side bar content: title and close button above the Claude Code chat.
    fn render_dock(&self, view: &gpui::Entity<crate::agent_view::AgentView>, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let searching = self.find.dock.as_ref().is_some_and(|d| d.entity_id() == view.entity_id());
        let find = self.find_bar_exit(window, cx).filter(|_| searching);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(self.color("sideBar.background"))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .h(px(35.))
                    .pl_4()
                    .pr_2()
                    .gap_2()
                    .child(
                        div()
                            .id("dock-title")
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(self.color("sideBarTitle.foreground"))
                            .child(view.read(cx).title().to_uppercase())
                            .tooltip(self.tooltip(view.read(cx).title_tip().into())),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_0p5()
                            .child({
                                // Switch to another agent in the same place (created if it doesn't exist yet).
                                let current = view.read(cx).agent();
                                div().flex().gap_0p5().children(Agent::ALL.into_iter().filter(|a| *a != current).map(|other| {
                                    self.icon_button(("dock-switch", other as usize), other.logo(), format!("Show {}", other.name()).into(), cx, move |this, window, cx| {
                                        this.open_agent_sidebar(other, window, cx);
                                    })
                                }))
                            })
                            .child(self.icon_button("dock-hide", Icon::X, "Hide Secondary Side Bar".into(), cx, |this, window, cx| {
                                this.toggle_claude_sidebar(window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(Self::embed_agent(view))
                    .when_some(find, |d, exit| d.child(self.render_find_bar(exit, window, cx))),
            )
    }

    // ---------- titlebar ----------

    /// Width of the menu titles when drawn side by side (text + `px(9.)` left-right padding).
    fn menu_bar_width(window: &Window) -> f32 {
        let font = window.text_style().font();
        crate::MENUS
            .iter()
            .map(|(title, _)| {
                let run = gpui::TextRun { len: title.len(), font: font.clone(), color: white(), background_color: None, underline: None, strikethrough: None };
                f32::from(window.text_system().shape_line((*title).into(), px(13.), &[run], None).width) + 18.
            })
            .sum()
    }

    /// A single ☰ button replacing the menu titles when the titlebar is too narrow, like VS Code.
    /// `menu == Some(MENUS.len())` means the list of menu titles is open; picking a title
    /// opens that menu's contents in the same place.
    fn render_compact_menu(&self, fg: Rgba, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let hover = self.color("menubar.selectionBackground");
        let overview = crate::MENUS.len();
        let leaving = self.menu_fade.exiting(cx.reduce_motion(), window).map(|(m, t)| (*m, Some(t)));
        let dropdown = self.menu.map(|m| (m, None)).or(leaving).map(|(m, exit)| match crate::MENUS.get(m) {
            Some((_, items)) => self.render_menu(m, items, exit, window, cx).into_any_element(),
            None => {
                let entries = (0..overview)
                    .map(|i| {
                        let run: MenuRun = Box::new(move |this, _, _| this.menu = Some(i));
                        Some((crate::MENUS[i].0.into(), Some("›".to_string()), run))
                    })
                    .collect();
                self.menu_dropdown(overview, entries, exit, cx)
            }
        });
        div()
            .id("menu-compact")
            .occlude()
            .cursor_pointer()
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded_md()
            .when(self.menu.is_some(), |d| d.bg(hover))
            .hover(move |s| s.bg(hover))
            .active(|s| s.opacity(0.8))
            .child(icon(Icon::Menu, 16., fg))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.menu = if this.menu.is_some() { None } else { Some(overview) };
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .when_some(dropdown, |d, menu| d.child(deferred(menu).with_priority(2)))
    }

    /// Menu titles in the titlebar; the open dropdown menu is painted above everything.
    fn render_menu_bar(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let hover = self.color("menubar.selectionBackground");
        let leaving = self.menu_fade.exiting(cx.reduce_motion(), window).map(|(m, t)| (*m, t));
        div().flex().items_center().children(crate::MENUS.iter().enumerate().map(|(i, (title, items))| {
            let open = self.menu == Some(i);
            let exit = leaving.filter(|(m, _)| *m == i).map(|(_, t)| t);
            div()
                .id(("menu", i))
                .occlude()
                .cursor_pointer()
                .relative()
                .flex()
                .items_center()
                .h(px(26.))
                .px(px(9.))
                .rounded_md()
                .text_size(px(13.))
                .when(open, |d| d.bg(hover))
                .hover(move |s| s.bg(hover))
                .active(|s| s.opacity(0.8))
                .child(*title)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        this.menu = if this.menu == Some(i) { None } else { Some(i) };
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                // While one menu is open, hovering another title opens that menu immediately.
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered && this.menu.is_some_and(|m| m != i) {
                        this.menu = Some(i);
                        cx.notify();
                    }
                }))
                .when(open || exit.is_some(), |d| d.child(deferred(self.render_menu(i, items, exit, window, cx)).with_priority(2)))
        }))
    }

    fn render_menu(&self, id: usize, items: &'static [crate::MenuItem], exit: Option<f32>, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let entries = self.command_entries(items, window);
        self.menu_dropdown(id, entries, exit, cx)
    }

    /// Menu item from the command table (`crate::COMMANDS`): its action is dispatched to the focused element,
    /// the shortcut is taken from the active keymap.
    pub(super) fn command_entries(&self, items: &[crate::MenuItem], window: &Window) -> Vec<MenuEntry> {
        items
            .iter()
            .map(|item| {
                let (label, command) = (*item)?;
                let action = crate::command_action(command).expect("menu command is registered (tested)");
                // The shortcut is looked up in the command's own context, not the current focus context
                // (Undo/Copy only have bindings in the `Editor` context).
                let key = match crate::command_context(command).and_then(|c| gpui::KeyContext::parse(c).ok()) {
                    Some(context) => window
                        .highest_precedence_binding_for_action_in_context(&*action(), context)
                        .map(|b| b.keystrokes().iter().map(|k| key_label(k.inner())).collect::<Vec<_>>().join(" ")),
                    None => self.shortcut(window, &*action()),
                };
                let run: MenuRun = Box::new(move |_, window, cx| window.dispatch_action(action(), cx));
                Some((label.into(), key, run))
            })
            .collect()
    }

    /// Dropdown below a menu title (or the ☰ button); `id` distinguishes its entrance animation, `exit`
    /// the exit progress of a just-closed menu.
    fn menu_dropdown(&self, id: usize, entries: Vec<MenuEntry>, exit: Option<f32>, cx: &Context<Self>) -> AnyElement {
        let list = self
            .menu_list("menu-dropdown", entries, cx)
            .absolute()
            .top(px(30.))
            .left_0()
            // Clicking outside closes the menu. Clicks in the titlebar are handled by the menu titles themselves.
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if f32::from(event.position.y) > TITLE_BAR_HEIGHT {
                    this.menu = None;
                    cx.notify();
                }
            }));
        let slide = |d: Stateful<Div>, t: f32| d.opacity(t).top(px(30. - 6. * (1. - t)));
        match exit {
            None => list.with_animation(("menu-in", id), Animation::new(Duration::from_millis(130)).with_easing(anim::ease_out_cubic), slide).into_any_element(),
            Some(t) => slide(list, t).into_any_element(),
        }
    }

    /// Dropdown menu box; `None` becomes a separator. Clicking an item closes all menus then
    /// runs its action. Positioning and closing on outside clicks are handled by the caller.
    pub(super) fn menu_list(&self, id: &'static str, entries: Vec<MenuEntry>, cx: &Context<Self>) -> Stateful<Div> {
        let selected = self.color("menu.selectionBackground");
        let selected_fg = self.color("menu.selectionForeground");
        let muted = self.color("descriptionForeground");
        div()
            .id(id)
            .occlude()
            .relative()
            .child(crate::pets::solid("menu"))
            .min_w(px(260.))
            .p_1()
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(self.color("menu.border"))
            .bg(self.color("menu.background"))
            .text_color(self.color("menu.foreground"))
            .text_size(px(13.))
            .shadow_lg()
            .cursor_default()
            .children(entries.into_iter().enumerate().map(|(j, entry)| {
                let Some((label, key, run)) = entry else {
                    return div().h(px(1.)).mx_2().my_1().bg(self.color("menu.separatorBackground")).into_any_element();
                };
                div()
                    .id(("menu-item", j))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_6()
                    .h(px(28.))
                    .px_3()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(selected).text_color(selected_fg))
                    .active(move |s| s.opacity(0.8))
                    .child(label)
                    .when_some(key, |d, k| d.child(div().text_size(px(12.)).text_color(muted).child(k)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.menu = None;
                        this.panel.menu = None;
                        this.context_menu = None;
                        run(this, window, cx);
                        cx.notify();
                    }))
                    .into_any_element()
            }))
    }

    pub(super) fn render_title_bar(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let style = self.title_bar;
        let fg = self.color(if window.is_window_active() { "titleBar.activeForeground" } else { "titleBar.inactiveForeground" });
        let hover = self.color("toolbar.hoverBackground");
        let center_hover = self.color("commandCenter.activeBackground");
        let center_border = self.color("commandCenter.activeBorder");
        let pressed = self.color("toolbar.activeBackground");
        // In macOS full screen the traffic light buttons are hidden, so no space is reserved for them.
        let left_inset = if window.is_fullscreen() { 0. } else { style.left_inset };
        let label: SharedString = match &self.project {
            Some(p) => p.name().into(),
            None => crate::APP_NAME.into(),
        };
        let width = f32::from(window.viewport_size().width);
        let center_width = if self.settings.command_center { command_center_width(width) } else { 0. };
        let compact = !menus_fit(width, center_width, left_inset + ACTIVITY_BAR_WIDTH + Self::menu_bar_width(window));

        let command_center = div()
            .id("command-center")
            .occlude()
            .relative()
            .child(crate::pets::solid("command-center"))
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .w(px(center_width))
            .h(px(26.))
            .px_3()
            .rounded_md()
            .border_1()
            .border_color(self.color("commandCenter.border"))
            .bg(self.color("commandCenter.background"))
            .cursor_pointer()
            .hover(move |s| s.bg(center_hover).border_color(center_border))
            .active(move |s| s.bg(pressed))
            .text_size(px(12.))
            .text_color(self.color("commandCenter.foreground"))
            .child(icon(Icon::Search, 14., self.color("commandCenter.foreground")))
            .child(div().truncate().child(label))
            .tooltip(self.tooltip(self.hint("Search files", &QuickOpen)))
            .on_click(cx.listener(|this, _, window, cx| this.quick_open(&QuickOpen, window, cx)));

        let fg_hsla: Hsla = fg.into();
        let control = |id: &'static str, glyph: Icon, area: WindowControlArea, danger: bool| {
            let hover_bg = if danger { rgba(0xe81123ff) } else { hover };
            div()
                .id(id)
                .group(id)
                .occlude()
                .window_control_area(area)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .w(px(46.))
                .h_full()
                .hover(move |s| s.bg(hover_bg))
                .child(icon(glyph, 16., fg_hsla).when(danger, |s| s.group_hover(id, |s| s.text_color(white()))))
        };
        let maximize = if window.is_maximized() { Icon::WinRestore } else { Icon::WinMaximize };

        div()
            .id("title-bar")
            .window_control_area(WindowControlArea::Drag)
            // macOS ignores `window_control_area`: move the window ourselves, and a double click runs the
            // system's titlebar action (System Settings: Fill/Zoom, Minimize, or nothing).
            .when(platform::MACOS, |d| {
                d.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, _| this.title_bar_pressed = true))
                    .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.title_bar_pressed = false))
                    .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, window, _| {
                        // The flag clears either way: a press that was released elsewhere doesn't start a drag.
                        if std::mem::take(&mut this.title_bar_pressed) && e.pressed_button == Some(MouseButton::Left) {
                            window.start_window_move();
                        }
                    }))
                    .on_click(|e, window, _| {
                        if e.click_count() == 2 {
                            window.titlebar_double_click();
                        }
                    })
            })
            .flex()
            .flex_none()
            .items_center()
            .h(px(TITLE_BAR_HEIGHT))
            .pl(px(left_inset))
            .bg(self.color("titleBar.activeBackground"))
            .text_color(fg)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    // macOS: no logo next to the traffic light buttons, and the menu is in the system menu bar (`app_menu`).
                    .when(!platform::MACOS, |d| {
                        d.child(
                            div()
                                .w(px(ACTIVITY_BAR_WIDTH))
                                .flex()
                                .flex_none()
                                .justify_center()
                                // The curly braces follow the titlebar text color (readable on light/dark themes);
                                // the logo's copper bar and orange dot are layered on top in their original colors.
                                .child(
                                    div()
                                        .relative()
                                        .size(px(18.))
                                        .child(icon(Icon::Logo, 18., self.color("titleBar.activeForeground")))
                                        .child(gpui::img(Icon::LogoAccent.path()).absolute().inset_0().size(px(18.))),
                                ),
                        )
                        .map(|d| if compact { d.child(self.render_compact_menu(fg, window, cx)) } else { d.child(self.render_menu_bar(window, cx)) })
                    }),
            )
            .child(div().flex().flex_none().justify_center().when(self.settings.command_center, |d| d.child(command_center)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .when(!style.draws_window_controls, |d| d.pr_2())
                    .child(
                        self.icon_button(
                            "title-sidebar",
                            Icon::Sidebar,
                            self.hint("Toggle Primary Side Bar", &ToggleSidebar),
                            cx,
                            |this, window, cx| this.toggle_sidebar(&ToggleSidebar, window, cx),
                        )
                        .occlude(),
                    )
                    .child(
                        self.icon_button(
                            "title-split",
                            Icon::Split,
                            self.hint("Split Editor Right", &SplitRight),
                            cx,
                            |this, window, cx| this.split(Axis::Horizontal, window, cx),
                        )
                        .occlude(),
                    )
                    .when(style.draws_window_controls, |d| {
                        d.child(div().w_2())
                            .child(control("win-min", Icon::WinMinimize, WindowControlArea::Min, false))
                            .child(control("win-max", maximize, WindowControlArea::Max, false))
                            .child(control("win-close", Icon::WinClose, WindowControlArea::Close, true))
                    }),
            )
    }

    // ---------- activity bar ----------

    pub(super) fn render_activity_bar(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let item = |id: &'static str,
                    glyph: Icon,
                    tip: Tip,
                    active: bool,
                    on_click: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let bright: Hsla = self.color("activityBar.foreground").into();
            let fg = self.color(if active { "activityBar.foreground" } else { "activityBar.inactiveForeground" });
            let hover = self.color("toolbar.hoverBackground");
            let pressed = self.color("toolbar.activeBackground");
            // A row as wide as the bar (holding the accent line and badge), its content a 36x36 rounded tile.
            div()
                .id(id)
                .group(id)
                .cursor_pointer()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .h(px(48.))
                .when(active, |d| {
                    // The accent line grows from the middle when the item becomes active.
                    d.child(
                        div()
                            .absolute()
                            .w(px(2.))
                            // Accent line on the edge facing the side bar.
                            .map(|d| match self.settings.sidebar_right() {
                                true => d.right_0().rounded_l(px(2.)),
                                false => d.left_0().rounded_r(px(2.)),
                            })
                            .bg(self.color("activityBar.activeBorder"))
                            .with_animation(
                                "act-indicator",
                                Animation::new(Duration::from_millis(240)).with_easing(anim::ease_out_back),
                                |d, t| {
                                    let inset = 24. - 12. * t;
                                    d.top(px(inset)).bottom(px(inset))
                                },
                            ),
                    )
                })
                .child(
                    div()
                        .id("tile")
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(40.))
                        .rounded_md()
                        .map(|d| match active {
                            true => d.bg(self.color("activityBar.activeBackground")),
                            false => d.group_hover(id, move |s| s.bg(hover)),
                        })
                        .group_active(id, move |s| s.bg(pressed))
                        .child({
                            let glyph = icon(glyph, 24., fg).group_hover(id, move |s| s.text_color(bright));
                            // The icon of a newly active item "pops" slightly, following its accent line.
                            match active {
                                true => glyph
                                    .with_animation(
                                        "act-pop",
                                        Animation::new(Duration::from_millis(280)).with_easing(anim::ease_out_back),
                                        |svg, t| {
                                            let s = 0.82 + 0.18 * t;
                                            svg.with_transformation(Transformation::scale(size(s, s)))
                                        },
                                    )
                                    .into_any_element(),
                                false => glyph.into_any_element(),
                            }
                        }),
                )
                .tooltip(self.tooltip(tip))
                .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
        };
        let on = |view| self.sidebar_visible && self.sidebar_view == view;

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
                cx.listener(|this, e: &MouseDownEvent, _, cx| this.open_context_menu(Target::ActivityBar, e.position, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .pt_1()
                    .child(item(
                        "act-explorer",
                        Icon::Files,
                        self.hint("Explorer", &ShowExplorer),
                        on(SidebarView::Explorer),
                        |this, window, cx| this.activity_click(SidebarView::Explorer, window, cx),
                    ))
                    .child(item(
                        "act-search",
                        Icon::Search,
                        self.hint("Search", &super::FindInFiles),
                        on(SidebarView::Search),
                        |this, window, cx| this.activity_click(SidebarView::Search, window, cx),
                    ))
                    .child(
                        item(
                            "act-scm",
                            Icon::Git,
                            self.hint("Source Control", &super::ShowScm),
                            on(SidebarView::Git),
                            |this, window, cx| this.activity_click(SidebarView::Git, window, cx),
                        )
                        .when(self.git.change_count() > 0, |d| {
                            let count = self.git.change_count();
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
                                    .child(self.rolling("scm-badge", count, 15., badge_label, window, cx)),
                            )
                        }),
                    )
                    .child(item(
                        "act-debug",
                        Icon::Debug,
                        self.hint("Run and Debug", &super::ShowDebug),
                        on(SidebarView::Debug),
                        |this, window, cx| this.activity_click(SidebarView::Debug, window, cx),
                    ))
                    .child(item(
                        "act-extensions",
                        Icon::Extensions,
                        self.hint("Extensions", &super::ShowExtensions),
                        on(SidebarView::Extensions),
                        |this, window, cx| this.activity_click(SidebarView::Extensions, window, cx),
                    ))
                    .child(item(
                        "act-claude",
                        Icon::ClaudeLogo,
                        self.hint("Claude Code: Sessions", &super::ShowClaudeSessions),
                        on(SidebarView::Sessions(Agent::Claude)),
                        |this, window, cx| this.activity_click(SidebarView::Sessions(Agent::Claude), window, cx),
                    ))
                    .child(item(
                        "act-codex",
                        Icon::Codex,
                        self.hint("Codex: Sessions", &super::ShowCodexSessions),
                        on(SidebarView::Sessions(Agent::Codex)),
                        |this, window, cx| this.activity_click(SidebarView::Sessions(Agent::Codex), window, cx),
                    ))
                    .child(item(
                        "act-gemini",
                        Icon::Gemini,
                        self.hint("Gemini: Sessions", &super::ShowGeminiSessions),
                        on(SidebarView::Sessions(Agent::Gemini)),
                        |this, window, cx| this.activity_click(SidebarView::Sessions(Agent::Gemini), window, cx),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .pb_1()
                    .child(item(
                        "act-settings",
                        Icon::Settings,
                        self.hint("Settings", &OpenSettingsUi),
                        false,
                        |this, window, cx| this.open_settings_ui(window, cx),
                    )),
            )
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

    // ---------- pane ----------

    /// Draw the layout node at path `path`: each pane becomes a card, separated by draggable gaps.
    pub(super) fn render_layout(&self, node: &Layout, path: Vec<usize>, window: &Window, cx: &Context<Self>) -> AnyElement {
        let (axis, children, sizes) = match node {
            Layout::Pane(id) => {
                // New (split) panes fade in.
                return self
                    .card(self.render_pane(self.pane(*id), window, cx))
                    .with_animation(
                        ("pane-in", *id),
                        Animation::new(Duration::from_millis(220)).with_easing(anim::ease_out_cubic),
                        |d, t| d.opacity(t),
                    )
                    .into_any_element();
            }
            Layout::Split(axis, children, sizes) => (*axis, children, sizes),
        };
        let recorder = {
            let (bounds, path) = (self.split_bounds.clone(), path.clone());
            canvas(move |b, _, _| bounds.borrow_mut().insert(path, b), |_, _, _, _| {})
                .absolute()
                .size_full()
        };
        let mut container = div()
            .relative()
            .size_full()
            .flex()
            .map(|d| if axis == Axis::Horizontal { d.flex_row() } else { d.flex_col() })
            .child(recorder);
        for (i, (child, &size)) in children.iter().zip(sizes).enumerate() {
            if i > 0 {
                let dragging = self.split_drag.as_ref().is_some_and(|d| d.path == path && d.index == i);
                let drag_path = path.clone();
                let id = SharedString::from(format!("split-sash-{path:?}-{i}"));
                container = container.child(self.sash(id, axis, dragging, cx, move |this| {
                    this.split_drag = Some(SplitDrag { path: drag_path.clone(), index: i });
                }));
            }
            let mut child_path = path.clone();
            child_path.push(i);
            container = container.child(
                div()
                    .flex_grow(size)
                    .flex_basis(px(0.))
                    .min_w_0()
                    .min_h_0()
                    .child(self.render_layout(child, child_path, window, cx)),
            );
        }
        container.into_any_element()
    }

    /// Pane/side bar content view at its container's size; in frames without `Workspace` changes the previous
    /// frame's render is reused unless the view itself was notified (see `Workspace::changed`).
    /// Both have the same element id (`ElementId::View`), so the state inside them (scroll, animations) is kept;
    /// uncached frames don't store their result, so the cached frame after them always renders fresh.
    fn embed<V: Render>(&self, view: &Entity<V>) -> AnyElement {
        match self.fresh {
            true => view.clone().into_any_element(),
            false => view.clone().cached(gpui::StyleRefinement::default().size_full()).into_any_element(),
        }
    }

    /// Agent tab/side bar without a cache at this level: GPUI re-renders the whole content of a cached view that
    /// is re-rendered (`window.refreshing`), so every composer decoration tick (`Pulse`) would also rebuild
    /// the transcript. Without a cache here `AgentView` (cheap) is rendered every frame, and the
    /// `Transcript` cache inside it is reused as long as its conversation doesn't change.
    fn embed_agent(view: &Entity<crate::agent_view::AgentView>) -> AnyElement {
        view.clone().into_any_element()
    }

    fn render_pane(&self, pane: &Pane, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let id = pane.id;
        let shell = div()
            .id(("pane", id))
            .track_focus(&pane.focus)
            .size_full()
            .flex()
            .flex_col()
            .on_any_mouse_down(cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                if this.active != id {
                    this.active = id;
                    cx.notify();
                }
            }));
        let Some(item) = pane.active_item() else {
            return shell.child(self.render_welcome(window));
        };
        let shell = shell.child(self.render_tab_bar(pane, window, cx));
        let view = match item {
            Item::Editor(view) => view,
            Item::Claude(chat) => {
                // The find bar also serves the agent transcript (unless searching in the right side bar).
                let find = self.find_bar_exit(window, cx).filter(|_| id == self.active && self.find.dock.is_none());
                return shell.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(Self::embed_agent(chat))
                        .when_some(find, |d, exit| d.child(self.render_find_bar(exit, window, cx))),
                );
            }
            Item::Diff(diff) => return shell.child(div().flex_1().min_h_0().child(self.embed(diff))),
            Item::Preview(preview) => {
                // The find bar also serves the preview (search in the displayed text).
                let find = self.find_bar_exit(window, cx).filter(|_| id == self.active);
                return shell.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(self.embed(preview))
                        .when_some(find, |d, exit| d.child(self.render_find_bar(exit, window, cx))),
                );
            }
            Item::Asset(asset) => return shell.child(div().flex_1().min_h_0().child(self.embed(asset))),
        };
        let focused = id == self.active;
        // A thin shadow below the breadcrumbs once the editor is scrolled (like VS Code); a child
        // after the editor so it's painted above its text.
        let shadow = (self.settings.breadcrumbs && view.read(cx).scrolled()).then(|| {
            let c = self.color("widget.shadow");
            let c = Rgba { a: c.a * 0.6, ..c };
            div()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h(px(4.))
                .bg(gpui::linear_gradient(180., gpui::linear_color_stop(c, 0.), gpui::linear_color_stop(Rgba { a: 0., ..c }, 1.)))
        });
        let content = div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(self.embed(view))
            .children(shadow)
            .when_some(self.find_bar_exit(window, cx).filter(|_| focused), |d, exit| d.child(self.render_find_bar(exit, window, cx)));
        shell.when(self.settings.breadcrumbs, |d| d.child(self.render_breadcrumbs(id, view, cx))).child(content)
    }

    /// File path relative to the project folder, then the symbols enclosing the cursor (class, function);
    /// clicking a symbol opens the file's symbol list (`@`). All separated by chevrons.
    fn render_breadcrumbs(&self, pane: usize, entity: &Entity<EditorView>, cx: &Context<Self>) -> impl IntoElement {
        let view = entity.read(cx);
        let symbols = self.lsp.outlines.get(&entity.entity_id()).map(|o| crumbs(&o.symbols, view.editor.primary().head)).unwrap_or_default();
        let path = view.editor.path();
        let parts: Vec<String> = match &path {
            Some(p) => {
                let rel = self.project.as_ref().and_then(|project| p.strip_prefix(&project.root).ok()).unwrap_or(p);
                rel.components()
                    .filter_map(|c| match c {
                        Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                        _ => None,
                    })
                    .collect()
            }
            None => vec![view.title()],
        };
        let glyph = file_icon(path.as_deref().unwrap_or(Path::new("untitled")));
        let muted = self.color("breadcrumb.foreground");
        let last = parts.len().saturating_sub(1);
        div()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| this.open_context_menu(Target::Breadcrumbs(pane, path.clone()), e.position, cx)),
            )
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(px(24.))
            .px_3()
            .overflow_hidden()
            .whitespace_nowrap()
            .bg(self.color("editor.background"))
            .text_size(px(12.))
            .text_color(muted)
            .children(parts.into_iter().enumerate().map(|(i, part)| {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .when(i > 0, |d| d.child(icon(Icon::ChevronRight, 12., muted)))
                    .when(i == last, |d| {
                        d.text_color(self.color("breadcrumb.focusForeground"))
                            .child(glyph.element(14.))
                    })
                    .child(part)
            }))
            .children(symbols.into_iter().map(|s| {
                let (glyph, key) = symbol_icon(s.kind);
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .hover(|d| d.text_color(self.color("breadcrumb.focusForeground")))
                    .child(icon(Icon::ChevronRight, 12., muted))
                    .child(icon(glyph, 14., self.color(key)))
                    .child(s.name.clone())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.active = pane;
                            this.go_to_symbol(&GoToSymbol, window, cx);
                        }),
                    )
            }))
    }

    /// Empty pane content: starting actions with their shortcuts.
    fn render_welcome(&self, window: &Window) -> AnyElement {
        let accent = self.color("focusBorder");
        let muted = self.color("descriptionForeground");
        let hover = self.color("list.hoverBackground");
        let pressed = self.color("list.activeSelectionBackground");
        let actions: [(Icon, &str, Box<dyn Action>); 6] = [
            (Icon::NewFile, "New File…", Box::new(NewFile)),
            (Icon::File, "Open File…", Box::new(Open)),
            (Icon::FolderOpen, "Open Folder…", Box::new(OpenFolder)),
            (Icon::Search, "Go to File…", Box::new(QuickOpen)),
            (Icon::Command, "Show All Commands", Box::new(CommandPalette)),
            (Icon::Settings, "Settings", Box::new(OpenSettingsUi)),
        ];
        // Staggered entrance: the title first, then each row follows.
        let count = actions.len() as f32 + 1.;
        let (span, gap) = (0.45, 0.55 / count);
        let enter = move |i: usize| {
            Animation::new(Duration::from_millis(520)).with_easing(anim::staggered(gap * i as f32, span))
        };
        let rows = actions.into_iter().enumerate().map(|(i, (glyph, label, action))| {
            let key = self.shortcut(window, &*action);
            div()
                .id(("welcome", i))
                .relative()
                .cursor_pointer()
                .flex()
                .items_center()
                .gap_3()
                .h(px(34.))
                .px_3()
                .rounded_md()
                .hover(move |s| s.bg(hover))
                .active(move |s| s.bg(pressed))
                .child(icon(glyph, 16., accent))
                .child(div().flex_1().text_size(px(13.)).text_color(self.color("foreground")).child(label))
                .when_some(key, |d, k| d.child(self.kbd(&k)))
                .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
                .with_animation(("welcome-in", i), enter(i + 1), |d, t| d.opacity(t).top(px(8. * (1. - t))))
        });
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(self.color("editor.background"))
            .child(
                div()
                    .w(px(400.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .id("welcome-title")
                            .relative()
                            .flex()
                            .items_center()
                            .gap_4()
                            .px_3()
                            .mb_6()
                            .child(
                                div()
                                    .size(px(52.))
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .rounded_xl()
                                    .bg(self.color("badge.background"))
                                    .child(icon(Icon::Logo, 28., accent)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(icon(Icon::Wordmark, 22., self.color("foreground")).w(px(22. * 177. / 46.)))
                                    .child(div().text_size(px(13.)).text_color(muted).child("A lightweight, fast native code editor.")),
                            )
                            .with_animation("welcome-title-in", enter(0), |d, t| d.opacity(t).top(px(8. * (1. - t)))),
                    )
                    .child(
                        div()
                            .px_3()
                            .pb_1()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child("START"),
                    )
                    .children(rows),
            )
            .into_any_element()
    }

    // ---------- status bar ----------

    /// Toast stack in the bottom-right corner, above the status bar: full text (long text can
    /// scroll), copy and close buttons. Appears by sliding up.
    pub(super) fn render_toasts(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let status_bar = if self.settings.status_bar_visible { STATUS_BAR_HEIGHT } else { 0. };
        let accent = self.color("errorForeground");
        let progress = match (&self.lsp.progress, self.lsp.progress_minimized) {
            (Some(p), false) => Some(
                self.render_progress_toast(p, cx)
                    .with_animation(
                        "progress-toast-in",
                        Animation::new(Duration::from_millis(220)).with_easing(anim::ease_out_cubic),
                        |d, t| d.opacity(t).mt(px(10. * (1. - t))),
                    )
                    .into_any_element(),
            ),
            // Just minimized: slides down into the status bar while fading.
            (Some(p), true) => {
                let t = self.lsp.progress_minimizing.as_ref().and_then(|c| c.progress(cx.reduce_motion(), window));
                t.map(|t| self.render_progress_toast(p, cx).relative().top(px(28. * (1. - t))).opacity(t).into_any_element())
            }
            // Just finished: fades while moving down, the reverse of appearing.
            (None, _) => self.lsp.progress_fade.exiting(cx.reduce_motion(), window).map(|(p, t)| {
                self.render_progress_toast(p, cx).relative().top(px(10. * (1. - t))).opacity(t).into_any_element()
            }),
        };
        let reduce = cx.reduce_motion();
        div().absolute().right(px(GAP * 2.)).bottom(px(status_bar + GAP * 2.)).w(px(440.)).flex().flex_col().gap_2().children(
            self.toasts.iter().filter_map(|toast| {
                let exit = match &toast.closing {
                    Some(c) => Some(c.progress(reduce, window)?),
                    None => None,
                };
                let (id, text) = (toast.id, toast.text.clone());
                let (glyph, glyph_color) = if toast.ok { (Icon::Check, self.color("terminal.ansiGreen")) } else { (Icon::Warning, accent) };
                let n = id as usize;
                let copied = self.toast_copied == Some(id);
                let toast = div()
                    .id(("toast", n))
                    .occlude()
                    .relative()
                    .child(crate::pets::solid("toast"))
                    .child({
                        let heights = self.toast_heights.clone();
                        gpui::canvas(move |b, _, _| _ = heights.borrow_mut().insert(id, b.size.height.into()), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
                    })
                    .flex()
                    .items_start()
                    .gap_2()
                    .py_2()
                    .pl_3()
                    .pr_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(self.color("menu.border"))
                    .bg(self.color("menu.background"))
                    .text_color(self.color("menu.foreground"))
                    .text_size(px(13.))
                    .shadow_lg()
                    .cursor_default()
                    .on_hover(cx.listener(move |this, hovered: &bool, _, _| {
                        if *hovered {
                            this.toast_hovered = Some(id);
                        } else if this.toast_hovered == Some(id) {
                            this.toast_hovered = None;
                        }
                    }))
                    .child(div().flex_none().pt(px(5.)).child(icon(glyph, 15., glyph_color)))
                    .child(div().id(("toast-text", n)).flex_1().min_w_0().pt(px(3.)).max_h(px(220.)).overflow_y_scroll().child(text.clone()))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .child(match copied {
                                false => self
                                    .icon_button(("toast-copy", n), Icon::Copy, "Copy".into(), cx, move |this, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                                        this.flash_toast_copied(id, cx);
                                    })
                                    .into_any_element(),
                                // After copying, the Copy icon becomes a checkmark that briefly "pops".
                                true => div()
                                    .id(("toast-copy", n))
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .justify_center()
                                    .size(px(26.))
                                    .child(icon(Icon::Check, 16., self.color("icon.foreground")).with_animation(
                                        ("toast-copied", n),
                                        Animation::new(Duration::from_millis(260)).with_easing(anim::ease_out_back),
                                        |svg, t| svg.with_transformation(Transformation::scale(size(t, t))),
                                    ))
                                    .tooltip(self.tooltip("Copied".into()))
                                    .into_any_element(),
                            })
                            .child(self.icon_button(("toast-close", n), Icon::X, "Close".into(), cx, move |this, _, cx| {
                                this.close_toast(id, cx)
                            })),
                    );
                Some(match exit {
                    None => toast
                        .with_animation(
                            ("toast-in", n),
                            Animation::new(Duration::from_millis(220)).with_easing(anim::ease_out_cubic),
                            |d, t| d.opacity(t).mt(px(10. * (1. - t))),
                        )
                        .into_any_element(),
                    // Exit: fades while shifting to the right, its room (and the gap) closing with it.
                    Some(t) => {
                        let toast = toast.flex_none().opacity(t).left(px(24. * (1. - t)));
                        match self.toast_heights.borrow().get(&id) {
                            Some(h) => div().flex_none().h(px(h * t)).mb(px(-8. * (1. - t))).child(toast).into_any_element(),
                            None => toast.into_any_element(),
                        }
                    }
                })
            }),
        )
        // Progress closest to the status bar, below ordinary messages.
        .children(progress)
    }

    /// Counter `key` rolling to `value` when it changes: up when it grows, down when it shrinks.
    /// `line` = how far the numbers travel (about a line height).
    fn rolling(&self, key: &'static str, value: usize, line: f32, label: fn(usize) -> String, window: &Window, cx: &Context<Self>) -> Div {
        const ROLL: Duration = Duration::from_millis(260);
        let now = std::time::Instant::now();
        let (old, t) = {
            let mut rolls = self.rolls.borrow_mut();
            // Seen for the first time: already at rest.
            let roll = rolls.entry(key).or_insert((value, value, now));
            if roll.0 != value {
                *roll = (value, roll.0, now);
            }
            (roll.1, now.duration_since(roll.2).as_secs_f32() / ROLL.as_secs_f32())
        };
        let number = div().relative().overflow_hidden();
        if t >= 1. || old == value || cx.reduce_motion() {
            return number.child(label(value));
        }
        self.animate(window);
        let (t, from) = (anim::ease_out_cubic(t), if value > old { line } else { -line });
        number
            .child(div().relative().top(px(from * (1. - t))).child(label(value)))
            .child(div().absolute().left_0().top(px(-from * t)).opacity(1. - t).child(label(old)))
    }

    /// Progress bar `height` tall: width follows the percentage (sliding to the new value), or
    /// without a percentage a bar segment sweeps back and forth.
    fn progress_bar(&self, id: &'static str, p: &Progress, height: f32, cx: &Context<Self>) -> Div {
        let fill = self.color("progressBar.background");
        let reduce = cx.reduce_motion();
        let bar = match p.percentage {
            Some(pct) => div()
                .h_full()
                .rounded_full()
                .bg(fill)
                .with_spring(SharedString::from(format!("{id}-fill")), SpringAnimation::new(anim::SPRING).to(pct as f32 / 100.), |d, v| {
                    d.w(relative(v.clamp(0., 1.)))
                })
                .into_any_element(),
            None => div()
                .absolute()
                .top_0()
                .h_full()
                .w(relative(0.3))
                .rounded_full()
                .bg(fill)
                .with_animation(SharedString::from(format!("{id}-sweep")), anim::looped(Duration::from_millis(1400)), move |d, t| {
                    d.left(relative(if reduce { 0.35 } else { 1.3 * t - 0.3 }))
                })
                .into_any_element(),
        };
        div().relative().h(px(height)).overflow_hidden().rounded_full().bg(self.color("toolbar.activeBackground")).child(bar)
    }

    /// Progress toast (server install, indexing): title, percentage, last detail, and progress
    /// bar. The Output button opens its history; the minimize button shrinks it into a
    /// status bar item (`render_progress_item`) that expands it again when clicked.
    fn render_progress_toast(&self, p: &Progress, cx: &Context<Self>) -> Stateful<Div> {
        let muted = self.color("descriptionForeground");
        div()
            .id("progress-toast")
            .occlude()
            .relative()
            .child(crate::pets::solid("progress-toast"))
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt_1()
            .pb_3()
            .pl_3()
            .pr_2()
            .rounded_lg()
            .border_1()
            .border_color(self.color("menu.border"))
            .bg(self.color("menu.background"))
            .text_color(self.color("menu.foreground"))
            .text_size(px(13.))
            .shadow_lg()
            .cursor_default()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(p.title.clone()))
                    .children(p.percentage.map(|pct| div().flex_none().text_color(muted).child(format!("{pct}%"))))
                    .child(self.icon_button("progress-toast-output", Icon::FileText, "Show Output".into(), cx, |this, window, cx| {
                        this.show_panel(PanelTab::Output, window, cx)
                    }))
                    .child(self.icon_button("progress-toast-minimize", Icon::Minus, "Minimize".into(), cx, |this, _, cx| {
                        this.lsp.progress_minimized = true;
                        this.lsp.progress_minimizing = Some(anim::Closing::new(()));
                        cx.notify();
                    })),
            )
            .when(!p.message.is_empty(), |d| d.child(div().pr_2().truncate().text_size(px(12.)).text_color(muted).child(p.message.clone())))
            .child(self.progress_bar("progress-toast", p, 4., cx).mr_2())
    }

    pub(super) fn render_status_bar(&self, view: Option<&EditorView>, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        // Plain item; clickable ones add their own cursor and hover highlight.
        let item = |id: &'static str| div().id(id).flex().flex_none().items_center().gap_1().h_full().px_2();
        // During a debug session the status bar changes color, like VS Code.
        let (bar_bg, bar_fg) = match self.debug.is_active() {
            true => ("statusBar.debuggingBackground", "statusBar.debuggingForeground"),
            false => ("statusBar.background", "statusBar.foreground"),
        };

        let mut left = div().flex().items_center().h_full().min_w_0();
        if let Some(project) = &self.project {
            let fg = self.color("statusBarItem.remoteForeground");
            left = left.child(
                div()
                    .id("sb-project")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .h_full()
                    .px_3()
                    .bg(self.color("statusBarItem.remoteBackground"))
                    .text_color(fg)
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.85))
                    .active(|s| s.opacity(0.7))
                    .child(icon(Icon::FolderOpen, 13., fg))
                    .child(project.name().to_string())
                    .on_click(cx.listener(|this, _, _, cx| this.show_sidebar(SidebarView::Explorer, cx))),
            );
        }
        // Branch of the active file's repo (may be a nested repo), or the repo selected in Source Control,
        // then the sync status with its upstream.
        if let Some((repo, status)) = self.active_git(cx)
            && let Some(branch) = &status.branch
        {
            let fg = self.color(bar_fg);
            let hover = self.color("statusBarItem.hoverBackground");
            left = left.child(
                item("sb-branch")
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .active(|s| s.opacity(0.7))
                    .child(icon(Icon::Git, 13., fg))
                    .child(branch.to_string())
                    .tooltip(self.tooltip(format!("{branch} (Git) — Checkout Branch…").into()))
                    .on_click(cx.listener(|this, _, window, cx| this.pick_branch(BranchPick::Checkout, None, window, cx))),
            );
            let root = repo.root.clone();
            let (op, tip) = match (&self.git.busy, &status.upstream) {
                (Some(busy), _) => (None, busy.to_string()),
                (None, Some(up)) => (Some(Remote::Sync), format!("{branch} → {up}: pull {} and push {} commits", status.behind, status.ahead)),
                (None, None) => (Some(Remote::Publish), format!("Publish {branch}")),
            };
            let reduce = cx.reduce_motion();
            let spin = icon(Icon::Refresh, 13., fg).with_animation(
                "sb-sync-spin",
                anim::looped(Duration::from_millis(1200)),
                move |svg, t| svg.with_transformation(Transformation::rotate(radians(if reduce { 0. } else { -t * std::f32::consts::TAU }))),
            );
            let show = branch != "HEAD" && !status.unborn;
            left = left.when(show, |left| {
                left.child(
                    item("sb-sync")
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .active(|s| s.opacity(0.7))
                        .map(|d| match op {
                            None => d.child(spin),
                            Some(Remote::Publish) => d.child(icon(Icon::ArrowUp, 13., fg)),
                            Some(_) if status.ahead + status.behind == 0 => d.child(icon(Icon::Refresh, 13., fg)),
                            Some(_) => d.child(icon(Icon::Refresh, 13., fg)).child(format!("{}↓ {}↑", status.behind, status.ahead)),
                        })
                        .tooltip(self.tooltip(tip.into()))
                        .when_some(op, |d, op| {
                            d.on_click(cx.listener(move |this, _, window, cx| this.git_remote(op, Some(root.clone()), window, cx)))
                        }),
                )
            });
        }
        if let Some(debug) = self.render_debug_status(self.color(bar_fg), cx) {
            left = left.child(debug);
        }
        if self.lsp.is_running() {
            let (errors, warnings) = self.lsp.counts();
            let fg = self.color(bar_fg);
            let hover = self.color("statusBarItem.hoverBackground");
            left = left.child(
                item("sb-problems")
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .active(|s| s.opacity(0.7))
                    .tooltip(self.tooltip("Problems".into()))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_problems(window, cx)))
                    .child(icon(Icon::CircleX, 13., fg))
                    .child(self.rolling("errors", errors, 20., |n| n.to_string(), window, cx))
                    .child(div().w(px(4.)))
                    .child(icon(Icon::Warning, 13., fg))
                    .child(self.rolling("warnings", warnings, 20., |n| n.to_string(), window, cx)),
            );
        }
        // A downloaded update stays visible here until it is installed (the toast disappears by itself).
        if let Some((tag, _)) = &self.update {
            let fg = self.color(bar_fg);
            let hover = self.color("statusBarItem.hoverBackground");
            left = left.child(
                item("sb-update")
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .active(|s| s.opacity(0.7))
                    .child(icon(Icon::ArrowDown, 13., fg))
                    .child("Restart to Update")
                    .tooltip(self.tooltip(format!("Tubruk {tag} is ready to install").into()))
                    .on_click(cx.listener(|this, _, window, cx| this.restart_to_update(window, cx))),
            );
        }
        let mut right: Vec<AnyElement> = Vec::new();
        if let Some(blame) = &self.git.blame_status {
            let hover = self.color("statusBarItem.hoverBackground");
            let (hash, root) = (blame.hash.clone(), blame.root.clone());
            right.push(
                item("sb-blame")
                    .when(hash.is_some(), |d| d.cursor_pointer().hover(move |s| s.bg(hover)).active(|s| s.opacity(0.7)))
                    .child(icon(Icon::Git, 13., self.color(bar_fg)))
                    .child(blame.text.clone())
                    .tooltip(self.tooltip(blame.tooltip.clone().into()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(hash) = &hash {
                            this.open_commit_by_hash(root.clone(), hash.clone(), window, cx);
                        }
                    }))
                    .into_any_element(),
            );
        }
        // Minimized progress toast: title, percentage, and a mini bar; click expands it again.
        if let Some(p) = self.lsp.progress.as_ref().filter(|_| self.lsp.progress_minimized) {
            let hover = self.color("statusBarItem.hoverBackground");
            let pct = p.percentage.map(|v| format!(" {v}%")).unwrap_or_default();
            right.push(
                item("sb-progress")
                    .gap_2()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .active(|s| s.opacity(0.7))
                    .child(format!("{}{pct}", p.title))
                    .child(self.progress_bar("sb-progress", p, 3., cx).w(px(48.)))
                    .tooltip(self.tooltip("Show progress".into()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.lsp.progress_minimized = false;
                        this.lsp.progress_minimizing = None;
                        cx.notify();
                    }))
                    // Appears following the toast that slides down here.
                    .with_animation(
                        "sb-progress-in",
                        Animation::new(Duration::from_millis(260)).with_easing(anim::ease_out_cubic),
                        |d, t| d.opacity(t),
                    )
                    .into_any_element(),
            );
        }
        if let Some(view) = view {
            let editor = &view.editor;
            let buffer = editor.buffer();
            let (line, col) = buffer.offset_to_point(editor.primary().head);
            let selected = editor.primary().range().len();
            let position = match selected {
                0 => format!("Ln {}, Col {}", line + 1, col + 1),
                n => format!("Ln {}, Col {} ({n} selected)", line + 1, col + 1),
            };
            right.push(item("sb-position").child(position).into_any_element());
            let cursors = editor.selections().len();
            if cursors > 1 {
                right.push(item("sb-cursors").child(format!("{cursors} selections")).into_any_element());
            }
            let indent = match view.indentation() {
                (true, size) => format!("Spaces: {size}"),
                (false, size) => format!("Tab Size: {size}"),
            };
            right.push(item("sb-indent").child(indent).into_any_element());
            right.push(item("sb-encoding").child("UTF-8").into_any_element());
            right.push(item("sb-eol").child(buffer.line_ending.label()).into_any_element());
            let path = editor.path();
            let glyph = file_icon(path.as_deref().unwrap_or(Path::new("")));
            let language = path.as_deref().map_or("Plain Text", syntax::language_name);
            right.push(
                item("sb-language")
                    .child(glyph.element(13.))
                    .child(language)
                    .into_any_element(),
            );
        }
        // Empty while no app is playing media.
        right.push(self.media.clone().into_any_element());

        div()
            .flex()
            .flex_none()
            .justify_between()
            .items_center()
            .h(px(STATUS_BAR_HEIGHT))
            .pr_1()
            .text_size(px(12.))
            .bg(self.color(bar_bg))
            .text_color(self.color(bar_fg))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, _, cx| this.open_context_menu(Target::StatusBar, e.position, cx)),
            )
            .child(left.overflow_hidden().whitespace_nowrap())
            .child(div().flex().flex_none().h_full().items_center().children(right))
    }
}

#[cfg(test)]
mod tests {
    use super::{badge_label, command_center_width, hint_text, mac_key_label, menus_fit, pc_key_label};

    #[test]
    fn hint_shows_the_shortcut_only_when_there_is_one() {
        assert_eq!(hint_text(&"Explorer".into(), Some("Ctrl+Shift+E".into())), "Explorer (Ctrl+Shift+E)");
        assert_eq!(hint_text(&"Explorer".into(), None), "Explorer");
    }

    #[test]
    fn menus_collapse_when_titlebar_is_narrow() {
        // The built-in menus are ±470 px wide (logo + titles): fits at 1600, not at 1280 with zoom +1 (1067).
        let fits = |w: f32| menus_fit(w, command_center_width(w), 470.);
        assert_eq!((fits(1920.), fits(1600.), fits(1067.), fits(800.)), (true, true, false, false));
        assert_eq!((command_center_width(2000.), command_center_width(400.)), (380., 160.));
    }

    #[test]
    fn badge_label_shows_hundreds_and_shortens_thousands() {
        assert_eq!(badge_label(52), "52");
        assert_eq!(badge_label(999), "999");
        assert_eq!(badge_label(1000), "1K");
        assert_eq!(badge_label(1500), "1K+");
        assert_eq!(badge_label(12345), "12K+");
    }

    #[test]
    fn key_labels_per_os() {
        let k = |s: &'static str| gpui::Keystroke::parse(s).unwrap();
        assert_eq!(pc_key_label(&k("ctrl-shift-p")), "Ctrl+Shift+P");
        assert_eq!(mac_key_label(&k("cmd-shift-p")), "⇧⌘P");
        assert_eq!(mac_key_label(&k("ctrl-alt-cmd-left")), "⌃⌥⌘←");
        assert_eq!(mac_key_label(&k("ctrl-`")), "⌃`");
    }
}
