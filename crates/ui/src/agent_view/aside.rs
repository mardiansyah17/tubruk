//! Side chat (`/btw`): questions asked next to the running work and answered from the conversation so far.
//! They live in a panel of their own (a column next to a wide chat, a sheet above the composer of a narrow
//! one) and never enter the chat. Threads are kept per session in `<config>/asides.json`.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use agent_protocol::SlashCommand;
use gpui::{Animation, AnimationExt, AnyElement, Context, Div, Entity, Focusable, FontWeight, MouseButton, MouseDownEvent, Pixels, Render, ScrollHandle, SharedString, SpringAnimation, WeakEntity, Window, canvas, div, prelude::*, px, rgba};
use serde::{Deserialize, Serialize};
use settings::Settings;
use theme::Theme;

use super::agent::Session;
use super::{AgentView, Md, button_gradient};
use crate::EditorView;
use crate::anim;
use crate::editor_view::{CollapseCursors, Newline, Tab};
use crate::icons::{Icon, icon};

const NAME: &str = "btw";
const FILE: &str = "asides.json";
/// Threads kept in [`FILE`]: the sessions asked about last.
const KEPT: usize = 10;
/// Chats at least this wide show the panel as a column on the right, narrower ones as a sheet above the composer.
const COLUMN_FROM: f32 = 900.;
/// Quoted chat text longer than this is cut: the question is about that spot, the conversation is known anyway.
const MAX_QUOTE: usize = 4000;
const MAX_LINES: usize = 6;
const ROOMY: f32 = 580.;
/// Entrance animations only run for things that just happened, not for a thread scrolled or opened again.
const FRESH: Duration = Duration::from_millis(600);

struct Exchange {
    id: u64,
    /// Text selected in the chat that the question is about.
    quote: Option<String>,
    question: String,
    /// `None` while waiting; parsed answer + its Markdown, or an error.
    answer: Option<Result<(Vec<Md>, String), String>>,
    /// When it was asked, then when it was answered. `None`: loaded from the file.
    changed: Option<Instant>,
}

pub(super) struct Aside {
    pub(super) open: bool,
    pub(super) input: Entity<EditorView>,
    thread: Entity<Thread>,
    exchanges: Vec<Exchange>,
    next_id: u64,
    scroll: ScrollHandle,
    /// 0 = closed, 1 = fully open.
    slide: anim::Tween,
    /// Size of the whole chat view, from the previous frame.
    area: Rc<Cell<gpui::Size<Pixels>>>,
    /// Width as a column, height as a sheet.
    size: [f32; 2],
    /// Edge being dragged: mouse position and panel size at the start.
    drag: Option<(f32, f32)>,
    /// An answer came in while the panel was closed.
    unseen: bool,
}

/// The exchanges as a cached view of their own: composer decorations tick many times per second, and animations
/// in here must not rebuild the chat.
pub(super) struct Thread {
    agent: WeakEntity<AgentView>,
}

impl Render for Thread {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.agent.upgrade() {
            Some(agent) => agent.update(cx, |a, cx| a.render_aside_thread(cx)),
            None => div().into_any_element(),
        }
    }
}

/// Entry in the `/` menu: the CLI doesn't advertise it outside the terminal. Without an argument hint, so
/// picking it opens the panel right away.
pub(super) fn command() -> SlashCommand {
    SlashCommand { name: NAME.into(), description: "Ask a side question without interrupting the work".into(), argument_hint: String::new() }
}

