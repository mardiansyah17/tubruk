//! Chrome-style pane tab bar: the active tab has rounded corners with concave corners at its foot that
//! merge with the editor, other tabs are separated by thin lines. Tabs are dragged right in their strip: that
//! tab sticks to the cursor, other tabs shift animatedly to make room, and on release the tab
//! glides into its slot. Pulled out of the strip, the tab floats and can be dropped onto another pane.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, ClickEvent, Context, EntityId, Hsla, MouseButton, MouseDownEvent, Pixels, Point,
    SharedString, SpringAnimation, Window, canvas, div, prelude::*, px, transparent_black,
};

use super::chrome::{MenuEntry, item};
use super::context_menu::Target;
use super::{CloseActiveEditor, Item, OpenClaude, OpenCodex, OpenGemini, Pane, ShowMarkdownPreview, ShowMarkdownPreviewToSide, ShowMarkdownSource, SplitDown, SplitRight, ToggleTabLock, Workspace};
use crate::anim;
use crate::icons::{Icon, icon};

/// Height of the tab strip including its bottom line (px).
const STRIP_HEIGHT: f32 = 32.;
pub(super) const TAB_BAR_HEIGHT: f32 = STRIP_HEIGHT;
const TAB_RADIUS: f32 = 8.;
/// Duration for the active tab's body to glide to the newly activated tab.
const TAB_GLIDE: Duration = Duration::from_millis(240);

/// Tab icon pulsing once after the user saves.
const SAVED_PULSE: Duration = Duration::from_millis(520);

/// The 15 px icon swelling and settling at time `t` (0..1), with a ring spreading out of it.
fn saved_pulse(glyph: &crate::icons::FileIcon, t: f32, accent: gpui::Rgba) -> gpui::AnyElement {
    let centered = |size: f32| div().absolute().top(px((15. - size) / 2.)).left(px((15. - size) / 2.)).size(px(size));
    let (swell, spread) = (15. * (1. + 0.3 * (t * std::f32::consts::PI).sin()), 12. + 14. * anim::ease_out_cubic(t));
    div()
        .relative()
        .flex_none()
        .size(px(15.))
        .child(centered(spread).rounded_full().border_2().border_color(gpui::Rgba { a: 0.8 * (1. - t), ..accent }))
        .child(centered(swell).child(glyph.element(swell)))
        .into_any_element()
}

/// Minimum mouse movement before a click counts as a drag (px).
const DRAG_THRESHOLD: f32 = 4.;
/// How far the cursor may leave the strip vertically before the tab detaches from the strip.
const DETACH_DISTANCE: f32 = 40.;
/// Time constant of the shift animation (seconds): ~95% of the distance covered in 3τ.
const SLIDE_TAU: f32 = 0.05;

/// The tab being pressed/dragged.
pub(super) struct TabDrag {
    view: Item,
    pub(super) pane: usize,
    /// Initial index of the tab in its pane.
    from: usize,
    /// Cursor position relative to the tab's top-left corner when pressed.
    grab: Point<f32>,
    start: Point<f32>,
    mouse: Point<f32>,
    /// Already past the drag threshold.
    pub(super) moved: bool,
    /// Cursor outside the source pane's strip: the tab floats following the cursor.
    detached: bool,
    /// Target index if released now (within the source pane).
    target: usize,
}

/// A tab just closed, still shown while the gap it leaves closes.
pub(super) struct ClosedTab {
    pane: usize,
    view: Item,
    /// Left edge relative to the strip, and original width.
    left: f32,
    width: f32,
    /// Remaining width, shrinking in step with the tabs sliding in from the right.
    gap: f32,
}

/// Target index of tab `from` whose left edge is now at `left`. `slots` = original (left, width) of each
/// tab. A tab on the left is passed when the dragged tab's left edge crosses its midpoint, a tab on the
/// right when its right edge crosses its midpoint. Thresholds come from the original positions, so it doesn't
/// flip back and forth even when tab widths differ.
fn reorder_target(slots: &[(f32, f32)], from: usize, left: f32) -> usize {
    let right = left + slots[from].1;
    let center = |(l, w): (f32, f32)| l + w / 2.;
    let before = slots[..from].iter().filter(|s| left >= center(**s)).count();
    let passed = slots[from + 1..].iter().filter(|s| right > center(**s)).count();
    before + passed
}

/// Insertion index among the other tabs (target pane) for the cursor at `x`.
fn insert_index(slots: &[(f32, f32)], x: f32) -> usize {
    slots.iter().filter(|(l, w)| l + w / 2. < x).count()
}

