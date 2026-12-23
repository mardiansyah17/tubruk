//! Settings UI (Ctrl+,): a dialog in the middle of the window, like VS Code's Settings page, for
//! the settings in `settings::schema()`. Every change is written straight to settings.json via
//! `Workspace::update_setting`; the values shown are always read from `self.settings`.
//!
//! Like VS Code: a nested left list (Commonly Used, Text Editor › Cursor, ...), titles from the
//! key ("Editor › Minimap: Enabled"), search with filters `@modified`, `@id:key`, and
//! `@lang:language` (values and changes go into the `"[language]"` block of settings.json), a gear menu
//! per setting (Reset Setting, Copy Setting ID, Copy Setting as JSON), and array/object
//! settings are edited via "Edit in settings.json".

mod pets;

use std::collections::HashMap;

use editor::Editor;
use gpui::{
    Animation, AnimationExt, AnyElement, ClipboardItem, Context, Entity, Focusable, FontWeight, MouseButton, Stateful,
    ScrollHandle, Subscription, Window, anchored, deferred, div, point, prelude::*, px,
};
use serde_json::{Value, json};
use settings::{COMMONLY_USED, SettingKind, SettingSpec, Settings};

use super::Workspace;
use super::chrome::MenuEntry;
use crate::EditorView;
use crate::anim;
use crate::editor_view::{CollapseCursors, Newline};
use crate::icons::{Icon, icon};

/// Row content inset from the left edge of the list; the gear occupies this gap (the "modified" line at the edge).
const ROW_INDENT: f32 = 32.;

/// Left list category for the settings in `settings::COMMONLY_USED`.
const COMMONLY: &str = "Commonly Used";

pub(super) struct SettingsUi {
    search: Entity<EditorView>,
    /// Selected left list entry: `COMMONLY`, a category, or `"Category/Sub"` (`None` = all).
    category: Option<&'static str>,
    /// Number/text setting inputs per key; written on Enter or on losing focus.
    // ponytail: their contents are filled when the dialog opens (and on reset), so outside edits to settings.json
    // while the dialog is open don't show in the inputs; sync unfocused inputs when
    // settings are reloaded if that becomes a problem.
    inputs: Vec<(&'static str, Entity<EditorView>)>,
    /// Validation messages of inputs whose values were rejected (not written to settings.json).
    errors: HashMap<&'static str, String>,
    /// Key of the setting whose dropdown is open.
    dropdown: Option<&'static str>,
    /// Key of the setting whose gear menu is open.
    gear: Option<&'static str>,
    /// Language of the `@lang:` filter in the search box: the values shown are that language's effective values
    /// and changes are written to the `"[language]"` block.
    lang: Option<String>,
    _blur: Vec<Subscription>,
    /// Pet name inputs in the pet manager (`tubruk.pets.list`), one per pet.
    pet_names: Vec<Entity<EditorView>>,
    _pet_blur: Vec<Subscription>,
    /// Settings list scroll (Add Pet scrolls so its button stays under the mouse).
    rows_scroll: ScrollHandle,
    /// Spacing between the last drawn pet cards (px).
    pet_row_pitch: std::rc::Rc<std::cell::Cell<f32>>,
}

impl SettingsUi {
    /// All inputs in the dialog (for theme changes).
    pub(super) fn inputs(&self) -> impl Iterator<Item = &Entity<EditorView>> {
        std::iter::once(&self.search).chain(self.inputs.iter().map(|(_, input)| input)).chain(&self.pet_names)
    }