/// Question of a `/btw question` input (empty without one); `None` if it is something else.
pub(super) fn question(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix('/')?.strip_prefix(NAME)?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

/// `text` as a Markdown quote.
fn quoted(text: &str) -> String {
    text.trim().lines().map(|l| format!("> {l}").trim_end().to_string()).collect::<Vec<_>>().join("\n")
}

fn prompt(quote: Option<&str>, question: &str) -> String {
    match quote {
        Some(q) => format!("{}\n\n{question}", quoted(q)),
        None => question.to_string(),
    }
}

/// Panel size `wanted` within `min` and what the chat can spare; a tiny chat gives all it can.
fn fit(wanted: f32, min: f32, max: f32) -> f32 {
    wanted.max(min).min(max.max(0.))
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct Saved {
    session: String,
    /// Quote, question, answer.
    thread: Vec<(Option<String>, String, String)>,
}

fn read(dir: &Path) -> Vec<Saved> {
    std::fs::read(dir.join(FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Replace the thread of `saved.session` (removed when empty) as the most recent one.
fn write(dir: &Path, saved: Saved) -> std::io::Result<()> {
    // Read again: other windows write this file too.
    let mut all = read(dir);
    all.retain(|s| s.session != saved.session);
    if !saved.thread.is_empty() {
        all.push(saved);
    }
    all.drain(..all.len().saturating_sub(KEPT));
    std::fs::create_dir_all(dir)?;
    platform::write_atomic(&dir.join(FILE), &serde_json::to_vec(&all)?)
}

impl Aside {
    pub(super) fn new(size: [Option<f32>; 2], settings: &Settings, theme: &Theme, cx: &mut Context<AgentView>) -> Self {
        let input = cx.new(|cx| EditorView::multiline_input(settings, theme, cx));
        cx.observe(&input, |this, _, cx| this.refresh(cx)).detach();
        let agent = cx.weak_entity();
        Self {
            open: false,
            input,
            thread: cx.new(|_| Thread { agent }),
            exchanges: Vec::new(),
            next_id: 0,
            scroll: ScrollHandle::new(),
            slide: anim::Tween::new(0., Duration::from_millis(240)),
            area: Rc::default(),
            size: [size[0].unwrap_or(380.), size[1].unwrap_or(340.)],
            drag: None,
            unseen: false,
        }
    }

    /// The conversation is replaced: its thread is in the file.
    pub(super) fn reset(&mut self) {
        self.exchanges.clear();
        (self.open, self.unseen) = (false, false);
    }

    pub(super) fn changed<V>(&self, cx: &mut Context<V>) {
        self.thread.update(cx, |_, cx| cx.notify());
    }

    fn is_column(&self) -> bool {
        f32::from(self.area.get().width) >= COLUMN_FROM
    }

    /// Current width (column) or height (sheet).
    fn extent(&self) -> f32 {
        let area = self.area.get();
        match self.is_column() {
            true => fit(self.size[0], 280., f32::from(area.width) * 0.5),
            false => fit(self.size[1], 200., f32::from(area.height) * 0.65),
        }
    }

    pub(super) fn in_use(&self) -> bool {
        self.open || !self.exchanges.is_empty()
    }

    /// The sheet stands where the mascot walks.
    pub(super) fn covers_composer(&self) -> bool {
        !self.is_column() && (self.open || self.slide.is_running(Instant::now()))
    }

    /// Answered questions, as the CLI wants them for a follow-up.
    fn history(&self) -> Vec<(String, String)> {
        self.exchanges.iter().filter_map(|e| Some((prompt(e.quote.as_deref(), &e.question), e.answer.as_ref()?.as_ref().ok()?.1.clone()))).collect()
    }
}

impl AgentView {
    /// The composer's toolbar has space for everything, even with a long mode name.
    pub(super) fn roomy(&self) -> bool {
        !(self.width > 0. && self.width < ROOMY)
    }

    pub(super) fn open_aside(&mut self, cx: &mut Context<Self>) {
        (self.aside.open, self.aside.unseen) = (true, false);
        self.focus_next = Some(self.aside.input.focus_handle(cx));
        self.aside.scroll.scroll_to_bottom();
        self.aside.changed(cx);
        self.refresh(cx);
    }

    fn close_aside(&mut self, cx: &mut Context<Self>) {
        self.aside.open = false;
        self.focus_next = Some(self.input.focus_handle(cx));
        self.refresh(cx);
    }

    /// Ask what is in the panel's input, about the text selected in the chat if there is any.
    fn send_aside(&mut self, cx: &mut Context<Self>) {
        let question = self.aside.input.read(cx).text().trim().to_string();
        if !question.is_empty() && self.ask_aside(question, cx) {
            self.aside.input.update(cx, |v, cx| v.set_text("", cx));
        }
    }

    /// Whether the question was sent. Several can wait for their answers at the same time.
    pub(super) fn ask_aside(&mut self, question: String, cx: &mut Context<Self>) -> bool {
        let quote = Some(self.selected_text()).filter(|t| !t.trim().is_empty()).map(|t| match t.char_indices().nth(MAX_QUOTE) {
            Some((end, _)) => format!("{}…", &t[..end]),
            None => t,
        });
        self.text_selection = None;
        self.ask_aside_about(quote, question, cx)
    }

    fn ask_aside_about(&mut self, quote: Option<String>, question: String, cx: &mut Context<Self>) -> bool {
        if self.session.is_none() {
            self.start(cx);
        }
        cx.notify();
        let Some(session) = self.session.as_ref().and_then(Session::claude) else { return false };
        let request = session.side_question(&prompt(quote.as_deref(), &question), &self.aside.history());
        let id = self.aside.next_id;
        self.aside.next_id += 1;
        self.aside.exchanges.push(Exchange { id, quote, question, answer: None, changed: Some(Instant::now()) });
        self.open_aside(cx);
        cx.spawn(async move |this, cx| {
            let answer = request.await;
            this.update(cx, |this, cx| {
                // Cleared, or another conversation by now.
                let Some(ix) = this.aside.exchanges.iter().position(|e| e.id == id) else { return };
                let exchange = &mut this.aside.exchanges[ix];
                exchange.answer = Some(answer.map(|text| (crate::markdown::parse(&text), text)).map_err(|e| e.to_string()));
                exchange.changed = Some(Instant::now());
                // Start reading a long answer at its question, not at its end.
                if ix + 1 == this.aside.exchanges.len() {
                    this.aside.scroll.scroll_to_top_of_item(ix);
                }
                this.aside.unseen = !this.aside.open;
                this.save_aside();
                this.aside.changed(cx);
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
        true
    }

    /// The session has an id now, or another one after a rewind: its thread goes with it.
    pub(super) fn carry_aside(&self) {
        if !self.aside.exchanges.is_empty() {
            self.save_aside();
        }
    }

    fn save_aside(&self) {
        let (Some(dir), Some(session)) = (platform::config_dir(), self.session_id.clone()) else { return };
        let answered = |e: &Exchange| Some((e.quote.clone(), e.question.clone(), e.answer.as_ref()?.as_ref().ok()?.1.clone()));
        // Failing to write only loses the thread for the next time this session is opened.
        write(&dir, Saved { session, thread: self.aside.exchanges.iter().filter_map(answered).collect() }).ok();
    }

    /// Bring back the thread of the session that was just opened.
    pub(super) fn load_aside(&mut self) {
        let Some(saved) = platform::config_dir().and_then(|dir| read(&dir).into_iter().find(|s| Some(&s.session) == self.session_id.as_ref())) else { return };
        for (quote, question, text) in saved.thread {
            let id = self.aside.next_id;
            self.aside.next_id += 1;
            self.aside.exchanges.push(Exchange { id, quote, question, answer: Some(Ok((crate::markdown::parse(&text), text))), changed: None });
        }
    }

    /// Composer button: opens and closes the panel; a dot while an unread answer waits. In a narrow chat it is only
    /// there when there is something to go back to (`/btw` opens it too).
    pub(super) fn render_aside_chip(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.agent != super::Agent::Claude || !(self.roomy() || self.aside.in_use()) {
            return None;
        }
        let accent = rgba(self.palette().accent);
        let color = if self.aside.open || self.aside.unseen { accent } else { self.color("descriptionForeground") };
        let tip = if self.aside.unseen { "Side chat: new answer" } else { "Side chat: ask without interrupting the work" };
        Some(
            self.chip("aside", cx, |this, cx| if this.aside.open { this.close_aside(cx) } else { this.open_aside(cx) })
                .relative()
                .child(icon(Icon::Message, 14., color))
                .when(self.aside.unseen, |d| d.child(div().absolute().top(px(4.)).right(px(4.)).size(px(6.)).rounded_full().bg(accent)))
                .tooltip(crate::workspace::tooltip(tip.into(), platform::default_ui_font().into(), &self.theme)),
        )
    }

    /// Advance the slide; whether there is anything to draw, and where: `(as a column, its element)`.
    pub(super) fn render_aside(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<(bool, AnyElement)> {
        let target = if self.aside.open { 1. } else { 0. };
        let t = self.aside.slide.drive(target, cx.reduce_motion(), window, &self.pulse);
        if t <= 0. {
            return None;
        }
        let placeholder = if self.aside.exchanges.is_empty() { "Ask a side question…" } else { "Ask a follow-up…" };
        self.aside.input.update(cx, |v, cx| v.set_placeholder(placeholder.into(), cx));
        let (column, extent) = (self.aside.is_column(), self.aside.extent());
        let panel = self.render_aside_panel(column, window, cx);
        // The panel keeps its size and slides out from behind the edge it belongs to; the chat makes room.
        let el = match column {
            true => div().flex_none().h_full().w(px(extent * t)).overflow_hidden().child(panel.h_full().w(px(extent)).border_l_1()),
            // Shrinks when a popup of the composer needs the height.
            false => div().min_h_0().w_full().h(px(extent * t)).overflow_hidden().flex().justify_center().px_4().child(
                panel.w_full().max_w(px(820.)).map(|d| if t < 1. { d.h(px(extent - 4.)) } else { d.h_full() }).rounded(px(14.)).border_1(),
            ),
        };
        Some((column, el.into_any_element()))
    }

    /// Records the size of the chat view, which decides where the panel goes.
    pub(super) fn measure_aside(&self) -> impl IntoElement + use<> {
        let area = self.aside.area.clone();
        canvas(move |bounds, _, _| area.set(bounds.size), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
    }

    pub(super) fn drag_aside(&mut self, e: &gpui::MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((from, size)) = self.aside.drag else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            return self.drop_aside(cx);
        }
        let column = self.aside.is_column();
        let at = f32::from(if column { e.position.x } else { e.position.y });
        self.aside.size[usize::from(!column)] = size + from - at;
        self.refresh(cx);
    }

    pub(super) fn drop_aside(&mut self, cx: &mut Context<Self>) {
        if self.aside.drag.take().is_some() {
            // What is shown, not how far the mouse went.
            let (i, key) = if self.aside.is_column() { (0, "aside_width") } else { (1, "aside_height") };
            self.aside.size[i] = self.aside.extent();
            self.remember(key, &self.aside.size[i].round().to_string());
            self.refresh(cx);
        }
    }

    fn render_aside_panel(&self, column: bool, window: &Window, cx: &Context<Self>) -> Div {
        let (muted, border) = (self.color("descriptionForeground"), self.faint("widget.border", 0.9));
        let accent = rgba(self.palette().accent);
        let tip = |text: &'static str| crate::workspace::tooltip(text.into(), platform::default_ui_font().into(), &self.theme);
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(40.))
            .pl(px(14.))
            .pr(px(8.))
            .child(icon(Icon::Message, 14., accent))
            .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child("Side chat"))
            .when(!self.aside.exchanges.is_empty(), |d| {
                d.child(
                    self.chip("aside-clear", cx, |this, cx| {
                        this.aside.exchanges.clear();
                        this.save_aside();
                        this.open_aside(cx);
                    })
                    .child(icon(Icon::Trash, 13., muted))
                    .tooltip(tip("Clear side chat")),
                )
            })
            .child(self.chip("aside-close", cx, |this, cx| this.close_aside(cx)).child(icon(Icon::X, 13., muted)).tooltip(tip("Close (Esc)")));
        let grip = div()
            .id("aside-grip")
            .absolute()
            .top_0()
            .left_0()
            .map(|d| if column { d.h_full().w(px(5.)).cursor_col_resize() } else { d.w_full().h(px(5.)).cursor_row_resize() })
            .hover(|s| s.bg(self.faint("sash.hoverBorder", 0.6)))
            .when(self.aside.drag.is_some(), |d| {
                d.child(crate::hold_cursor(if column { gpui::CursorStyle::ResizeColumn } else { gpui::CursorStyle::ResizeRow }))
            })
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                this.aside.drag = Some((f32::from(if column { e.position.x } else { e.position.y }), this.aside.extent()));
                cx.stop_propagation();
            }));
        div()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .border_color(border)
            .bg(self.color(if column { "editor.background" } else { "editorWidget.background" }))
            // Keys of the panel's input; the chat's own handlers (send, interrupt) are further out.
            .on_action(cx.listener(|this, _: &Newline, _, cx| this.send_aside(cx)))
            .on_action(cx.listener(|this, _: &CollapseCursors, _, cx| this.close_aside(cx)))
            .on_action(cx.listener(|_, _: &Tab, _, _| {}))
            .child(header)
            .child(match self.aside.exchanges.is_empty() {
                true => self.render_aside_empty(cx).into_any_element(),
                false => self.aside.thread.clone().cached(gpui::StyleRefinement::default().flex_1().min_h_0()).into_any_element(),
            })
            .child(self.render_aside_input(window, cx))
            .child(grip)
    }

    fn render_aside_empty(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let muted = self.color("descriptionForeground");
        let starters = ["What are you doing right now?", "Summarize what changed so far"];
        div()
            .id("aside-empty")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(14.))
            .pt_1()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_size(self.fs(13.)).text_color(muted).child("Claude answers from this conversation while its work goes on. Nothing here is added to the chat."))
            // Questions about the work only make sense once there is some.
            .when(!self.entries.is_empty(), |d| {
                d.children(starters.into_iter().enumerate().map(|(i, q)| {
                    self.chip(("aside-starter", i), cx, move |this, cx| _ = this.ask_aside_about(None, q.into(), cx))
                        .self_start()
                        .max_w_full()
                        .border_1()
                        .border_color(self.faint("widget.border", 0.9))
                        .text_size(self.fs(12.5))
                        .child(q)
                }))
            })
    }

    fn render_aside_input(&self, window: &Window, cx: &Context<Self>) -> Div {
        let input = &self.aside.input;
        let muted = self.color("descriptionForeground");
        let (idle, ring) = (self.color("input.border"), self.tint("input.border", 0.65));
        let focused = super::attended(input.focus_handle(cx).is_focused(window), window.is_window_active());
        let lit = !input.read(cx).text().trim().is_empty();
        let lines = input.read(cx).row_count(cx).clamp(1, MAX_LINES);
        let p = self.palette();
        let send = div()
            .id("aside-send")
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(24.))
            .rounded_full()
            .bg(self.color("toolbar.activeBackground"))
            .when(lit, |d| d.cursor_pointer().active(|s| s.opacity(0.8)))
            .child(
                div().absolute().top_0().left_0().size_full().rounded_full().bg(button_gradient(p)).with_spring("aside-lit", SpringAnimation::new(anim::SPRING).to(lit), |d, p| d.opacity(p.0.clamp(0., 1.))),
            )
            .child(icon(Icon::ArrowUp, 13., if lit { rgba(p.on_accent) } else { muted }))
            .on_click(cx.listener(|this, _, _, cx| this.send_aside(cx)));
        // Only the range is looked at here: collecting the text of a long selection every frame is not free.
        let quoting = self.text_selection.filter(|(a, b)| a != b).map(|_| {
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .text_size(self.fs(12.))
                .text_color(muted)
                .child(div().w(px(2.)).h(px(12.)).rounded_full().bg(rgba(p.accent)))
                .child(div().flex_1().min_w_0().truncate().child("About the text selected in the chat"))
                .child(self.remove_badge("aside-unquote", cx, |this| this.text_selection = None))
        });
        div().flex_none().p(px(10.)).pt(px(6.)).child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .pl(px(11.))
                .pr(px(6.))
                .py(px(6.))
                .rounded(px(12.))
                .border_1()
                .bg(self.color("input.background"))
                .children(quoting)
                .child(
                    div().flex().items_end().gap_2().child(div().flex_1().min_w_0().my(px(2.)).h(px(self.line_height * lines as f32)).overflow_hidden().child(input.clone())).child(send),
                )
                .with_spring("aside-focus", SpringAnimation::new(anim::SPRING).to(focused), move |d, t| d.border_color(anim::mix(idle, ring, t.0))),
        )
    }

    fn render_aside_thread(&self, cx: &Context<Self>) -> AnyElement {
        div()
            .id("aside-thread")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.aside.scroll)
            .flex()
            .flex_col()
            .px(px(14.))
            .pb_2()
            .text_size(self.fs(13.))
            .children(self.aside.exchanges.iter().map(|e| self.render_exchange(e, cx)))
            .into_any_element()
    }

    fn render_exchange(&self, e: &Exchange, cx: &Context<Self>) -> Div {
        let muted = self.color("descriptionForeground");
        let accent = rgba(self.palette().accent);
        let fresh = !cx.reduce_motion() && e.changed.is_some_and(|t| t.elapsed() < FRESH);
        let rise = |part: &str, el: Div| match fresh {
            true => el
                .relative()
                .with_animation(SharedString::from(format!("aside-{part}-{}", e.id)), Animation::new(Duration::from_millis(260)).with_easing(anim::ease_out_cubic), |d, t| {
                    d.opacity(t).top(px(8. * (1. - t)))
                })
                .into_any_element(),
            false => el.into_any_element(),
        };
        let line = |text: &str, lines: usize| div().line_clamp(lines).child(text.to_string());
        let full = prompt(e.quote.as_deref(), &e.question);
        let long = full.len() > 280 || full.lines().count() > 5;
        let question = div()
            .id(("aside-question", e.id))
            .flex()
            .flex_col()
            .gap_1()
            .px(px(11.))
            .py(px(7.))
            .rounded(px(12.))
            .bg(self.tint("input.background", 0.09))
            .children(e.quote.as_deref().map(|q| div().flex().gap_2().text_size(self.fs(12.)).text_color(muted).child(div().flex_none().w(px(2.)).rounded_full().bg(accent)).child(line(q.trim(), 2).min_w_0())))
            // Pasted text must not push the answer off the screen; hovering shows all of it.
            .child(line(&e.question, 5))
            .when(long, |d| d.hoverable_tooltip(crate::workspace::long_tooltip(full.into(), platform::default_ui_font().into(), 8., &self.theme)));
        let spark = div().child(icon(Icon::Sparkle, 13., accent));
        let spark = match cx.reduce_motion() {
            true => spark.into_any_element(),
            false => spark.with_animation(("aside-spark", e.id), anim::looped(Duration::from_millis(1400)), |d, t| d.opacity(0.65 + 0.35 * (t * std::f32::consts::TAU).cos())).into_any_element(),
        };
        let answer = match &e.answer {
            None => rise("wait", div().flex().items_center().gap_2().py_1().text_color(muted).child(spark).child("Answering…")),
            Some(Ok((blocks, text))) => {
                let copy = self.copy_button(format!("aside-copy-{}", e.id).into(), "aside", text.clone(), cx);
                let text = text.clone();
                let add = self
                    .chip(("aside-add", e.id), cx, move |this, cx| {
                        this.insert_at_cursor(&format!("{}\n\n", quoted(&text)), cx);
                        this.refresh(cx);
                    })
                    .h(px(22.))
                    .text_size(self.fs(12.))
                    .opacity(0.)
                    .group_hover("aside", |s| s.opacity(1.))
                    .child(icon(Icon::Plus, 12., muted))
                    .child("Add to chat")
                    .tooltip(crate::workspace::tooltip("Quote this answer in your next message".into(), platform::default_ui_font().into(), &self.theme));
                rise("answer", div().child(self.render_markdown(&format!("aside-{}", e.id), blocks, cx)).child(div().flex().items_center().gap_1().ml(px(-4.)).mt_1().child(copy).child(add)))
            }
            Some(Err(error)) => {
                let (id, quote, question) = (e.id, e.quote.clone(), e.question.clone());
                let retry = self
                    .chip(("aside-retry", id), cx, move |this, cx| {
                        this.aside.exchanges.retain(|e| e.id != id);
                        this.ask_aside_about(quote.clone(), question.clone(), cx);
                    })
                    .self_start()
                    .ml(px(-7.))
                    .child(icon(Icon::Refresh, 12., muted))
                    .child("Try again");
                rise("answer", div().flex().flex_col().gap_1().child(div().text_color(self.color("errorForeground")).child(error.clone())).child(retry))
            }
        };
        div().group("aside").flex().flex_none().flex_col().gap_2().pt_1().pb_3().child(rise("ask", div().child(question))).child(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn question_needs_the_whole_command_name() {
        assert_eq!(question(" /btw what is this?\nand that "), Some("what is this?\nand that"));
        assert_eq!(question("/btw"), Some(""), "opens the panel");
        assert_eq!(question("/btwx y"), None);
        assert_eq!(question("btw what"), None, "a normal message");
    }

    #[test]
    fn quoted_text_comes_before_the_question() {
        assert_eq!(prompt(Some("fn a() {\n\n}\n"), "Why?"), "> fn a() {\n>\n> }\n\nWhy?");
        assert_eq!(prompt(None, "Why?"), "Why?");
    }

    #[test]
    fn the_panel_leaves_room_for_the_chat() {
        assert_eq!(fit(380., 280., 600.), 380.);
        assert_eq!(fit(100., 280., 600.), 280.);
        assert_eq!(fit(900., 280., 600.), 600.);
        assert_eq!(fit(340., 200., 120.), 120., "a tiny chat wins over the minimum");
    }

    #[test]
    fn threads_are_kept_per_session() {
        let dir = std::env::temp_dir().join(format!("tubruk-asides-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let saved = |session: &str, q: &str| Saved { session: session.into(), thread: vec![(None, q.into(), "a".into())] };
        for i in 0..KEPT {
            write(&dir, saved(&i.to_string(), "q")).unwrap();
        }
        // Asked again: now the most recent one, so the next new session pushes out "1".
        write(&dir, saved("0", "again")).unwrap();
        write(&dir, saved("new", "q")).unwrap();
        let all = read(&dir);
        assert_eq!(all.len(), KEPT);
        assert!(all.contains(&saved("0", "again")) && !all.iter().any(|s| s.session == "1"));
        write(&dir, Saved { session: "0".into(), thread: Vec::new() }).unwrap();
        assert!(!read(&dir).iter().any(|s| s.session == "0"), "cleared");
        std::fs::remove_dir_all(&dir).ok();
    }
}