/// Shift of the tab at index `j` so there is a gap for tab `from` (width `width`) at `target`.
fn shift_for(j: usize, from: usize, target: usize, width: f32) -> f32 {
    if from < j && j <= target {
        -width
    } else if target <= j && j < from {
        width
    } else {
        0.
    }
}

fn pt(p: Point<Pixels>) -> Point<f32> {
    Point { x: f32::from(p.x), y: f32::from(p.y) }
}

impl Workspace {
    /// Left position (without animated shift) and width of each tab of `pane` from the last frame.
    pub(super) fn slots(&self, pane: usize) -> Vec<(f32, f32)> {
        let bounds = self.tab_bounds.borrow();
        self.pane(pane).items.iter().map(|v| bounds.get(&v.entity_id()).copied().unwrap_or_default()).collect()
    }

    fn strip_at(&self, pos: Point<f32>) -> Option<usize> {
        let point = Point { x: px(pos.x), y: px(pos.y) };
        self.strip_bounds.borrow().iter().find(|(_, b)| b.contains(&point)).map(|(id, _)| *id)
    }

    /// Left of the dragged tab while stuck in the strip: follows the cursor, clamped to the row of tabs.
    fn dragged_left(&self, drag: &TabDrag) -> f32 {
        let slots = self.slots(drag.pane);
        let width = slots.get(drag.from).map_or(0., |s| s.1);
        let left = drag.mouse.x - drag.grab.x;
        let (Some(first), Some(last)) = (slots.first(), slots.last()) else { return left };
        left.clamp(first.0, (last.0 + last.1 - width).max(first.0))
    }

    fn start_tab_drag(&mut self, pane: usize, index: usize, event: &MouseDownEvent) {
        let view = self.pane(pane).items[index].clone();
        let pos = pt(event.position);
        let left = self.tab_bounds.borrow().get(&view.entity_id()).map_or(pos.x, |s| s.0)
            + self.tab_offsets.get(&view.entity_id()).copied().unwrap_or(0.);
        let top = self.strip_bounds.borrow().get(&pane).map_or(pos.y, |b| f32::from(b.top()));
        self.tab_drag = Some(TabDrag {
            view,
            pane,
            from: index,
            grab: Point { x: pos.x - left, y: pos.y - top },
            start: pos,
            mouse: pos,
            moved: false,
            detached: false,
            target: index,
        });
    }

    /// Mouse moved while a tab is pressed. `false` if no tab is pressed.
    pub(super) fn tab_drag_move(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let Some(drag) = &self.tab_drag else { return false };
        let pos = pt(position);
        let moved = drag.moved || (pos.x - drag.start.x).abs() > DRAG_THRESHOLD || (pos.y - drag.start.y).abs() > DRAG_THRESHOLD;
        if !moved {
            return true;
        }
        let own = self.strip_bounds.borrow().get(&drag.pane).copied();
        let detached = own.is_none_or(|b| (pos.y - f32::from(b.center().y)).abs() > DETACH_DISTANCE)
            || self.strip_at(pos).is_some_and(|p| p != drag.pane);
        let (pane, from) = (drag.pane, drag.from);
        let drag = self.tab_drag.as_mut().expect("checked above");
        drag.mouse = pos;
        drag.moved = true;
        drag.detached = detached;
        if !detached {
            let drag = self.tab_drag.as_ref().expect("checked above");
            let slots = self.slots(pane);
            let target = reorder_target(&slots, from, self.dragged_left(drag));
            self.tab_drag.as_mut().expect("checked above").target = target;
        }
        cx.notify();
        true
    }

    /// Button released: move the tab to its target and let everything glide to the new slots.
    pub(super) fn end_tab_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.tab_drag.take() else { return };
        if !drag.moved {
            return cx.notify();
        }
        let id = drag.view.entity_id();
        let slots = self.slots(drag.pane);
        let width = slots.get(drag.from).map_or(0., |s| s.1);
        let visual_left = if drag.detached { drag.mouse.x - drag.grab.x } else { self.dragged_left(&drag) };
        let (to_pane, to) = match self.strip_at(drag.mouse) {
            Some(p) if p != drag.pane => {
                (p, insert_index(&self.slots(p), drag.mouse.x))
            }
            _ if drag.detached => (drag.pane, drag.from),
            _ => (drag.pane, drag.target),
        };