    fn input(&self, key: &str) -> Option<&Entity<EditorView>> {
        self.inputs.iter().find(|(k, _)| *k == key).map(|(_, input)| input)
    }
}

/// Search box contents: filters `@modified`, `@id:a,b`, `@lang:language`, and the remaining text (lowercased).
#[derive(Debug, Default, PartialEq)]
struct Filter {
    modified: bool,
    ids: Vec<String>,
    lang: Option<String>,
    text: String,
}

fn parse_filter(query: &str) -> Filter {
    let mut f = Filter::default();
    let mut words = Vec::new();
    for word in query.split_whitespace() {
        if word.eq_ignore_ascii_case("@modified") {
            f.modified = true;
        } else if let Some(ids) = word.strip_prefix("@id:") {
            f.ids.extend(ids.split(',').filter(|id| !id.is_empty()).map(str::to_string));
        } else if let Some(lang) = word.strip_prefix("@lang:").filter(|l| !l.is_empty()) {
            f.lang = Some(lang.to_string());
        } else {
            words.push(word.to_lowercase());
        }
    }
    f.text = words.join(" ");
    f
}

/// `spec` is in left list entry `category` (`None` = all; a parent category includes its subs).
fn in_category(spec: &SettingSpec, category: Option<&str>) -> bool {
    match category {
        None => true,
        Some(COMMONLY) => COMMONLY_USED.contains(&spec.key),
        Some(c) => spec.category == c || spec.category.strip_prefix(c).is_some_and(|rest| rest.starts_with('/')),
    }
}

/// A setting matches the filter: its title, key, description, or category contains the text
/// (case-insensitive), and it satisfies `@modified`/`@id:`/`@lang:` (only settings that can be
/// overridden per language).
fn matches(spec: &SettingSpec, filter: &Filter, modified: bool) -> bool {
    let (prefix, name) = spec.label();
    let title = format!("{prefix}{name}");
    (!filter.modified || modified)
        && (filter.lang.is_none() || settings::language_overridable(spec.key))
        && (filter.ids.is_empty() || filter.ids.iter().any(|id| id == spec.key))
        && [title.as_str(), spec.key, spec.description, spec.category]
            .iter()
            .any(|t| t.to_lowercase().contains(&filter.text))
}

/// Left list entries: (category, label, depth), in order of appearance in the schema; `COMMONLY` first.
fn toc(specs: &[SettingSpec]) -> Vec<(&'static str, &'static str, usize)> {
    let mut out = vec![(COMMONLY, COMMONLY, 0)];
    for spec in specs {
        let top = spec.category.split('/').next().unwrap_or(spec.category);
        if !out.iter().any(|(c, ..)| *c == top) {
            out.push((top, top, 0));
        }
        if let Some((_, sub)) = spec.category.split_once('/')
            && !out.iter().any(|(c, ..)| *c == spec.category)
        {
            out.push((spec.category, sub, 1));
        }
    }
    out
}

/// Number input contents → JSON value, or an error message (VS Code's wording) if rejected.
fn parse_number(text: &str, min: f64, max: f64, integer: bool) -> Result<Value, String> {
    let v = text.trim().parse::<f64>().ok().filter(|v| v.is_finite()).ok_or("Value must be a number.")?;
    if integer && v.fract() != 0. {
        return Err("Value must be an integer.".into());
    }
    if v < min {
        return Err(format!("Value must be greater than or equal to {min}."));
    }
    if v > max {
        return Err(format!("Value must be less than or equal to {max}."));
    }
    // Integers are written without `.0`.
    Ok(if v.fract() == 0. { json!(v as i64) } else { json!(v) })
}

/// Setting value text for an input.
fn display_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        // Numbers in `Settings` are f32: display via f32 so 13.3 doesn't become 13.300000190734863.
        Value::Number(n) => n.as_f64().map_or_else(|| n.to_string(), |v| (v as f32).to_string()),
        v => v.to_string(),
    }
}

/// Equal, including integer vs fraction (`14` and `14.0`) and f32 rounding.
fn same_value(a: &Value, b: &Value) -> bool {
    a == b || a.as_f64().zip(b.as_f64()).is_some_and(|(x, y)| x as f32 == y as f32)
}

/// "Copy Setting as JSON": `"key": value`, like VS Code.
fn setting_json(key: &str, value: &Value) -> String {
    let value = serde_json::to_string_pretty(value).expect("a JSON value can always be encoded");
    format!("{}: {value}", serde_json::to_string(key).expect("key"))
}

impl Workspace {
    /// Open the Settings dialog with search `query` (e.g. `claudeCode` from the Claude Code menu).
    pub(super) fn open_settings_search(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_ui(window, cx);
        if let Some(ui) = &self.settings_ui {
            ui.search.update(cx, |v, cx| v.set_text(query, cx));
        }
    }

