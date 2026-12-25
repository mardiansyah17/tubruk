//! Confirmation dialogs (`window.prompt`), drawn inside the window in the theme's colors instead of the
//! native message box of the OS. Like the native one it is modal: everything beneath it is blocked.

use gpui::{
    Animation, AnimationExt, App, BoxShadow, Context, EventEmitter, FocusHandle, Focusable, FontWeight, Global, KeyDownEvent,
    PromptButton, PromptHandle, PromptLevel, PromptResponse, RenderablePromptHandle, Rgba, Role, SharedString, WeakEntity, Window, div,
    point, prelude::*, px,
};

use super::Workspace;
use crate::agent_view::contrast;
use crate::anim;
use crate::icons::{Icon, icon};

/// Use [`Prompt`] for every `window.prompt` of the app.
pub fn install_prompts(cx: &mut App) {
    cx.set_prompt_builder(build);
}

/// The prompt shown last, in any window.
struct Latest(WeakEntity<Prompt>);

impl Global for Latest {}

fn build(level: PromptLevel, message: &str, detail: Option<&str>, actions: &[PromptButton], handle: PromptHandle, window: &mut Window, cx: &mut App) -> RenderablePromptHandle {
    // A prompt replaces the one still open (which then counts as cancelled). The focus goes back to what was
    // focused before that one, not to the dialog that is gone.
    let replaced = cx.try_global::<Latest>().and_then(|l| l.0.upgrade()).filter(|p| p.read(cx).focus.is_focused(window));
    if let Some(previous) = replaced.and_then(|p| p.read(cx).previous.clone()) {
        window.focus(&previous, cx);
    }
    let previous = window.focused(cx);
    let prompt = cx.new(|cx| Prompt {
        level,
        message: message.to_string().into(),
        detail: detail.map(|d| d.to_string().into()),
        actions: actions.to_vec(),
        selected: 0,
        keyboard: false,
        focus: cx.focus_handle(),
        previous,
    });
    cx.set_global(Latest(prompt.downgrade()));
    handle.with_view(prompt, window, cx)
}

struct Prompt {
    level: PromptLevel,
    message: SharedString,
    detail: Option<SharedString>,
    actions: Vec<PromptButton>,
    /// Button pressed by Enter.
    selected: usize,
    /// The selection was moved with the keyboard: its button gets a focus ring.
    keyboard: bool,
    focus: FocusHandle,
    previous: Option<FocusHandle>,
}

impl EventEmitter<PromptResponse> for Prompt {}

impl Focusable for Prompt {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The button Esc stands for: Cancel, or OK in a dialog that only informs.
fn escape_answer(actions: &[PromptButton]) -> Option<usize> {
    actions.iter().position(PromptButton::is_cancel).or_else(|| actions.iter().position(|a| matches!(a, PromptButton::Ok(_))))
}

/// The button throws something away: it is drawn in the error color.
fn is_destructive(label: &str) -> bool {
    matches!(label.split(' ').next(), Some("Delete" | "Discard" | "Drop" | "Uninstall" | "Abort"))
}

/// Background, hover background, and text of a destructive button. Themes have no text color for on top of
/// `errorForeground`: black or white, whichever reads better (always at least 4.5:1); hovering adds contrast.
fn danger_colors(error: Rgba) -> (Rgba, Rgba, Rgba) {
    let (black, white) = (gpui::rgba(0x000000ff), gpui::rgba(0xffffffff));
    let (text, away) = if contrast(white, error) >= contrast(black, error) { (white, black) } else { (black, white) };
    (error, anim::mix(error, away, 0.15), text)
}

impl Prompt {
    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let count = self.actions.len();
        let step = match event.keystroke.key.as_str() {
            // The key that opened the dialog, still held down, must not answer it.
            "enter" | "space" if !event.is_held => return cx.emit(PromptResponse(self.selected)),
            "escape" if !event.is_held => return escape_answer(&self.actions).into_iter().for_each(|i| cx.emit(PromptResponse(i))),
            "tab" if event.keystroke.modifiers.shift => count - 1,
            "left" | "up" => count - 1,
            "tab" | "right" | "down" => 1,
            _ => return,
        };
        self.selected = (self.selected + step) % count;
        self.keyboard = true;
        cx.notify();
    }
}