        // Left of the new slot = left of the first tab + width of the other tabs before `to`.
        let target_slots = self.slots(to_pane);
        let others: Vec<(f32, f32)> = match to_pane == drag.pane {
            true => target_slots.iter().enumerate().filter(|(j, _)| *j != drag.from).map(|(_, s)| *s).collect(),
            false => target_slots.clone(),
        };
        let first = target_slots.first().map(|s| s.0).or_else(|| {
            self.strip_bounds.borrow().get(&to_pane).map(|b| f32::from(b.left()) + TAB_RADIUS)
        });
        let slot_left = first.unwrap_or(visual_left) + others.iter().take(to).map(|s| s.1).sum::<f32>();

        // Tabs that already shifted really are in their new slot now; tabs in another target pane that
        // got pushed right start from their old position.
        let ids = |pane: usize| self.pane(pane).items.iter().map(|v| v.entity_id()).collect::<Vec<_>>();
        let (source, pushed) = (ids(drag.pane), if to_pane == drag.pane { Vec::new() } else { ids(to_pane) });
        for (j, view) in source.iter().chain(&pushed).enumerate() {
            let pushed_right = j >= source.len() && j - source.len() >= to;
            self.tab_offsets.insert(*view, if pushed_right { -width } else { 0. });
        }
        self.tab_offsets.insert(id, visual_left - slot_left);
        self.move_item(&drag.view, to_pane, to, cx);
        if to_pane != drag.pane && self.pane(drag.pane).items.is_empty() && self.panes.len() > 1 {
            self.remove_pane(drag.pane, window, cx);
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    fn move_item(&mut self, view: &Item, to_pane: usize, to: usize, cx: &mut Context<Self>) {
        let Some((from_pane, from)) =
            self.panes.iter().find_map(|p| Some((p.id, p.items.iter().position(|v| v == view)?)))
        else {
            return;
        };
        let source = self.pane_mut(from_pane);
        let view = source.items.remove(from);
        if source.active > from || source.active >= source.items.len() {
            source.active = source.active.saturating_sub(1);
        }
        let target = self.pane_mut(to_pane);
        let to = to.min(target.items.len());
        target.items.insert(to, view);
        target.active = to;
        self.active = to_pane;
        cx.notify();
    }

    /// Tab `view` of `pane` is about to be removed: keep showing it while the gap closes.
    pub(super) fn keep_closed_tab(&mut self, pane: usize, view: &Item) {
        let id = view.entity_id();
        let bounds = self.tab_bounds.borrow().get(&id).copied();
        let strip = self.strip_bounds.borrow().get(&pane).map(|b| f32::from(b.left()));
        if let (Some((left, width)), Some(strip)) = (bounds.filter(|b| b.1 > 0.), strip) {
            let left = left - strip + self.tab_offsets.get(&id).copied().unwrap_or(0.);
            self.closed_tabs.push(ClosedTab { pane, view: view.clone(), left, width, gap: width });
        }
    }

    /// One step of the tab shift animation (called every render). Requests the next frame while
    /// some tab hasn't arrived yet.
    pub(super) fn step_tab_animation(&mut self, window: &mut Window) {
        let mut targets: HashMap<EntityId, f32> = HashMap::new();
        if let Some(drag) = self.tab_drag.as_ref().filter(|d| d.moved) {
            let slots = self.slots(drag.pane);
            let width = slots.get(drag.from).map_or(0., |s| s.1);
            // A tab floating out leaves a gap that the tabs after it close.
            let target = if drag.detached { slots.len().saturating_sub(1) } else { drag.target };
            for (j, view) in self.pane(drag.pane).items.iter().enumerate() {
                targets.insert(view.entity_id(), shift_for(j, drag.from, target, width));
            }
        }
        let now = Instant::now();
        let dt = self.tab_anim_at.map_or(1. / 60., |t| (now - t).as_secs_f32()).min(0.05);
        let k = 1. - (-dt / SLIDE_TAU).exp();
        let dragged = self.tab_drag.as_ref().filter(|d| d.moved).map(|d| d.view.entity_id());
        let mut moving = false;
        for view in self.panes.iter().flat_map(|p| &p.items) {
            let id = view.entity_id();
            if Some(id) == dragged {
                self.tab_offsets.remove(&id);
                continue;
            }
            let target = targets.get(&id).copied().unwrap_or(0.);
            let current = self.tab_offsets.entry(id).or_insert(0.);
            *current += (target - *current) * k;
            if (target - *current).abs() < 0.5 {
                *current = target;
            } else {
                moving = true;
            }
        }
        self.closed_tabs.retain_mut(|t| {
            t.gap -= t.gap * k;
            t.gap >= 1.
        });
        if moving || !self.closed_tabs.is_empty() {
            self.tab_anim_at = Some(now);
            self.animate(window);
        } else {
            self.tab_anim_at = None;
        }
    }

    /// Context menu for tab `view` in `pane`. The tab position is looked up when an item is chosen, because tabs
    /// can shift while the menu is open.
    pub(super) fn tab_menu(&self, pane: usize, view: &Item, window: &Window, cx: &Context<Self>) -> Vec<MenuEntry> {
        let Some(p) = self.panes.iter().find(|p| p.id == pane) else { return Vec::new() };
        let Some(index) = p.items.iter().position(|v| v == view) else { return Vec::new() };
        // Other tabs in the pane matching `keep`, computed when chosen.
        let close_where = |keep: fn(usize, usize, &Item, &gpui::App) -> bool| {
            let view = view.clone();
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                let Some(p) = this.panes.iter().find(|p| p.id == pane) else { return };
                let Some(at) = p.items.iter().position(|v| *v == view) else { return };
                let items: Vec<Item> = p.items.iter().enumerate().filter(|(i, v)| keep(*i, at, v, cx)).map(|(_, v)| v.clone()).collect();
                this.close_items(pane, items, window, cx);
            }
        };
        let close = view.clone();
        let key = |action: &dyn gpui::Action| self.shortcut(window, action);
        let count = p.items.len();
        let mut entries = vec![item("Close", key(&CloseActiveEditor), move |this, window, cx| this.close_item(pane, close.clone(), window, cx))];
        if count > 1 {
            entries.push(item("Close Others", None, close_where(|i, at, _, _| i != at)));
        }
        if index + 1 < count {
            entries.push(item("Close to the Right", None, close_where(|i, at, _, _| i > at)));
        }
        entries.extend([
            item("Close Saved", None, close_where(|_, _, v, cx| !v.is_dirty(cx))),
            item("Close All", None, close_where(|_, _, _, _| true)),
        ]);
        let lock = view.clone();
        let label = if self.is_locked(view) { "Unlock Tab" } else { "Lock Tab" };
        entries.extend([None, item(label, key(&ToggleTabLock), move |this, _, cx| this.toggle_tab_lock(&lock, cx))]);
        if let Some(path) = view.editor().and_then(|v| v.read(cx).editor.path()) {
            entries.push(None);
            entries.extend(self.path_items(&path));
            entries.push(None);
            entries.extend(self.reveal_items(&path));
        }
        if view.editor().is_some() {
            let (right, down) = (view.clone(), view.clone());
            entries.extend([
                None,
                item("Split Right", key(&SplitRight), move |this, window, cx| this.split_tab(pane, &right, gpui::Axis::Horizontal, window, cx)),
                item("Split Down", key(&SplitDown), move |this, window, cx| this.split_tab(pane, &down, gpui::Axis::Vertical, window, cx)),
            ]);
        }
        entries
    }