    pub(super) fn open_settings_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ui) = &self.settings_ui {
            return window.focus(&ui.search.focus_handle(cx), cx);
        }
        let search = cx.new(|cx| {
            let mut input = EditorView::input(&self.settings, &self.theme, cx);
            input.set_placeholder("Search settings".into(), cx);
            input
        });
        // `@lang:` changed: input contents follow that language's effective values.
        cx.observe(&search, |this, search, cx| {
            let lang = parse_filter(&search.read(cx).text()).lang;
            if let Some(ui) = &mut this.settings_ui
                && ui.lang != lang
            {
                ui.lang = lang;
                ui.errors.clear();
                this.refresh_setting_inputs(cx);
            }
            cx.notify();
        })
        .detach();
        let mut blur = Vec::new();
        let mut inputs = Vec::new();
        for spec in settings::schema() {
            if !matches!(spec.kind, SettingKind::Number { .. } | SettingKind::Text | SettingKind::Font) {
                continue;
            }
            let text = display_value(&self.settings.value(spec.key));
            let input = cx.new(|cx| {
                let mut input = EditorView::input(&self.settings, &self.theme, cx);
                // Not `set_text`: that selects all the content, and the selection stays drawn even when
                // the input isn't focused.
                input.editor = Editor::from_text(&text);
                input
            });
            let key = spec.key;
            let handle = input.focus_handle(cx);
            blur.push(cx.on_blur(&handle, window, move |this, _, cx| this.commit_setting_input(key, cx)));
            inputs.push((key, input));
        }
        window.focus(&search.focus_handle(cx), cx);
        self.settings_ui = Some(SettingsUi {
            search,
            category: None,
            inputs,
            errors: HashMap::new(),
            dropdown: None,
            gear: None,
            lang: None,
            _blur: blur,
            pet_names: Vec::new(),
            _pet_blur: Vec::new(),
            rows_scroll: ScrollHandle::new(),
            pet_row_pitch: Default::default(),
        });
        self.sync_pet_inputs(window, cx);
        cx.notify();
    }

    /// Close the dialog; input contents not yet written are saved too (if valid).
    fn close_settings_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keys: Vec<&'static str> = self.settings_ui.iter().flat_map(|ui| ui.inputs.iter().map(|(k, _)| *k)).collect();
        for key in keys {
            self.commit_setting_input(key, cx);
        }
        // The dialog fades out; its blur subscription is dropped so it doesn't write again.
        if let Some(mut ui) = self.settings_ui.take() {
            ui._blur.clear();
            self.closing_settings_ui = Some(anim::Closing::new(ui));
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Esc: close the dropdown/menu first, then clear the search, and only then close the dialog.
    fn settings_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ui) = self.settings_ui.as_mut() else { return };
        if ui.dropdown.is_some() || ui.gear.is_some() {
            (ui.dropdown, ui.gear) = (None, None);
            return cx.notify();
        }
        if !ui.search.read(cx).text().is_empty() {
            return ui.search.update(cx, |search, cx| search.set_text("", cx));
        }
        self.close_settings_ui(window, cx);
    }

    fn set_settings_dropdown(&mut self, key: Option<&'static str>, cx: &mut Context<Self>) {
        if let Some(ui) = &mut self.settings_ui {
            (ui.dropdown, ui.gear) = (key, None);
            cx.notify();
        }
    }

    fn set_settings_gear(&mut self, key: Option<&'static str>, cx: &mut Context<Self>) {
        if let Some(ui) = &mut self.settings_ui {
            (ui.gear, ui.dropdown) = (key, None);
            cx.notify();
        }
    }

    /// Write the contents of input `key` if valid and different from the current value; if invalid,
    /// show its message below the input.
    fn commit_setting_input(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let Some(ui) = &mut self.settings_ui else { return };
        let Some(input) = ui.input(key) else { return };
        let text = input.read(cx).text();
        let Some(spec) = settings::schema().into_iter().find(|s| s.key == key) else { return };
        let value = match spec.kind {
            SettingKind::Number { min, max, integer } => parse_number(&text, min, max, integer),
            _ => Ok(Value::String(text)),
        };
        match value {
            Ok(value) => {
                ui.errors.remove(key);
                if !same_value(&value, &self.setting_value(key)) {
                    self.write_setting(key, value, cx);
                }
            }
            Err(e) => {
                ui.errors.insert(key, e);
            }
        }
        cx.notify();
    }

    /// Reset `key` to its default value: its entry is removed from settings.json, like VS Code.
    /// With `@lang:`, the override in the `"[language]"` block is removed.
    fn reset_setting(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let lang = self.settings_ui.as_ref().and_then(|ui| ui.lang.clone());
        match &lang {
            Some(lang) => self.edit_settings(key, |text| settings::remove_language_value(text, lang, key), cx),
            None => self.edit_settings(key, |text| settings::remove_value(text, key), cx),
        }
        // Settings have been reloaded (`files_changed`): inputs show their new values.
        let text = display_value(&self.setting_value(key));
        if let Some(ui) = &mut self.settings_ui {
            ui.errors.remove(key);
            if let Some(input) = ui.input(key) {
                input.update(cx, |input, cx| {
                    input.editor = Editor::from_text(&text);
                    cx.notify();
                });
            }
        }
    }

    /// Fill all number/text inputs from the current values (after `@lang:` changes).
    fn refresh_setting_inputs(&mut self, cx: &mut Context<Self>) {
        let Some(ui) = &self.settings_ui else { return };
        let all = self.shown_values();
        for (key, input) in &ui.inputs {
            let text = display_value(&all.get(*key).cloned().unwrap_or_default());
            input.update(cx, |input, cx| {
                input.editor = Editor::from_text(&text);
                cx.notify();
            });
        }
    }

    /// All setting values shown in the dialog: global settings, or the effective values of the
    /// `@lang:` filter language.
    fn shown_values(&self) -> serde_json::Map<String, Value> {
        let settings = match self.settings_ui.as_ref().and_then(|ui| ui.lang.as_deref()) {
            Some(lang) => self.settings.for_language(lang),
            None => self.settings.clone(),
        };
        match serde_json::to_value(settings) {
            Ok(Value::Object(all)) => all,
            _ => serde_json::Map::new(),
        }
    }

    /// Value of `key` shown in the dialog (see `shown_values`).
    fn setting_value(&self, key: &str) -> Value {
        match self.settings_ui.as_ref().and_then(|ui| ui.lang.as_deref()) {
            Some(lang) => self.settings.for_language(lang).value(key),
            None => self.settings.value(key),
        }
    }

    /// Write `key` to settings.json: a global key, or an override in the `"[language]"` block with `@lang:`.
    fn write_setting(&mut self, key: &str, value: Value, cx: &mut Context<Self>) {
        match self.settings_ui.as_ref().and_then(|ui| ui.lang.clone()) {
            Some(lang) => self.edit_settings(key, |text| settings::set_language_value(text, &lang, key, &value), cx),
            None => self.update_setting(key, value, cx),
        }
    }

    /// "Edit in settings.json": close the dialog, make sure `key` is in the file (current value), open
    /// settings.json, and select its key.
    fn edit_setting_in_json(&mut self, key: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.settings_ui.as_ref().and_then(|ui| ui.lang.clone());
        let value = self.setting_value(key);
        self.close_settings_ui(window, cx);
        let quoted = serde_json::to_string(key).expect("key");
        // With `@lang:`, the key is searched after the start of its block.
        let block = lang.as_ref().map(|l| serde_json::to_string(&format!("[{l}]")).expect("key"));
        let find = move |text: &str| {
            let from = match &block {
                Some(block) => text.find(block.as_str())?,
                None => 0,
            };
            text[from..].find(&quoted).map(|i| from + i)
        };
        let path = platform::config_dir().map(|d| d.join("settings.json"));
        let present = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|t| find(&t).is_some());
        if !present {
            match &lang {
                Some(lang) => self.edit_settings(key, |text| settings::set_language_value(text, lang, key, &value), cx),
                None => self.update_setting(key, value, cx),
            }
        }
        self.open_config_file("settings.json", window, cx);
        let quoted = serde_json::to_string(key).expect("key");
        if let Some(view) = self.active_view() {
            view.update(cx, |view, cx| {
                let text = view.text();
                if let Some(byte) = find(&text) {
                    let start = text[..byte].chars().count();
                    view.select_range(start..start + quoted.chars().count(), cx);
                }
            });
        }
    }

    /// The dialog being drawn: the open one, or the just-closed one still fading.
    fn shown_settings_ui(&self) -> Option<&SettingsUi> {
        self.settings_ui.as_ref().or(self.closing_settings_ui.as_ref().map(|c| &c.value))
    }

    /// `exit`: exit progress of the just-closed dialog (see [`anim::Closing`]).
    pub(super) fn render_settings_ui(&self, exit: Option<f32>, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let ui = self.shown_settings_ui().expect("settings dialog is open");
        let filter = parse_filter(&ui.search.read(cx).text());
        let searching = filter != Filter::default();
        let specs = settings::schema();
        // All values are encoded once per render, not per row.
        let values = self.shown_values();
        let defaults = match serde_json::to_value(Settings::default()) {
            Ok(Value::Object(all)) => all,
            _ => serde_json::Map::new(),
        };
        let value = |key: &str| values.get(key).cloned().unwrap_or_default();
        // With `@lang:`, "modified" = the user has an override in the `"[language]"` block, like VS Code.
        let block = ui.lang.as_ref().map(|l| self.settings.other.get(&format!("[{l}]")));
        let modified = |spec: &SettingSpec| match &block {
            Some(block) => block.is_some_and(|b| b.get(spec.key).is_some()),
            None => !same_value(&value(spec.key), &defaults.get(spec.key).cloned().unwrap_or_default()),
        };
        let found: Vec<SettingSpec> = specs.iter().copied().filter(|s| matches(s, &filter, modified(s))).collect();
        let mut shown: Vec<SettingSpec> = found.iter().copied().filter(|s| in_category(s, ui.category)).collect();
        if ui.category == Some(COMMONLY) {
            shown.sort_by_key(|s| COMMONLY_USED.iter().position(|k| *k == s.key));
        }

        let muted = self.color("descriptionForeground");
        let border = self.color("widget.border");
        let hover = self.color("list.hoverBackground");
        let toolbar_hover = self.color("toolbar.hoverBackground");
        let pressed = self.color("toolbar.activeBackground");

        // List contents: a section title on each category change, then its rows.
        let mut rows: Vec<AnyElement> = Vec::new();
        let heading = |text: &str, top: bool| {
            div()
                .flex_none()
                .pt(px(if top { 14. } else { 8. }))
                .pb_1()
                .pl(px(ROW_INDENT))
                .text_size(px(if top { 18. } else { 14. }))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text.to_string())
                .into_any_element()
        };
        if ui.category == Some(COMMONLY) && !shown.is_empty() {
            rows.push(heading(COMMONLY, true));
        }
        let mut last = "";
        for spec in &shown {
            if ui.category != Some(COMMONLY) && spec.category != last {
                let top = |c: &str| c.split('/').next().unwrap_or("").to_string();
                if top(spec.category) != top(last) {
                    rows.push(heading(&top(spec.category), true));
                }
                if let Some((_, sub)) = spec.category.split_once('/') {
                    rows.push(heading(sub, false));
                }
                last = spec.category;
            }
            rows.push(self.render_setting_row(*spec, value(spec.key), modified(spec), window, cx));
        }

        // Header buttons that close the dialog then open its raw config file.
        let open_file = |id: &'static str, glyph: Icon, file: &'static str| {
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .h(px(26.))
                .px_2()
                .rounded_md()
                .cursor_pointer()
                .text_size(px(12.))
                .hover(move |s| s.bg(toolbar_hover))
                .active(move |s| s.bg(pressed))
                .child(icon(glyph, 14., self.color("icon.foreground")))
                .child(format!("Open {file}"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.close_settings_ui(window, cx);
                    this.open_config_file(file, window, cx);
                }))
        };
        // While searching, each left list entry gets its result count; entries without results are hidden.
        let toc_item = |category: Option<&'static str>, label: &'static str, depth: usize| {
            let count = found.iter().filter(|s| in_category(s, category)).count();
            let active = ui.category == category;
            div()
                .id(category.unwrap_or("all"))
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .h(px(26.))
                .pl(px(8. + 14. * depth as f32))
                .pr_2()
                .rounded_md()
                .cursor_pointer()
                .when(depth == 0, |d| d.font_weight(FontWeight::SEMIBOLD))
                .map(|d| match active {
                    true => d
                        .bg(self.color("list.activeSelectionBackground"))
                        .text_color(self.color("list.activeSelectionForeground")),
                    false => d.hover(move |s| s.bg(hover)),
                })
                .child(div().flex_1().min_w_0().truncate().child(label))
                .when(searching, |d| d.child(div().flex_none().text_color(muted).child(format!("({count})"))))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(ui) = &mut this.settings_ui {
                        ui.category = category;
                        cx.notify();
                    }
                }))
                .into_any_element()
        };
        let toc_items: Vec<AnyElement> = std::iter::once(toc_item(None, "All Settings", 0))
            .chain(
                toc(&specs)
                    .into_iter()
                    .filter(|(c, ..)| !searching || found.iter().any(|s| in_category(s, Some(c))))
                    .map(|(c, label, depth)| toc_item(Some(c), label, depth)),
            )
            .collect();

        let count = match shown.len() {
            1 => "1 Setting Found".to_string(),
            n => format!("{n} Settings Found"),
        };
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .h(px(48.))
            .px_4()
            .border_b_1()
            .border_color(border)
            .child(icon(Icon::Settings, 16., self.color("icon.foreground")))
            .child(div().flex_none().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).child("Settings"))
            .child(
                div().flex().flex_1().min_w_0().child(
                    self.input_box(&ui.search, window, cx)
                        .when(searching, |d| d.child(div().flex_none().px_1().text_size(px(11.)).text_color(muted).child(count))),
                ),
            )
            .child(open_file("settings-open-keys", Icon::Keyboard, "keybindings.json"))
            .child(open_file("settings-open-json", Icon::Braces, "settings.json"))
            .child(self.icon_button("settings-close", Icon::X, "Close (Esc)".into(), cx, |this, window, cx| {
                this.close_settings_ui(window, cx)
            }));

        let list = div()
            .id("settings-rows")
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_1()
            .px_3()
            .pb_3()
            .overflow_y_scroll()
            .track_scroll(&ui.rows_scroll)
            .when(rows.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .pt(px(48.))
                        .text_color(muted)
                        .child(icon(Icon::Search, 24., muted))
                        .child("No Settings Found"),
                )
            })
            .children(rows);

        let body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .id("settings-toc")
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(px(200.))
                    .gap(px(2.))
                    .p_2()
                    .overflow_y_scroll()
                    .border_r_1()
                    .border_color(border)
                    .children(toc_items),
            )
            .child(list);

        let viewport = window.viewport_size();
        let width = (f32::from(viewport.width) - 80.).clamp(360., 980.);
        let height = (f32::from(viewport.height) - 120.).clamp(240., 720.);
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            // Dark backdrop behind the dialog; clicking there closes the dialog.
            .child(
                div()
                    .id("settings-backdrop")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .occlude()
                    .bg(self.color("widget.shadow"))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.close_settings_ui(window, cx)))
                    .map(|d| match exit {
                        None => d.with_animation("settings-backdrop-in", Animation::new(anim::ENTER), |d, t| d.opacity(0.6 * t)).into_any_element(),
                        Some(t) => d.opacity(0.6 * t).into_any_element(),
                    }),
            )
            .child(
                div()
                    .id("settings-ui")
                    .occlude()
                    .w(px(width))
                    .h(px(height))
                    .flex()
                    .flex_col()
                    .rounded_lg()
                    .overflow_hidden()
                    .border_1()
                    .border_color(border)
                    .bg(self.color("editorWidget.background"))
                    .text_color(self.color("foreground"))
                    .text_size(px(13.))
                    .shadow_xl()
                    .cursor_default()
                    .on_action(cx.listener(|this, _: &CollapseCursors, window, cx| this.settings_escape(window, cx)))
                    .child(header)
                    .child(body)
                    // Appearing: fades in while sliding down slightly, like the picker; exiting is the reverse.
                    .map(|d| anim::popup(d, "settings-in", -10., exit)),
            )
    }

    /// One row: gear (on hover), "Prefix: **Name**", key, description, and its control.
    /// Values different from the default get an accent line on the left.
    fn render_setting_row(&self, spec: SettingSpec, value: Value, modified: bool, window: &Window, cx: &Context<Self>) -> AnyElement {
        let ui = self.shown_settings_ui().expect("settings dialog is open");
        let key = spec.key;
        let muted = self.color("descriptionForeground");
        let accent = self.color("focusBorder");
        let hover = self.color("list.hoverBackground");
        let (prefix, name) = spec.label();

        let control = match spec.kind {
            SettingKind::Bool => {
                let on = value.as_bool().unwrap_or(false);
                div()
                    .id("checkbox")
                    .flex()
                    .items_start()
                    .gap_2()
                    .cursor_pointer()
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .mt(px(1.))
                            .size(px(16.))
                            .rounded(px(3.))
                            .border_1()
                            .map(|d| match on {
                                true => d.bg(accent).border_color(accent).child(icon(Icon::Check, 12., self.color("button.foreground"))),
                                false => d.bg(self.color("input.background")).border_color(self.color("input.border")),
                            }),
                    )
                    .child(div().flex_1().min_w_0().text_color(muted).child(spec.description))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let on = this.setting_value(key).as_bool().unwrap_or(false);
                        this.write_setting(key, Value::Bool(!on), cx);
                    }))
                    .into_any_element()
            }
            SettingKind::Number { .. } | SettingKind::Text | SettingKind::Font => {
                let input = ui.input(key).expect("input for a number/text setting");
                let width = if matches!(spec.kind, SettingKind::Number { .. }) { 120. } else { 360. };
                let error = self.color("errorForeground");
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .w(px(width))
                            .max_w_full()
                            .on_action(cx.listener(move |this, _: &Newline, _, cx| this.commit_setting_input(key, cx)))
                            .child(self.input_box(input, window, cx))
                            .when(spec.kind == SettingKind::Font, |d| d.child(self.bundled_font_menu(key, window, cx))),
                    )
                    .when_some(ui.errors.get(key), |d, e| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_size(px(12.))
                                .text_color(error)
                                .child(icon(Icon::Warning, 13., error))
                                .child(e.clone()),
                        )
                    })
                    .into_any_element()
            }
            SettingKind::Json => {
                let link = self.color("textLink.foreground");
                div()
                    .id("edit-json")
                    .flex_none()
                    .cursor_pointer()
                    .text_color(link)
                    .hover(|s| s.underline())
                    .child("Edit in settings.json")
                    .on_click(cx.listener(move |this, _, window, cx| this.edit_setting_in_json(key, window, cx)))
                    .into_any_element()
            }
            SettingKind::Pets => self.render_pet_manager(window, cx),
            SettingKind::Theme => {
                let entries = || {
                    self.all_themes()
                        .into_iter()
                        .map(|(ext, theme)| -> MenuEntry {
                            let detail = super::picker::theme_detail(&theme, ext.as_deref());
                            Some((
                                theme.name.clone().into(),
                                Some(detail),
                                Box::new(move |this: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>| {
                                    this.set_settings_dropdown(None, cx);
                                    this.set_theme(theme.clone(), cx);
                                    this.save_color_theme(&theme.name, cx);
                                }),
                            ))
                        })
                        .collect()
                };
                self.settings_dropdown(key, self.theme.name.clone(), entries, window, cx)
            }
            SettingKind::TerminalProfile => {
                let entries = || {
                    platform::shell_profiles()
                        .iter()
                        .map(|profile| -> MenuEntry {
                            let profile = profile.clone();
                            Some((
                                profile.name.clone().into(),
                                Some(profile.program.clone()),
                                Box::new(move |this: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>| {
                                    this.set_settings_dropdown(None, cx);
                                    this.set_default_profile(&profile, cx);
                                }),
                            ))
                        })
                        .collect()
                };
                self.settings_dropdown(key, self.default_profile().name, entries, window, cx)
            }
            SettingKind::Enum(options) => {
                let entries = || {
                    options
                        .iter()
                        .map(|&(option, description)| -> MenuEntry {
                            Some((
                                option.escape_default().to_string().into(),
                                (!description.is_empty()).then(|| description.to_string()),
                                Box::new(move |this: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>| {
                                    this.set_settings_dropdown(None, cx);
                                    // `true`/`false` are written as JSON booleans, like VS Code.
                                    let v = match option {
                                        "true" => true.into(),
                                        "false" => false.into(),
                                        o => o.into(),
                                    };
                                    this.write_setting(key, v, cx);
                                }),
                            ))
                        })
                        .collect()
                };
                let current = value.as_bool().map_or(value.as_str().unwrap_or_default(), |b| if b { "true" } else { "false" });
                // The selected value's description shows below the dropdown, like VS Code.
                let note = options.iter().find(|(o, _)| *o == current).map(|(_, d)| *d).filter(|d| !d.is_empty());
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(self.settings_dropdown(key, current.escape_default().to_string(), entries, window, cx))
                    .when_some(note, |d, note| d.child(div().text_size(px(12.)).text_color(muted).child(note)))
                    .into_any_element()
            }
        };

        // Gear menu: appears when the row is hovered (or its menu is open).
        let gear_open = ui.gear == Some(key);
        let gear_entries = || -> Vec<MenuEntry> {
            let mut entries: Vec<MenuEntry> = Vec::new();
            if modified {
                entries.push(Some((
                    "Reset Setting".into(),
                    None,
                    Box::new(move |this: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>| {
                        this.set_settings_gear(None, cx);
                        this.reset_setting(key, cx);
                    }),
                )));
                entries.push(None);
            }
            entries.push(Some((
                "Copy Setting ID".into(),
                None,
                Box::new(move |this: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>| {
                    this.set_settings_gear(None, cx);
                    cx.write_to_clipboard(ClipboardItem::new_string(key.to_string()));
                }),
            )));
            entries.push(Some((
                "Copy Setting as JSON".into(),
                None,
                Box::new(move |this: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>| {
                    this.set_settings_gear(None, cx);
                    cx.write_to_clipboard(ClipboardItem::new_string(setting_json(key, &this.setting_value(key))));
                }),
            )));
            entries
        };
        let gear = self
            .icon_button("gear", Icon::Settings, "More Actions...".into(), cx, move |this, _, cx| {
                let open = this.settings_ui.as_ref().is_some_and(|ui| ui.gear == Some(key));
                this.set_settings_gear((!open).then_some(key), cx);
            })
            .size(px(22.))
            .when(!gear_open, |d| d.opacity(0.).group_hover("setting-row", |s| s.opacity(1.)));
        let gear = self.settings_popup(gear_open, gear.into_any_element(), "settings-gear-menu", gear_entries, px(24.), window, cx, |this, cx| {
            this.set_settings_gear(None, cx)
        });

        div()
            .id(key)
            .group("setting-row")
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .gap_1()
            .py_2()
            .pl(px(ROW_INDENT))
            .pr_3()
            .rounded_md()
            .hover(move |s| s.bg(hover))
            .when(modified, |d| {
                d.child(div().absolute().left_0().top(px(10.)).bottom(px(10.)).w(px(2.)).rounded_full().bg(accent))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .h(px(26.))
                    .ml(px(-26.))
                    .child(gear)
                    .child(div().text_color(muted).child(prefix))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(name)),
            )
            .child(div().text_size(px(11.)).text_color(muted).child(key))
            .when(spec.kind != SettingKind::Bool, |d| d.child(div().text_color(muted).child(spec.description)))
            .child(div().pt_1().child(control))
            .into_any_element()
    }

    /// Button next to a font input: menu of the fonts bundled with Tubruk. Installed fonts are typed.
    fn bundled_font_menu(&self, key: &'static str, window: &Window, cx: &Context<Self>) -> AnyElement {
        let open = self.settings_ui.as_ref().is_some_and(|ui| ui.dropdown == Some(key));
        let hover = self.color("toolbar.hoverBackground");
        let button = div()
            .id("bundled-fonts")
            .flex()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded_md()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(icon(Icon::ChevronDown, 14., self.color("icon.foreground")))
            .on_click(cx.listener(move |this, _, _, cx| this.set_settings_dropdown(Some(key), cx)));
        let entries = || {
            crate::bundled_families()
                .map(|family| -> MenuEntry {
                    Some((
                        family.into(),
                        Some("Included with Tubruk".into()),
                        Box::new(move |this: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>| {
                            this.set_settings_dropdown(None, cx);
                            this.write_setting(key, family.into(), cx);
                            this.refresh_setting_inputs(cx);
                        }),
                    ))
                })
                .collect()
        };
        self.settings_popup(open, button.into_any_element(), "bundled-fonts-menu", entries, px(32.), window, cx, |this, cx| {
            this.set_settings_dropdown(None, cx)
        })
    }

    /// Dropdown button for setting `key`.
    fn settings_dropdown(
        &self,
        key: &'static str,
        label: String,
        entries: impl FnOnce() -> Vec<MenuEntry>,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let open = self.settings_ui.as_ref().is_some_and(|ui| ui.dropdown == Some(key));
        let hover = self.color("toolbar.hoverBackground");
        let button = div()
            .id("dropdown")
            .flex()
            .items_center()
            .gap_1()
            .w(px(260.))
            .max_w_full()
            .h(px(28.))
            .pl_2()
            .pr_1()
            .rounded_md()
            .border_1()
            .border_color(self.color(if open { "focusBorder" } else { "input.border" }))
            .bg(self.color("input.background"))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(icon(Icon::ChevronDown, 14., self.color("icon.foreground")))
            .on_click(cx.listener(move |this, _, _, cx| this.set_settings_dropdown(Some(key), cx)));
        self.settings_popup(open, button.into_any_element(), "settings-dropdown-menu", entries, px(32.), window, cx, |this, cx| {
            this.set_settings_dropdown(None, cx)
        })
    }

    /// `anchor` with a menu below it (`top` px) while `open`. A transparent layer covers the
    /// window: a click anywhere (including `anchor`) only closes the menu via `close`.
    #[allow(clippy::too_many_arguments)]
    fn settings_popup(
        &self,
        open: bool,
        anchor: AnyElement,
        id: &'static str,
        entries: impl FnOnce() -> Vec<MenuEntry>,
        top: gpui::Pixels,
        window: &Window,
        cx: &Context<Self>,
        close: fn(&mut Self, &mut Context<Self>),
    ) -> AnyElement {
        let viewport = window.viewport_size();
        div()
            .relative()
            .flex_none()
            .child(anchor)
            .when(open, |d| {
                let overlay: Stateful<_> = div()
                    .id("settings-popup-overlay")
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| close(this, cx)));
                let menu = self.menu_list(id, entries(), cx);
                d.child(deferred(anchored().position(point(px(0.), px(0.))).child(overlay)).with_priority(2))
                    .child(div().absolute().top(top).left_0().child(deferred(anchored().child(menu)).with_priority(3)))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(key: &str) -> SettingSpec {
        settings::schema().into_iter().find(|s| s.key == key).unwrap()
    }

    #[test]
    fn filter_matches_text_modified_and_ids() {
        let tab = spec("editor.tabSize");
        let f = |q: &str| parse_filter(q);
        assert!(matches(&tab, &f(""), false));
        assert!(matches(&tab, &f("TAB size"), false), "case-insensitive");
        assert!(matches(&tab, &f("editor: tab"), false), "matches the title");
        assert!(matches(&tab, &f("editor.tab"), false), "matches the key");
        assert!(matches(&tab, &f("spaces"), false), "matches the description");
        assert!(!matches(&tab, &f("minimap"), false));
        assert!(!matches(&tab, &f("@modified"), false));
        assert!(matches(&tab, &f("@modified tab"), true));
        assert!(matches(&tab, &f("@id:files.eol,editor.tabSize"), false));
        assert!(!matches(&tab, &f("@id:files.eol"), false));
        assert_eq!(f("@id:a,b  x  Y"), Filter { modified: false, ids: vec!["a".into(), "b".into()], lang: None, text: "x y".into() });
        // `@lang:` only shows settings that can be overridden per language.
        assert_eq!(f("@lang:markdown wrap").lang.as_deref(), Some("markdown"));
        assert!(matches(&tab, &f("@lang:markdown"), false));
        assert!(!matches(&spec("workbench.colorTheme"), &f("@lang:markdown"), false));
    }

    #[test]
    fn categories_nest_and_commonly_used() {
        let cursor = spec("editor.cursorStyle");
        assert!(in_category(&cursor, None));
        assert!(in_category(&cursor, Some("Text Editor")), "parent category includes subs");
        assert!(in_category(&cursor, Some("Text Editor/Cursor")));
        assert!(!in_category(&cursor, Some("Text Editor/Font")));
        assert!(in_category(&cursor, Some(COMMONLY)));
        assert!(!in_category(&spec("editor.cursorWidth"), Some(COMMONLY)));
        assert!(!in_category(&spec("workbench.colorTheme"), Some("Text")), "not just a prefix");

        let entries = toc(&settings::schema());
        assert_eq!(entries[0], (COMMONLY, COMMONLY, 0));
        assert!(entries.contains(&("Text Editor/Cursor", "Cursor", 1)));
        let text = entries.iter().position(|e| e.0 == "Text Editor").unwrap();
        let cursor = entries.iter().position(|e| e.0 == "Text Editor/Cursor").unwrap();
        assert!(text < cursor, "parent before its subs");
    }

    #[test]
    fn parse_number_validates_range_and_integer() {
        assert_eq!(parse_number(" 14 ", 6., 100., false), Ok(json!(14)));
        assert_eq!(parse_number("13.5", 6., 100., false), Ok(json!(13.5)));
        assert_eq!(parse_number("2.5", 1., 16., true), Err("Value must be an integer.".into()));
        assert_eq!(parse_number("0", 1., 16., true), Err("Value must be greater than or equal to 1.".into()));
        assert_eq!(parse_number("17", 1., 16., true), Err("Value must be less than or equal to 16.".into()));
        assert_eq!(parse_number("abc", 1., 16., true), Err("Value must be a number.".into()));
        assert_eq!(parse_number("inf", 1., 16., false), Err("Value must be a number.".into()));
    }

    #[test]
    fn values_compare_and_display_like_settings() {
        assert!(same_value(&json!(14), &json!(14.0)));
        assert!(same_value(&json!(13.3), &json!(13.3f32)), "f32 from Settings");
        assert!(!same_value(&json!(14), &json!(15)));
        assert_eq!(display_value(&json!(13.3f32)), "13.3");
        assert_eq!(display_value(&json!(4)), "4");
        assert_eq!(display_value(&Value::Null), "");
        assert_eq!(setting_json("editor.tabSize", &json!(2)), "\"editor.tabSize\": 2");
    }
}
