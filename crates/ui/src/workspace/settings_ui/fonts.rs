//! Font menu below the `SettingKind::Font` inputs: the fonts bundled with Tubruk and the ones installed on
//! this device, each on its own tab. While it is open, typing in the input filters both tabs.

use std::ops::Range;

use gpui::{
    AnimationExt, AnyElement, App, Bounds, Context, Focusable, Pixels, SharedString, SpringAnimation, TextSystem, UniformListScrollHandle, Window,
    anchored, deferred, div, font, point, prelude::*, px, relative, size, uniform_list,
};

use super::{Workspace, display_value};
use crate::anim;
use crate::icons::{Icon, icon};

/// Width of a font setting's control (input + button), also of the menu below it.
pub(super) const WIDTH: f32 = 360.;
const BUTTON: f32 = 28.;
const ROW: f32 = 30.;
/// The last visible row is cut in half, so it shows that the list goes on.
const MAX_ROWS: f32 = 9.5;

const BUNDLED: usize = 0;
const INSTALLED: usize = 1;

#[derive(Default)]
pub(super) struct FontMenu {
    tab: usize,
    /// Installed families and whether each is monospaced; `None` until read (on first opening).
    installed: Option<Vec<(SharedString, bool)>>,
    scroll: UniformListScrollHandle,
}

/// Families installed on this device, without the bundled ones (those win over installed ones), and whether
/// each is monospaced. Icon and barcode fonts are left out. Opens every font once: call it off the UI thread.
fn installed_families(text: &TextSystem) -> Vec<(SharedString, bool)> {
    let mut names = text.all_font_names();
    // Names starting with a dot are private to macOS.
    names.retain(|n| !n.starts_with('.') && !crate::bundled_families().any(|b| b == n));
    names.sort_by_key(|n| n.to_lowercase());
    names
        .into_iter()
        .filter_map(|name| {
            let name = SharedString::from(name);
            let id = text.resolve_font(&font(name.clone()));
            // In a font for text a period is far lower than a letter; icons and bars are about equally tall.
            let height = |ch| text.typographic_bounds(id, px(100.), ch).ok().map(|b| f32::from(b.size.height));
            height('.').zip(height('W')).filter(|(dot, w)| *dot < w / 2.)?;
            let width = |ch| text.advance(id, px(100.), ch).ok().map(|s| f32::from(s.width));
            let mono = width('i').zip(width('W')).is_some_and(|(i, w)| (i - w).abs() < 0.1);
            Some((name, mono))
        })
        .collect()
}

/// GPUI silently replaces a font it can't find; true if that happens to `name`.
fn is_missing(text: &TextSystem, name: &str) -> bool {
    let id = text.resolve_font(&font(name.to_string()));
    let replacement = text.resolve_font(&font("Tubruk Missing Font"));
    // `name` may be the replacement font itself.
    id == replacement && text.get_font_for_id(id).is_none_or(|f| !f.family.eq_ignore_ascii_case(name))
}

/// Families whose name contains `query` (case-insensitive).
fn filter_families(families: impl Iterator<Item = SharedString>, query: &str) -> Vec<SharedString> {
    let query = query.to_lowercase();
    families.filter(|f| f.to_lowercase().contains(&query)).collect()
}

impl Workspace {
    /// Open the menu of font setting `key`; the input gets the focus with its text selected, so typing filters.
    fn open_font_menu(&mut self, key: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.setting_value(key);
        let Some(ui) = &mut self.settings_ui else { return };
        let name = settings::first_font(current.as_str().unwrap_or(""));
        let listed = matches!(name, "" | "default") || crate::bundled_families().any(|f| f == name);
        ui.fonts.tab = if listed { BUNDLED } else { INSTALLED };
        if let Some(input) = ui.input(key).cloned() {
            window.focus(&input.focus_handle(cx), cx);
            input.update(cx, |input, cx| input.select_all(cx));
        }
        if ui.fonts.installed.is_none() {
            let text = cx.text_system().clone();
            cx.spawn(async move |this, cx| {
                let installed = cx.background_executor().spawn(async move { installed_families(&text) }).await;
                this.update(cx, |this, cx| {
                    if let Some(ui) = &mut this.settings_ui {
                        ui.fonts.installed = Some(installed);
                    }
                    this.reveal_current_font(key, cx);
                })
            })
            .detach_and_log_err(cx);
        }
        self.set_settings_dropdown(Some(key), cx);
        self.reveal_current_font(key, cx);
    }

    /// Close the menu without choosing: the text typed to filter must not end up as the value.
    fn close_font_menu(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.settings_ui.as_ref().and_then(|ui| ui.dropdown) {
            self.show_setting_value(key, cx);
        }
        self.set_settings_dropdown(None, cx);
    }