    /// Activate tab `view` then split its pane in direction `axis`.
    fn split_tab(&mut self, pane: usize, view: &Item, axis: gpui::Axis, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.panes.iter().find(|p| p.id == pane).and_then(|p| p.items.iter().position(|v| v == view)) else { return };
        self.activate(pane, Some(i), window, cx);
        self.split(axis, window, cx);
    }

    /// The tab floating with the cursor after being pulled out of the strip.
    pub(super) fn render_tab_ghost(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let drag = self.tab_drag.as_ref().filter(|d| d.moved && d.detached)?;
        let glyph = drag.view.glyph(cx);
        let width = self.tab_bounds.borrow().get(&drag.view.entity_id()).map_or(160., |s| s.1);
        Some(
            div()
                .absolute()
                .left(px(drag.mouse.x - drag.grab.x))
                .top(px(drag.mouse.y - drag.grab.y))
                .w(px(width))
                .h(px(STRIP_HEIGHT))
                .flex()
                .items_center()
                .gap(px(6.))
                .pl_3()
                .rounded(px(TAB_RADIUS))
                .border_1()
                .border_color(self.color("focusBorder"))
                .bg(self.color("tab.activeBackground"))
                .shadow_lg()
                .opacity(0.92)
                .text_size(px(13.))
                .text_color(self.color("tab.activeForeground"))
                .child(glyph.element(15.))
                .child(div().truncate().child(drag.view.title(cx))),
        )
    }

