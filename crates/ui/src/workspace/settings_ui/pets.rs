//! Pet manager in the Settings UI (`tubruk.pets.list`): one card per pet with the pet's image,
//! name, species, fur color, size, and a remove button, plus an Add Pet button. Every change
//! is written straight to settings.json; `tick_pets` applies it to the pets around the window
//! (new pets are opened one by one, with progress shown next to the Add Pet button).

use gpui::{AnimationExt, AnyElement, Context, ElementId, Entity, Focusable, FontWeight, Transformation, Window, canvas, div, prelude::*, px, radians, rgb};
use std::time::Duration;
use serde_json::Value;

use super::{SettingsUi, Workspace};
use crate::EditorView;
use crate::editor_view::Newline;
use crate::icons::{Icon, icon};
use crate::pets::{MAX_PETS, SIZES, Species};
use editor::Editor;

const KEY: &str = "tubruk.pets.list";
/// Maximum name length (characters).
const NAME_MAX: usize = 24;
/// Width of the pet image on the card (px).
const PREVIEW: f32 = 64.;

/// New pet for Add Pet: a species not yet present (in `Species::ALL` order), its default name
/// (numbered if already taken).
fn new_pet(list: &[settings::Pet]) -> settings::Pet {
    let kind = Species::ALL.into_iter().find(|s| !list.iter().any(|p| p.kind == s.key())).unwrap_or(Species::ALL[list.len() % Species::ALL.len()]);
    let base = kind.default_name();
    let name = (1..).map(|n| if n == 1 { base.to_string() } else { format!("{base} {n}") }).find(|n| !list.iter().any(|p| &p.name == n)).expect("name");
    settings::Pet { kind: kind.key().into(), name, color: String::new(), size: "medium".into() }
}

/// Changes the species of pet `i`: color reverts to default, the old species' default name is replaced too.
fn set_kind(pet: &mut settings::Pet, kind: Species) {
    if pet.name == Species::from_key(&pet.kind).default_name() {
        pet.name = kind.default_name().into();
    }
    pet.kind = kind.key().into();
    pet.color.clear();
}

impl SettingsUi {
    pub(super) fn pet_name(&self, i: usize) -> Option<&Entity<EditorView>> {
        self.pet_names.get(i)
    }
}