    /// Scroll the open tab to the font in use.
    fn reveal_current_font(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let current = self.setting_value(key);
        let name = settings::first_font(current.as_str().unwrap_or(""));
        if let Some(ui) = &self.settings_ui {
            let row = self.font_rows(key, ui.fonts.tab, "").iter().position(|f| f == name).unwrap_or(0);
            ui.fonts.scroll.scroll_to_item(row, gpui::ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn choose_font(&mut self, key: &'static str, family: SharedString, cx: &mut Context<Self>) {
        self.set_settings_dropdown(None, cx);
        self.write_setting(key, family.as_str().into(), cx);
        self.show_setting_value(key, cx);
    }

    /// Enter in a font input: the first match while the menu is being filtered, otherwise the text as typed.
    pub(super) fn commit_font_input(&mut self, key: &'static str, cx: &mut Context<Self>) {
        if self.settings_ui.as_ref().is_some_and(|ui| ui.dropdown == Some(key)) {
            let filter = self.font_filter(key, cx);
            let tab = self.settings_ui.as_ref().map_or(BUNDLED, |ui| ui.fonts.tab);
            if !filter.is_empty()
                && let Some(family) = self.font_rows(key, tab, &filter).into_iter().next()
            {
                return self.choose_font(key, family, cx);
            }
            self.set_settings_dropdown(None, cx);
        }
        self.commit_setting_input(key, cx);
    }

    /// Text typed since the menu opened; empty = the input still shows the current value.
    fn font_filter(&self, key: &str, cx: &App) -> String {
        let text = self.settings_ui.as_ref().and_then(|ui| ui.input(key)).map(|input| input.read(cx).text()).unwrap_or_default();
        if text == display_value(&self.setting_value(key)) { String::new() } else { text.trim().to_string() }
    }

    /// Families on `tab` for setting `key`. Everything but chat messages is laid out in columns, so
    /// proportional fonts are only offered there (they can still be typed).
    fn font_rows(&self, key: &str, tab: usize, filter: &str) -> Vec<SharedString> {
        if tab == BUNDLED {
            return filter_families(crate::bundled_families().map(SharedString::from), filter);
        }
        let all = key == "chat.fontFamily";
        let installed = self.settings_ui.iter().flat_map(|ui| ui.fonts.installed.iter().flatten());
        filter_families(installed.filter(|(_, mono)| all || *mono).map(|(name, _)| name.clone()), filter)
    }

    /// Warning for a font setting whose font doesn't exist on this device.
    pub(super) fn missing_font(&self, key: &str, cx: &App) -> Option<String> {
        let value = self.setting_value(key);
        let name = settings::first_font(value.as_str()?);
        let missing = !matches!(name, "" | "default") && is_missing(cx.text_system(), name);
        missing.then(|| format!("Font \"{name}\" was not found on this device. A fallback font is used instead."))
    }

    /// Button next to a font input, with the menu while it is open.
    pub(super) fn font_menu(&self, key: &'static str, window: &Window, cx: &Context<Self>) -> AnyElement {
        let open = self.settings_ui.as_ref().is_some_and(|ui| ui.dropdown == Some(key));
        let hover = self.color("toolbar.hoverBackground");
        div()
            .relative()
            .flex_none()
            .child(
                div()
                    .id("fonts")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(BUTTON))
                    .rounded_md()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(icon(Icon::ChevronDown, 14., self.color("icon.foreground")))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_font_menu(key, window, cx))),
            )
            .when(open, |d| {
                // The whole control: the menu goes below it, or above when there is no room, never over the
                // input that filters it.
                let control: Bounds<Pixels> = Bounds::new(point(px(BUTTON - WIDTH), px(-6.)), size(px(WIDTH), px(BUTTON + 12.)));
                let menu = anchored()
                    .position_mode(gpui::AnchoredPositionMode::Local)
                    .attach(control, gpui::Anchor::BottomLeft)
                    .child(self.render_font_menu(key, cx));
                d.child(self.popup_overlay(window, cx, Self::close_font_menu))
                    .child(div().absolute().top_0().left_0().child(deferred(menu).with_priority(3)))
            })
            .into_any_element()
    }