    pub(super) fn render_tab_bar(&self, pane: &Pane, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let id = pane.id;
        let focused = id == self.active;
        let strip_bg = self.color("editorGroupHeader.tabsBackground");
        let active_bg = self.color("tab.activeBackground");
        let tab_hover = self.color("tab.hoverBackground");
        let separator = self.color("tab.border");
        // Strip and active tab border lines: the card hairline is made opaque so it doesn't thicken when
        // overlapping the card's top line.
        let line = strip_bg.blend(self.hairline());
        let close_hover = self.color("toolbar.hoverBackground");
        let r = px(TAB_RADIUS);
        let drag = self.tab_drag.as_ref().filter(|d| d.moved);
        let count = pane.items.len();
        // Switching tabs: the active tab body glides from the old tab to the new tab's position and width (bounds
        // from the last frame). Only while gliding is that body drawn separately; otherwise (at rest,
        // dragged, tabs still shifting or not yet measured) it stays inside the active tab.
        let target = pane
            .items
            .get(pane.active)
            .map(|v| v.entity_id())
            .filter(|e| drag.is_none() && self.tab_offsets.get(e).is_none_or(|o| *o == 0.) && !cx.reduce_motion())
            .and_then(|e| {
                let (left, width) = *self.tab_bounds.borrow().get(&e)?;
                let strip = self.strip_bounds.borrow().get(&id)?.left();
                Some((left - f32::from(strip), width))
            });
        let floating = {
            let mut glides = self.tab_glide.borrow_mut();
            match target {
                Some((x, w)) => {
                    let g = glides.entry(id).or_insert_with(|| (anim::Tween::new(x, TAB_GLIDE), anim::Tween::new(w, TAB_GLIDE)));
                    let (x, w) = (g.0.drive(x, false, window, &self.frame), g.1.drive(w, false, window, &self.frame));
                    let now = Instant::now();
                    (g.0.is_running(now) || g.1.is_running(now)).then_some((x, w))
                }
                None => {
                    glides.remove(&id);
                    None
                }
            }
        };
        let previewable = pane.active_item().and_then(Item::editor).is_some_and(|v| super::previewable(v.read(cx)).is_some());
        let preview = pane.active_item().is_some_and(|i| i.preview_source(cx).is_some());

        let paths: Vec<Option<PathBuf>> = pane
            .items
            .iter()
            .map(|v| match v {
                Item::Editor(view) => view.read(cx).editor.path(),
                Item::Asset(view) => Some(view.read(cx).path().to_path_buf()),
                _ => None,
            })
            .collect();
        let hints = tab_hints(&paths);
        let hint_fg = self.color("descriptionForeground");

        let tabs = pane.items.iter().enumerate().map(|(i, view)| {
            let entity = view.entity_id();
            let active = i == pane.active;
            let dragged = drag.is_some_and(|d| d.view == *view);
            let dirty = view.is_dirty(cx);
            let glyph = view.glyph(cx);
            let fg = self.color(match (active, focused) {
                (true, true) => "tab.activeForeground",
                (true, false) => "tab.unfocusedActiveForeground",
                _ => "tab.inactiveForeground",
            });
            let fg_hsla: Hsla = fg.into();
            // Close button: × always shown on the active tab, appears on hover on other tabs.
            // Modified documents show ● which turns into × when the button is hovered.
            let x = icon(Icon::X, 14., if active && !dirty { fg_hsla } else { transparent_black() }).map(|s| {
                if dirty {
                    s.group_hover("tab-close", move |s| s.text_color(fg_hsla))
                } else if !active {
                    s.group_hover("tab", move |s| s.text_color(fg_hsla))
                } else {
                    s
                }
            });
            let close_view = view.clone();
            let close = div()
                .id("close")
                .group("tab-close")
                .relative()
                .size(px(20.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded_full()
                .hover(move |s| s.bg(close_hover))
                .cursor_pointer()
                // The ● dot "pops" when the document changes and shrinks away when saved.
                .child(
                    div()
                        .absolute()
                        .rounded_full()
                        .bg(fg)
                        .group_hover("tab-close", |s| s.bg(transparent_black()))
                        .with_spring(("dirty", entity), SpringAnimation::new(anim::SPRING).to(dirty), |d, v| {
                            let size = 8. * v.0.max(0.);
                            d.size(px(size)).top(px(10. - size / 2.)).left(px(10. - size / 2.))
                        }),
                )
                .child(x)
                // A close click must not activate the tab or start a drag.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.close_item(id, close_view.clone(), window, cx);
                }));

            let offset = match drag {
                Some(d) if dragged && !d.detached => self.dragged_left(d) - self.slots(id)[i].0,
                _ => self.tab_offsets.get(&entity).copied().unwrap_or(0.),
            };
            let recorder = {
                let bounds = self.tab_bounds.clone();
                canvas(
                    move |b, _, _| {
                        bounds.borrow_mut().insert(entity, (f32::from(b.left()) - offset, f32::from(b.size.width)))
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full()
            };
            let show_separator = !active && i + 1 < count && i + 1 != pane.active;
            let middle_view = view.clone();
            let menu_view = view.clone();
            let tooltip: SharedString = view.tooltip(cx);
            let hidden = dragged && drag.is_some_and(|d| d.detached);
            let tab = div()
                .id(i)
                .group("tab")
                .cursor_pointer()
                .relative()
                .left(px(offset))
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap_2()
                .min_w(px(120.))
                .h_full()
                .pl_3()
                .pr(px(6.))
                .text_color(fg)
                .child(recorder)
                .map(|d| match active {
                    true => d.when(floating.is_none(), |d| d.child(active_tab_body(active_bg, line))),
                    false => d
                        .child(
                            div()
                                .absolute()
                                .top(px(3.))
                                .bottom(px(4.))
                                .left(px(2.))
                                .right(px(2.))
                                .rounded(px(6.))
                                .when(drag.is_none(), |d| d.group_hover("tab", move |s| s.bg(tab_hover))),
                        )
                        .when(show_separator, |d| {
                            d.child(div().absolute().right_0().top(px(9.)).bottom(px(9.)).w(px(1.)).bg(separator))
                        }),
                })
                .child(
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .min_w_0()
                        .child(match self.saved_tab.filter(|(id, _)| *id == entity).map(|(_, at)| at.elapsed().as_secs_f32() / SAVED_PULSE.as_secs_f32()) {
                            Some(t) if t < 1. && !cx.reduce_motion() => {
                                self.animate(window);
                                saved_pulse(&glyph, t, self.color("focusBorder"))
                            }
                            _ => glyph.element(15.),
                        })
                        .child(div().max_w(px(200.)).truncate().child(view.title(cx)))
                        .children(hints[i].clone().map(|h| div().flex_none().max_w(px(160.)).truncate().text_size(px(11.5)).text_color(hint_fg).child(h)))
                        .when(self.is_locked(view), |d| d.child(icon(Icon::Lock, 12., hint_fg))),
                )
                .child(close)
                .when(drag.is_none(), |d| d.tooltip(self.tooltip(tooltip.into())))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.activate(id, Some(i), window, cx);
                        this.start_tab_drag(id, i, event);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        this.close_item(id, middle_view.clone(), window, cx)
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.open_context_menu(Target::Tab(id, menu_view.clone()), event.position, cx)
                    }),
                );
            // New tabs fade in while rising slightly; a tab floating out is hidden.
            let tab = tab.with_animation(
                ("tab-in", entity),
                Animation::new(Duration::from_millis(200)).with_easing(anim::ease_out_cubic),
                move |d, t| d.opacity(if hidden { 0. } else { t }).top(px(6. * (1. - t))),
            );
            // The active tab is drawn last so its concave corners cover its neighbors and,
            // when dragged, that tab floats above the other tabs.
            // (GPUI's built-in `deferred` is not clipped, so an active tab overflowing the strip
            // would be drawn and clickable over the neighboring panel.)
            if active { ClippedDeferred(Some(tab.into_any_element())).into_any_element() } else { tab.into_any_element() }
        });

        // A newly active tab is scrolled into view. Strip child indices: 0 = absolute layer,
        // 1.. = tabs, then the + button. Child bounds from the last frame; while the count doesn't
        // match yet (new tab not yet measured) it retries on the next render.
        if let Some(entity) = pane.active_item().map(Item::entity_id).filter(|e| drag.is_none() && pane.tab_revealed.get() != Some(*e)) {
            pane.tab_scroll.scroll_to_item(1 + pane.active);
            if pane.tab_scroll.bounds_for_item(1 + count).is_some() && pane.tab_scroll.bounds_for_item(2 + count).is_none() {
                pane.tab_revealed.set(Some(entity));
            }
        }

        let strip_recorder = {
            let bounds = self.strip_bounds.clone();
            canvas(move |b, _, _| bounds.borrow_mut().insert(id, b), |_, _, _, _| {}).absolute().size_full()
        };
        div()
            .relative()
            .flex()
            .flex_none()
            .h(px(TAB_BAR_HEIGHT))
            .bg(strip_bg)
            .text_size(px(13.))
            // Strip bottom line; the active tab covers it so it merges with the editor.
            .child(div().absolute().left_0().right_0().bottom_0().h(px(1.)).bg(line))
            .child(
                div()
                    .id(("tabs", id))
                    .relative()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pl(r)
                    .overflow_x_scroll()
                    .track_scroll(&pane.tab_scroll)
                    // The gliding body: its frame sits in the same place as `strip_recorder`
                    // (coordinate origin `tab_bounds - strip_bounds`). Not deferred, so it is
                    // drawn beneath the titles of the tabs it passes.
                    .child(div().absolute().size_full().child(strip_recorder).children(floating.map(|(x, w)| {
                        div().absolute().top_0().bottom_0().left(px(x)).w(px(w)).child(active_tab_body(active_bg, line))
                    })).children(self.closed_tabs.iter().filter(|t| t.pane == id).map(|t| {
                        let content = div()
                            .w(px(t.width))
                            .h_full()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .pl_3()
                            .text_color(self.color("tab.inactiveForeground"))
                            .child(t.view.glyph(cx).element(15.))
                            .child(div().max_w(px(200.)).truncate().child(t.view.title(cx)));
                        div().absolute().top_0().bottom_0().left(px(t.left)).w(px(t.gap)).overflow_hidden().opacity(t.gap / t.width).child(content)
                    })))
                    .children(tabs),
            )
            .child(div().flex().flex_none().items_center().gap_1().px_2().h_full().when(previewable, |d| d.child(self.icon_button(
                ("md-preview", id),
                Icon::Preview,
                self.hint("Open Preview", &ShowMarkdownPreview),
                cx,
                move |this, window, cx| {
                    this.activate(id, None, window, cx);
                    this.open_markdown_preview(false, window, cx);
                },
            )).child(self.icon_button(
                ("md-preview-side", id),
                Icon::Split,
                self.hint("Open Preview to the Side", &ShowMarkdownPreviewToSide),
                cx,
                move |this, window, cx| {
                    this.activate(id, None, window, cx);
                    this.open_markdown_preview(true, window, cx);
                },
            ))).when(preview, |d| d.child(self.icon_button(
                ("md-source", id),
                Icon::FileCode,
                self.hint("Show Source", &ShowMarkdownSource),
                cx,
                move |this, window, cx| {
                    this.activate(id, None, window, cx);
                    this.show_markdown_source(window, cx);
                },
            ))).child(self.icon_button(
                ("claude", id),
                Icon::ClaudeLogo,
                self.hint("Open Claude Code", &OpenClaude),
                cx,
                move |this, window, cx| {
                    this.activate(id, None, window, cx);
                    this.open_claude_preferred(window, cx);
                },
            )).child(self.icon_button(
                ("codex", id),
                Icon::Codex,
                self.hint("Open Codex", &OpenCodex),
                cx,
                move |this, window, cx| {
                    this.activate(id, None, window, cx);
                    this.open_agent_preferred(crate::agent_view::Agent::Codex, window, cx);
                },
            )).child(self.icon_button(
                ("gemini", id),
                Icon::Gemini,
                self.hint("Open Gemini", &OpenGemini),
                cx,
                move |this, window, cx| {
                    this.activate(id, None, window, cx);
                    this.open_agent_preferred(crate::agent_view::Agent::Gemini, window, cx);
                },
            )).child(self.icon_button(
                ("split", id),
                Icon::Split,
                self.hint("Split Editor Right", &SplitRight),
                cx,
                move |this, window, cx| {
                    this.activate(id, None, window, cx);
                    this.split(gpui::Axis::Horizontal, window, cx);
                },
            )))
    }
}