impl Render for Prompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Code that ran right after the prompt was opened may have moved the focus, and the keys would then go
        // to the editor beneath.
        if !self.focus.is_focused(window) {
            let this = cx.weak_entity();
            window.on_next_frame(move |window, cx| {
                if let Some(focus) = this.upgrade().map(|p| p.read(cx).focus.clone()) {
                    window.focus(&focus, cx);
                }
            });
        }
        let workspace = window.root::<Workspace>().flatten().expect("only workspace windows ask");
        let workspace = workspace.read(cx);
        let color = |key: &str| workspace.color(key);
        let (foreground, card, hairline) = (color("foreground"), color("editorWidget.background"), workspace.hairline());
        let accent = color("focusBorder");
        let (glyph, tone) = match self.level {
            PromptLevel::Info => (Icon::Info, accent),
            PromptLevel::Warning => (Icon::Warning, color("editorWarning.foreground")),
            PromptLevel::Critical => (Icon::CircleX, color("errorForeground")),
        };

        let buttons = self.actions.iter().enumerate().map(|(i, action)| {
            let label = action.label().clone();
            let (bg, hover, fg) = match i {
                _ if is_destructive(&label) => danger_colors(color("errorForeground")),
                0 => (color("button.background"), color("button.hoverBackground"), color("button.foreground")),
                _ => (card, anim::mix(card, foreground, 0.08), foreground),
            };
            let ring = |color: Rgba, spread: f32| BoxShadow {
                color: color.into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(spread),
                inset: false,
            };
            div()
                .id(i)
                .role(Role::Button)
                .aria_label(label.clone())
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .h(px(30.))
                .min_w(px(76.))
                .px(px(14.))
                .rounded(px(7.))
                .border_1()
                // Only the plain buttons have an outline, the others a fill.
                .border_color(if bg == card { Rgba { a: 0.16, ..foreground } } else { gpui::transparent_black().into() })
                .bg(bg)
                .text_color(fg)
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .active(|s| s.opacity(0.8))
                // A gap in the card's color, then the ring.
                .when(self.keyboard && i == self.selected, |d| d.shadow(vec![ring(accent, 3.5), ring(card, 2.)]))
                .child(label)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(PromptResponse(i))))
        });

        let dialog = div()
            .id("prompt")
            .role(Role::AlertDialog)
            .aria_label(self.message.clone())
            .when_some(self.detail.clone(), |d, detail| d.aria_description(detail))
            .w(px(420.))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(20.))
            .p(px(20.))
            .rounded(px(12.))
            .border_1()
            .border_color(hairline)
            .bg(card)
            .shadow_xl()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(14.))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(36.))
                            .rounded(px(10.))
                            .bg(Rgba { a: 0.14, ..tone })
                            .child(icon(glyph, 18., tone)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .min_h(px(36.))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .gap(px(4.))
                            .child(div().text_size(px(14.)).line_height(px(20.)).font_weight(FontWeight::SEMIBOLD).child(self.message.clone()))
                            .children(self.detail.clone().map(|detail| {
                                div()
                                    .id("prompt-detail")
                                    .max_h(window.viewport_size().height * 0.5)
                                    .overflow_y_scroll()
                                    .line_height(px(19.))
                                    .text_color(color("descriptionForeground"))
                                    .child(detail)
                            })),
                    ),
            )
            .child(div().flex().flex_wrap().justify_end().gap(px(8.)).children(buttons));

        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .occlude()
            .cursor_default()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .font_family(workspace.ui_font.clone())
            .text_size(px(13.))
            .text_color(foreground)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(color("widget.shadow"))
                    .with_animation("prompt-backdrop-in", Animation::new(anim::ENTER), |d, t| d.opacity(0.6 * t)),
            )
            .child(anim::popup(dialog, "prompt-in", -10., None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actions(labels: &[&str]) -> Vec<PromptButton> {
        labels.iter().map(|l| (*l).into()).collect()
    }

    #[test]
    fn escape_never_confirms() {
        assert_eq!(escape_answer(&actions(&["Save", "Don't Save", "Cancel"])), Some(2));
        assert_eq!(escape_answer(&actions(&["OK", "OK, Don't Ask Again", "Cancel"])), Some(2));
        assert_eq!(escape_answer(&actions(&["OK", "Copy"])), Some(0), "About: Esc closes it");
        assert_eq!(escape_answer(&actions(&["Delete"])), None);
    }

    #[test]
    fn destructive_buttons_are_recognized_and_readable() {
        assert!(["Delete", "Delete Branch", "Discard Changes", "Drop Stash", "Uninstall", "Abort Merge"].into_iter().all(is_destructive));
        assert!(!["Save", "Don't Save", "Close", "Replace", "Cancel"].into_iter().any(is_destructive));
        for theme in theme::Theme::builtin() {
            let (bg, hover, fg) = danger_colors(gpui::rgba(theme.color("errorForeground")));
            for bg in [bg, hover] {
                let ratio = contrast(fg, bg);
                assert!(ratio >= 4.5, "{fg:?} on {bg:?}: {ratio:.2}:1");
            }
        }
    }
}