impl Workspace {
    /// Rebuilds the name inputs, one per pet in settings.
    pub(super) fn sync_pet_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_ui.is_none() {
            return;
        }
        let mut inputs = Vec::new();
        let mut blur = Vec::new();
        for (i, pet) in self.settings.pets.iter().take(MAX_PETS).enumerate() {
            let input = cx.new(|cx| {
                let mut input = EditorView::input(&self.settings, &self.theme, cx);
                input.editor = Editor::from_text(&pet.name);
                input.set_placeholder("Name".into(), cx);
                input
            });
            let handle = input.focus_handle(cx);
            blur.push(cx.on_blur(&handle, window, move |this, _, cx| this.commit_pet_name(i, cx)));
            inputs.push(input);
        }
        if let Some(ui) = &mut self.settings_ui {
            ui.pet_names = inputs;
            ui._pet_blur = blur;
        }
    }

    fn commit_pet_name(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(input) = self.settings_ui.as_ref().and_then(|ui| ui.pet_name(i)) else { return };
        let name: String = input.read(cx).text().trim().chars().take(NAME_MAX).collect();
        if self.settings.pets.get(i).is_some_and(|p| p.name != name) {
            self.edit_pets(cx, |list| list[i].name = name);
        }
    }

    /// Changes the pet list then writes it to settings.json.
    fn edit_pets(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Vec<settings::Pet>)) {
        let mut list = self.settings.pets.clone();
        list.truncate(MAX_PETS);
        edit(&mut list);
        self.update_setting(KEY, serde_json::to_value(list).unwrap_or(Value::Null), cx);
        // The name may change too (species change): sync the input contents, otherwise the old name
        // is written again when the input loses focus.
        let Some(ui) = &self.settings_ui else { return };
        for (input, pet) in ui.pet_names.iter().zip(&self.settings.pets) {
            if input.read(cx).text().trim() != pet.name {
                input.update(cx, |input, cx| {
                    input.editor = Editor::from_text(&pet.name);
                    cx.notify();
                });
            }
        }
    }

    /// Contents of the `tubruk.pets.list` setting row.
    pub(super) fn render_pet_manager(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let ui = self.shown_settings_ui().expect("settings dialog open");
        let muted = self.color("descriptionForeground");
        let line = self.hairline();
        let count = self.settings.pets.len().min(MAX_PETS);
        let rows = self.settings.pets.iter().take(MAX_PETS).enumerate().map(|(i, pet)| {
            let species = Species::from_key(&pet.kind);
            let fur = crate::pets::fur(pet);
            let shapes = crate::pets::still(species, fur);
            let (vw, vh) = crate::pets::VIEW_SIZE;
            let k = PREVIEW / vw;
            let preview = div()
                .flex_none()
                .w(px(PREVIEW))
                .h(px(vh * k * 0.86))
                .overflow_hidden()
                .child(canvas(|_, _, _| {}, move |b, _, window, _| crate::pets::paint_shapes(&shapes, gpui::point(b.origin.x, b.origin.y - px(vh * k * 0.2)), k, window)).w(px(PREVIEW)).h(px(vh * k)));

            let name = match ui.pet_name(i) {
                Some(input) => div()
                    .flex()
                    .w(px(170.))
                    .on_action(cx.listener(move |this, _: &Newline, _, cx| this.commit_pet_name(i, cx)))
                    .child(self.input_box(input, window, cx))
                    .into_any_element(),
                None => div().font_weight(FontWeight::SEMIBOLD).child(pet.name.clone()).into_any_element(),
            };
            let kinds = div().flex().flex_wrap().gap_1().children(Species::ALL.into_iter().enumerate().map(|(j, s)| {
                self.pet_chip(("pet-kind", i * 16 + j), s.label(), s == species, cx, move |this, cx| {
                    this.edit_pets(cx, |list| set_kind(&mut list[i], s));
                })
            }));
            let swatches = div().flex().items_center().gap(px(6.)).children(species.swatches().iter().enumerate().map(|(j, &c)| {
                let on = c == fur;
                let ring = self.color("focusBorder");
                div()
                    .id(("pet-color", i * 16 + j))
                    .size(px(18.))
                    .rounded_full()
                    .cursor_pointer()
                    .border_2()
                    .border_color(if on { ring } else { gpui::transparent_black().into() })
                    .p(px(2.))
                    .child(div().size_full().rounded_full().bg(rgb(c)).border_1().border_color(line))
                    .tooltip(self.tooltip(if j == 0 { "Default color".into() } else { format!("#{c:06x}").into() }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let color = if j == 0 { String::new() } else { format!("#{c:06x}") };
                        this.edit_pets(cx, |list| list[i].color = color);
                    }))
            }));
            let sizes = div().flex().gap_1().children(SIZES.iter().enumerate().map(|(j, &(value, label))| {
                let current = if SIZES.iter().any(|(v, _)| *v == pet.size) { pet.size.as_str() } else { "medium" };
                self.pet_chip(("pet-size", i * 16 + j), label, current == value, cx, move |this, cx| {
                    this.edit_pets(cx, |list| list[i].size = value.into());
                })
            }));
            let remove = self.icon_button(("pet-remove", i), Icon::Trash, "Remove Pet".into(), cx, move |this, window, cx| {
                this.edit_pets(cx, |list| {
                    list.remove(i);
                });
                this.sync_pet_inputs(window, cx);
            });
            let pitch = ui.pet_row_pitch.clone();
            div()
                .id(("pet-row", i))
                .relative()
                // Card height + gap (gap_2), for scrolling on Add Pet.
                .child(canvas(move |b, _, _| pitch.set(f32::from(b.size.height) + 8.), |_, _, _, _| {}).absolute().inset_0())
                .flex()
                .items_center()
                .gap_3()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(line)
                .child(preview)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .child(div().flex().flex_wrap().items_center().gap_2().child(name).child(kinds))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_3()
                                .child(swatches)
                                .child(div().w(px(1.)).h(px(14.)).bg(line))
                                .child(sizes),
                        ),
                )
                .child(remove)
        });
        let full = count >= MAX_PETS;
        // Pet windows are opened one by one after the click (each takes time): show
        // the progress until all pets appear.
        let pending = self.pets.as_ref().map_or(0, |p| p.pending());
        let reduce = cx.reduce_motion();
        let adding = (pending > 0).then(|| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .text_size(px(12.))
                .text_color(muted)
                .child(icon(Icon::Refresh, 12., muted).with_animation(
                    "pet-adding",
                    crate::anim::looped(Duration::from_millis(1200)),
                    move |svg, t| svg.with_transformation(Transformation::rotate(radians(if reduce { 0. } else { t * std::f32::consts::TAU }))),
                ))
                .child(if pending == 1 { "Bringing the pet in…".to_string() } else { format!("Bringing {pending} pets in…") })
        });
        let add = div()
            .id("pet-add")
            .flex()
            .items_center()
            .gap_1()
            .h(px(26.))
            .px_2()
            .rounded(px(4.))
            .text_color(self.color("button.foreground"))
            .bg(self.color("button.background"))
            .map(|d| match full {
                true => d.opacity(0.5),
                false => d.cursor_pointer().hover(|s| s.opacity(0.9)).on_click(cx.listener(|this, _, window, cx| {
                    this.edit_pets(cx, |list| {
                        let pet = new_pet(list);
                        list.push(pet);
                    });
                    this.sync_pet_inputs(window, cx);
                    // A new card pushes the button down: scroll by one card so the new card
                    // is visible and the button stays under the mouse (GPUI clamps to the end of the list).
                    if let Some(ui) = &this.settings_ui {
                        let off = ui.rows_scroll.offset();
                        ui.rows_scroll.set_offset(gpui::point(off.x, off.y - px(ui.pet_row_pitch.get())));
                    }
                })),
            })
            .child(icon(Icon::Plus, 14., self.color("button.foreground")))
            .child("Add Pet");
        div()
            .flex()
            .flex_col()
            .gap_2()
            .max_w(px(640.))
            .children(rows)
            .when(count == 0, |d| d.child(div().text_color(muted).child("No pets. Add one to let it roam around the window.")))
            .child(div().flex().items_center().gap_3().child(add).child(div().text_size(px(12.)).text_color(muted).child(format!("{count} of {MAX_PETS}"))).children(adding))
            .into_any_element()
    }

    /// Small choice button (species, size); lit when `active`.
    fn pet_chip(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        active: bool,
        cx: &Context<Self>,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> impl IntoElement {
        let hover = self.color("toolbar.hoverBackground");
        div()
            .id(id)
            .flex()
            .items_center()
            .h(px(22.))
            .px_2()
            .rounded(px(4.))
            .text_size(px(12.))
            .border_1()
            .map(|d| match active {
                true => d
                    .bg(self.color("inputOption.activeBackground"))
                    .text_color(self.color("inputOption.activeForeground"))
                    .border_color(self.color("focusBorder")),
                false => d
                    .cursor_pointer()
                    .border_color(self.hairline())
                    .text_color(self.color("descriptionForeground"))
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx))),
            })
            .child(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_pets_pick_unused_species_and_names() {
        let mut list = vec![settings::Pet::default()];
        let p = new_pet(&list);
        assert_eq!((p.kind.as_str(), p.name.as_str()), ("dog", "Bean"));
        for _ in 0..4 {
            let p = new_pet(&list);
            list.push(p);
        }
        let sixth = new_pet(&list);
        assert_eq!(sixth.name, "Mochi 2");
    }

    #[test]
    fn changing_species_resets_color_and_default_name() {
        let mut p = settings::Pet { color: "#123456".into(), ..settings::Pet::default() };
        set_kind(&mut p, Species::Fox);
        assert_eq!((p.kind.as_str(), p.name.as_str(), p.color.as_str()), ("fox", "Dusk", ""));
        p.name = "Ruby".into();
        set_kind(&mut p, Species::Blob);
        assert_eq!(p.name, "Ruby");
    }
}