/// Like `gpui::deferred`, but still clipped (painting and hitbox) to its parent's content mask.
struct ClippedDeferred(Option<gpui::AnyElement>);

impl gpui::Element for ClippedDeferred {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> (gpui::LayoutId, ()) {
        (self.0.as_mut().expect("layout before prepaint").request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        _: &mut gpui::App,
    ) {
        let child = self.0.take().expect("prepaint once");
        window.defer_draw(child, window.element_offset(), 0, Some(window.content_mask()));
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut gpui::App,
    ) {
    }
}

/// Concave corner at the foot of the active tab (`left`: the tab's left side): fills the tab color plus a border arc
/// joining the tab's side line to the strip's bottom line. Drawn as a path so only the
/// tab-colored part is painted and the neighbors' hover pill isn't covered.
/// Bordered active tab body (its top coincides with the card's top line), its foot covers the strip's
/// bottom line, then concave corners at its bottom left and right; fills its parent.
fn active_tab_body(bg: gpui::Rgba, line: gpui::Rgba) -> gpui::Div {
    let r = px(TAB_RADIUS);
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right_0()
        .child(div().absolute().top_0().left_0().right_0().bottom(r).rounded_t(r).border_t_1().border_l_1().border_r_1().border_color(line).bg(bg))
        .child(div().absolute().left_0().right_0().bottom_0().h(r).bg(bg))
        .child(concave_corner(bg.into(), line.into(), true).absolute().bottom_0().left(-r).size(r))
        .child(concave_corner(bg.into(), line.into(), false).absolute().bottom_0().right(-r).size(r))
}

fn concave_corner(fill: Hsla, line: Hsla, left: bool) -> gpui::Canvas<()> {
    canvas(
        |_, _, _| {},
        move |b, _, window, _| {
            let half = px(0.5);
            // `edge`: middle of the tab's side line (1px border inside the tab), `foot`: outer end of the foot.
            let (edge, foot) = if left { (b.right() + half, b.left()) } else { (b.left() - half, b.right()) };
            let (t, btm, line_y) = (b.top(), b.bottom(), b.bottom() - half);
            let mut path = gpui::PathBuilder::fill();
            path.move_to(gpui::point(edge, t));
            path.line_to(gpui::point(edge, btm));
            path.line_to(gpui::point(foot, btm));
            path.line_to(gpui::point(foot, line_y));
            path.curve_to(gpui::point(edge, t), gpui::point(edge, line_y));
            path.close();
            if let Ok(path) = path.build() {
                window.paint_path(path, fill);
            }
            let mut arc = gpui::PathBuilder::stroke(px(1.));
            arc.move_to(gpui::point(edge, t));
            arc.curve_to(gpui::point(foot, line_y), gpui::point(edge, line_y));
            if let Ok(arc) = arc.build() {
                window.paint_path(arc, line);
            }
        },
    )
}

/// Folder hint for tabs whose file names collide within one pane: the shortest trailing part of the parent
/// folder that tells them apart (`api`, then `api/src` if `api` also collides).
fn tab_hints(paths: &[Option<PathBuf>]) -> Vec<Option<String>> {
    let mut hints = vec![None; paths.len()];
    for (i, path) in paths.iter().enumerate() {
        let Some(path) = path else { continue };
        let twins: Vec<&PathBuf> = paths.iter().flatten().filter(|p| p.file_name() == path.file_name() && *p != path).collect();
        if twins.is_empty() {
            continue;
        }
        let tail = |p: &Path, k: usize| {
            let dirs: Vec<_> = p.parent().into_iter().flat_map(|d| d.components()).filter(|c| matches!(c, Component::Normal(_))).collect();
            dirs[dirs.len().saturating_sub(k)..].iter().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
        };
        let depth = path.components().count();
        let k = (1..depth).find(|&k| twins.iter().all(|t| tail(t, k) != tail(path, k))).unwrap_or(depth);
        hints[i] = Some(tail(path, k)).filter(|h| !h.is_empty());
    }
    hints
}

#[cfg(test)]
mod tests {
    #[test]
    fn twin_tabs_get_the_shortest_distinguishing_folder() {
        let p = |s: &str| Some(std::path::PathBuf::from(s));
        let hints = super::tab_hints(&[p("C:/w/app/.env"), p("C:/w/app/api/.env"), p("C:/w/app/main.rs"), None, p("C:/w/x/src/a.rs"), p("C:/w/y/src/a.rs")]);
        assert_eq!(hints, [Some("app".into()), Some("api".into()), None, None, Some("x/src".into()), Some("y/src".into())]);
    }