    fn render_font_menu(&self, key: &'static str, cx: &Context<Self>) -> AnyElement {
        let Some(ui) = &self.settings_ui else { return div().into_any_element() };
        let muted = self.color("descriptionForeground");
        let filter = self.font_filter(key, cx);
        let tab = ui.fonts.tab;
        let tabs = [("Tubruk Fonts", BUNDLED), ("On This Device", INSTALLED)].map(|(label, i)| {
            let count = self.font_rows(key, i, &filter).len();
            let loading = i == INSTALLED && ui.fonts.installed.is_none();
            div()
                .id(label)
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .cursor_pointer()
                .text_color(if i == tab { self.color("menu.foreground") } else { muted })
                .child(label)
                .when(!loading, |d| d.child(div().text_size(px(11.)).text_color(muted).child(count.to_string())))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(ui) = &mut this.settings_ui {
                        ui.fonts.tab = i;
                    }
                    this.reveal_current_font(key, cx);
                }))
        });
        let pill = div()
            .absolute()
            .top_0()
            .bottom_0()
            .w(relative(0.5))
            .rounded(px(5.))
            .bg(self.color("toolbar.activeBackground"))
            .with_spring("font-tab", SpringAnimation::new(anim::SPRING).to(tab == INSTALLED), |d, phase| d.left(relative(0.5 * phase.0.clamp(0., 1.))));

        let count = self.font_rows(key, tab, &filter).len();
        let list = if count == 0 {
            let text = match tab {
                INSTALLED if ui.fonts.installed.is_none() => "Reading fonts...",
                _ => "No matching fonts. Press Enter to use the name as typed.",
            };
            div().px_3().py_2().text_size(px(12.)).text_color(muted).child(text).into_any_element()
        } else {
            // A new filter is a new list, which starts at the top again.
            let id = SharedString::from(format!("fonts-{tab}-{filter}"));
            let filtered = !filter.is_empty();
            uniform_list(
                id,
                count,
                cx.processor(move |this, range: Range<usize>, _, cx| {
                    let current = this.setting_value(key);
                    let current = settings::first_font(current.as_str().unwrap_or(""));
                    let (selected, selected_fg) = (this.color("menu.selectionBackground"), this.color("menu.selectionForeground"));
                    let check = this.color("focusBorder");
                    let rows = this.font_rows(key, tab, &filter);
                    range
                        .filter_map(|i| Some((i, rows.get(i)?.clone())))
                        .map(|(i, family)| {
                            div()
                                .id(i)
                                .flex()
                                .items_center()
                                .gap_2()
                                .w_full()
                                .h(px(ROW))
                                .px_3()
                                .rounded(px(5.))
                                .cursor_pointer()
                                // Enter takes the first match.
                                .when(filtered && i == 0, |d| d.bg(selected).text_color(selected_fg))
                                .hover(move |s| s.bg(selected).text_color(selected_fg))
                                .active(|s| s.opacity(0.8))
                                .child(
                                    div().flex_1().min_w_0().truncate().line_height(px(ROW)).font_family(family.clone()).child(family.clone()),
                                )
                                .when(family == current, |d| d.child(icon(Icon::Check, 14., check)))
                                .on_click(cx.listener(move |this, _, _, cx| this.choose_font(key, family.clone(), cx)))
                        })
                        .collect()
                }),
            )
            .h(px(ROW * (count as f32).min(MAX_ROWS)))
            .when(!filtered, |d| d.track_scroll(&ui.fonts.scroll))
            .into_any_element()
        };

        div()
            .id("font-menu")
            .occlude()
            .w(px(WIDTH))
            .p_1()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_lg()
            .border_1()
            .border_color(self.color("menu.border"))
            .bg(self.color("menu.background"))
            .text_color(self.color("menu.foreground"))
            .text_size(px(13.))
            .shadow_lg()
            .child(
                div()
                    .relative()
                    .flex_none()
                    .h(px(28.))
                    .rounded(px(5.))
                    .bg(self.color("input.background"))
                    .text_size(px(12.))
                    .child(pill)
                    .child(div().relative().size_full().flex().children(tabs)),
            )
            .child(list)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_ignores_case_and_keeps_order() {
        let families = || ["Consolas", "Cascadia Mono", "Ubuntu Mono"].into_iter().map(SharedString::from);
        assert_eq!(filter_families(families(), ""), ["Consolas", "Cascadia Mono", "Ubuntu Mono"]);
        assert_eq!(filter_families(families(), "MONO"), ["Cascadia Mono", "Ubuntu Mono"]);
        assert!(filter_families(families(), "'Consolas', monospace").is_empty(), "a font list is taken as typed");
    }

    /// Needs the OS text system: `cargo test -p ui -- --ignored installed_fonts`.
    #[test]
    #[ignore]
    fn installed_fonts_are_split_by_width() {
        let text = TextSystem::new(gpui_platform::current_platform(false).text_system());
        let start = std::time::Instant::now();
        let fonts = installed_families(&text);
        println!("{} families in {:?}: {:?}", fonts.len(), start.elapsed(), fonts.iter().filter(|f| f.1).map(|f| &f.0).collect::<Vec<_>>());
        let mono = |name: &str| fonts.iter().find(|f| f.0 == name).map(|f| f.1);
        assert_eq!((mono("Courier New"), mono("Arial")), (Some(true), Some(false)));
        let skipped: Vec<String> = text.all_font_names().into_iter().filter(|n| mono(n).is_none()).collect();
        println!("left out: {skipped:?}");
        assert_eq!(mono("Wingdings"), None, "an icon font");
        assert!(is_missing(&text, "No Such Font"));
        assert!(["Arial", "Segoe UI", "Consolas"].iter().all(|f| !is_missing(&text, f)), "also not the replacement font");
    }
}