    use super::*;

    #[test]
    fn target_uses_leading_edge_of_dragged_tab() {
        // Narrow tab (100), then the wide dragged tab (140), then a 100 tab.
        let slots = [(0., 100.), (100., 140.), (240., 100.)];
        assert_eq!(reorder_target(&slots, 1, 100.), 1, "in its own place");
        assert_eq!(reorder_target(&slots, 1, 51.), 1);
        // Pinned left: its left edge crosses the middle of tab 0 even though its midpoint doesn't.
        assert_eq!(reorder_target(&slots, 1, 0.), 0);
        assert_eq!(reorder_target(&slots, 1, 150.), 1, "right edge 290 hasn't passed 290 yet");
        assert_eq!(reorder_target(&slots, 1, 151.), 2);
        assert_eq!(insert_index(&slots, 10.), 0);
        assert_eq!(insert_index(&slots, 200.), 2);
    }

    #[test]
    fn other_tabs_shift_to_open_a_gap() {
        // Tab 1 (width 100) dragged to position 3: tabs 2 and 3 shift left.
        let shifts: Vec<f32> = (0..5).map(|j| shift_for(j, 1, 3, 100.)).collect();
        assert_eq!(shifts, [0., 0., -100., -100., 0.]);
        // Dragged left to position 0: tab 0 shifts right.
        let shifts: Vec<f32> = (0..3).map(|j| shift_for(j, 2, 0, 80.)).collect();
        assert_eq!(shifts, [80., 80., 0.]);
    }
}
