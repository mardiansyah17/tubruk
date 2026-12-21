//! Management page above the chat, mimicking the VS Code extension: account (sign in/out), permission rules,
//! hooks, and plugins. Data is read from the CLI session (control requests) or one-shot CLI commands;
//! changes are written through the CLI (`edit-permission-rules`, `edit-hook`, `plugin ...`) like the
//! extension, so the settings format and validation stay owned by Claude Code.

use super::*;

/// Where to store a rule/hook: the CLI `source` value, label, description.
const SCOPES: &[(&str, &str, &str)] = &[
    ("localSettings", "Local", "This project, only you (.claude/settings.local.json)"),
    ("projectSettings", "Project", "Shared with your team (.claude/settings.json)"),
    ("userSettings", "User", "All your projects (~/.claude/settings.json)"),
];

const BEHAVIORS: &[(&str, &str, &str)] = &[
    ("allow", "Allow", "Claude uses these without asking."),
    ("ask", "Ask", "Claude always asks before using these."),
    ("deny", "Deny", "Claude never uses these."),
];

/// Hook events that can be added and whether they use a matcher.
const HOOK_EVENTS: &[(&str, bool)] = &[
    ("PreToolUse", true),
    ("PostToolUse", true),
    ("PostToolUseFailure", true),
    ("PermissionRequest", true),
    ("UserPromptSubmit", false),
    ("Notification", true),
    ("Stop", false),
    ("SubagentStart", true),
    ("SubagentStop", true),
    ("PreCompact", true),
    ("SessionStart", true),
    ("SessionEnd", true),
];

/// Plugin page tabs.
const PLUGIN_TABS: &[&str] = &["Installed", "Discover", "Marketplaces"];
/// Plugins shown in the Discover tab (the rest via search).
const MAX_DISCOVER: usize = 50;

pub(super) enum Page {
    Account(Account),
    Permissions(Permissions),
    Hooks(Hooks),
    Plugins(Plugins),
}

impl Page {
    /// Waiting for the CLI, and the last error message.
    fn status(&mut self) -> (&mut bool, &mut Option<String>) {
        match self {
            Page::Account(p) => (&mut p.busy, &mut p.error),
            Page::Permissions(p) => (&mut p.busy, &mut p.error),
            Page::Hooks(p) => (&mut p.busy, &mut p.error),
            Page::Plugins(p) => (&mut p.busy, &mut p.error),
        }
    }

    /// Last raw data from the CLI (to wait for changes after saving).
    fn raw(&self) -> Option<Value> {
        match self {
            Page::Permissions(p) => p.raw.clone(),
            Page::Hooks(p) => p.raw.clone(),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Account {
    busy: bool,
    error: Option<String>,
    /// Sign-in page already opened in the browser (to open it again).
    url: Option<String>,
    /// Sign-in page that ends with a code to paste (browser on another device, or the
    /// browser window did not open).
    manual_url: Option<String>,
    /// Code input from that page.
    code: Option<Entity<EditorView>>,
    /// Code already sent, waiting for the CLI.
    submitted: bool,
}

pub(super) struct Permissions {
    /// `None` = still loading.
    raw: Option<Value>,
    rules: Vec<Rule>,
    /// Section (index into [`BEHAVIORS`]) currently adding a rule.
    adding: Option<usize>,
    scope: usize,
    input: Entity<EditorView>,
    busy: bool,
    error: Option<String>,
}

#[derive(Debug, PartialEq)]
struct Rule {
    rule: String,
    behavior: String,
    source: String,
    /// Stored in a settings file that can be edited from here.
    removable: bool,
    in_effect: bool,
}

pub(super) struct Hooks {
    raw: Option<Value>,
    hooks: Vec<Hook>,
    /// Event names and their summaries, from the CLI.
    summaries: Vec<(String, String)>,
    form: Option<HookForm>,
    busy: bool,
    error: Option<String>,
}

struct HookForm {
    event: String,
    scope: usize,
    /// Index of the hook being edited (`None` = new hook). Its storage location stays the same.
    editing: Option<usize>,
    matcher: Entity<EditorView>,
    command: Entity<EditorView>,
}

#[derive(Debug, PartialEq)]
struct Hook {
    event: String,
    matcher: String,
    source: String,
    source_label: String,
    text: String,
    /// `{event, matcher, hook}` for `edit-hook` (remove); `None` = can't be edited here
    /// (e.g. plugin hooks).
    target: Option<Value>,
}

pub(super) struct Plugins {
    tab: usize,
    /// `None` = still loading.
    plugins: Option<Vec<Plugin>>,
    marketplaces: Vec<Marketplace>,
    search: Entity<EditorView>,
    source: Entity<EditorView>,
    /// Row being changed (plugin id or marketplace name).
    working: Option<String>,
    busy: bool,
    error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Plugin {
    id: String,
    name: String,
    marketplace: String,
    description: String,
    version: Option<String>,
    /// Installation scope (`user`, `project`, `local`); `None` = not installed.
    scope: Option<String>,
    enabled: bool,
    installs: u64,
}

#[derive(Clone, Debug, PartialEq)]
struct Marketplace {
    name: String,
    source: String,
}

impl AgentView {
    fn new_input(&self, placeholder: &str, cx: &mut Context<Self>) -> Entity<EditorView> {
        let placeholder = placeholder.to_string();
        cx.new(|cx| {
            let mut v = EditorView::input(&self.settings, &self.theme, cx);
            v.set_placeholder(placeholder, cx);
            v
        })
    }

    pub(super) fn open_account(&mut self) {
        self.page = Some(Page::Account(Account::default()));
    }

    pub(super) fn open_permissions(&mut self, cx: &mut Context<Self>) {
        let input = self.new_input("Bash(npm test:*), Read(./secrets/**), WebFetch(domain:example.com)…", cx);
        self.page = Some(Page::Permissions(Permissions { raw: None, rules: Vec::new(), adding: None, scope: 0, input, busy: false, error: None }));
        self.load_page(None, cx);
    }

    pub(super) fn open_hooks(&mut self, cx: &mut Context<Self>) {
        self.page = Some(Page::Hooks(Hooks { raw: None, hooks: Vec::new(), summaries: Vec::new(), form: None, busy: false, error: None }));
        self.load_page(None, cx);
    }

    pub(super) fn open_plugins(&mut self, cx: &mut Context<Self>) {
        let search = self.new_input("Search plugins", cx);
        cx.observe(&search, |_, _, cx| cx.notify()).detach();
        let source = self.new_input("owner/repo, git URL, or local path", cx);
        self.page = Some(Page::Plugins(Plugins {
            tab: 0,
            plugins: None,
            marketplaces: Vec::new(),
            search,
            source,
            working: None,
            busy: false,
            error: None,
        }));
        self.load_page(None, cx);
    }

    /// Load the page data. `before` = data before saving: the CLI only reads the changed settings file
    /// a moment later, so it is re-read (for at most ~2.5 seconds) until the data changes.
    fn load_page(&mut self, before: Option<Value>, cx: &mut Context<Self>) {
        let subtype = match &self.page {
            Some(Page::Permissions(_)) => "list_permission_rules",
            Some(Page::Hooks(_)) => "get_hooks_listing",
            Some(Page::Plugins(_)) => return self.load_plugins(cx),
            _ => return,
        };
        if self.session.is_none() {
            self.start(cx);
        }
        cx.spawn(async move |this, cx| {
            for attempt in 0..10 {
                if before.is_some() {
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                }
                let Ok(Some(request)) = this.update(cx, |this, _| this.session.as_ref().map(|s| s.request(subtype, Value::Null))) else { return };
                let result = request.await;
                if attempt == 9 || !matches!((&result, &before), (Ok(v), Some(b)) if v == b) {
                    this.update(cx, |this, cx| {
                        this.apply_page_data(result, cx);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            }
        })
        .detach();
    }

    fn apply_page_data(&mut self, result: anyhow::Result<Value>, _cx: &mut Context<Self>) {
        let Some(page) = &mut self.page else { return };
        match (page, result) {
            (Page::Permissions(p), Ok(v)) => {
                p.rules = rules(&v["state"]);
                p.raw = Some(v);
                p.busy = false;
            }
            (Page::Hooks(h), Ok(v)) => {
                (h.hooks, h.summaries) = hooks(&v);
                h.raw = Some(v);
                h.busy = false;
            }
            (page, Err(e)) => {
                let (busy, error) = page.status();
                *busy = false;
                *error = Some(format!("Could not load this from Claude Code: {e}"));
                if let Page::Permissions(Permissions { raw, .. }) | Page::Hooks(Hooks { raw, .. }) = page {
                    raw.get_or_insert(Value::Null);
                }
            }
            _ => {}
        }
    }

    fn load_plugins(&mut self, cx: &mut Context<Self>) {
        let cwd = self.cwd.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let list = claude::cli::run(&["plugin", "list", "--available", "--json"], None, &cwd)?;
                    let markets = claude::cli::run(&["plugin", "marketplace", "list", "--json"], None, &cwd)?;
                    anyhow::Ok((plugins(&list, &cwd), marketplaces(&markets)))
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(Page::Plugins(p)) = &mut this.page {
                    p.busy = false;
                    p.working = None;
                    match result {
                        Ok((plugins, markets)) => {
                            p.plugins = Some(plugins);
                            p.marketplaces = markets;
                        }
                        Err(e) => {
                            p.plugins.get_or_insert_default();
                            p.error = Some(format!("Could not list plugins: {e}"));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Run `claude <args>` (with JSON on stdin if given) in the background; on success, the form
    /// is closed and the page reloaded. Changed plugins are also reloaded in this session.
    fn page_cli(&mut self, args: Vec<String>, stdin: Option<Value>, cx: &mut Context<Self>) {
        let Some(page) = &mut self.page else { return };
        let (busy, error) = page.status();
        if *busy {
            return;
        }
        (*busy, *error) = (true, None);
        let before = page.raw();
        let cwd = self.cwd.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let args: Vec<&str> = args.iter().map(String::as_str).collect();
                    claude::cli::run(&args, stdin.as_ref(), &cwd)
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(page) = &mut this.page else { return };
                match result {
                    Ok(_) => {
                        this.focus_next = Some(this.input.focus_handle(cx));
                        match page {
                            Page::Permissions(p) => p.adding = None,
                            Page::Hooks(h) => h.form = None,
                            Page::Plugins(p) => {
                                p.source.update(cx, |v, cx| v.set_text("", cx));
                                this.reload_plugins(cx);
                            }
                            Page::Account(_) => {}
                        }
                        this.load_page(before.or(Some(Value::Null)), cx);
                    }
                    Err(e) => {
                        let (busy, error) = page.status();
                        (*busy, *error) = (false, Some(e.to_string()));
                        if let Page::Plugins(p) = page {
                            p.working = None;
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// This session reloads plugins; slash commands of new plugins show up in the `/` menu right away.
    fn reload_plugins(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.session else { return };
        let request = session.request("reload_plugins", Value::Null);
        cx.spawn(async move |this, cx| {
            if let Ok(v) = request.await {
                this.update(cx, |this, _| this.commands = SlashCommand::list(&v)).ok();
            }
        })
        .detach();
    }

    /// The CLI is restarted (new account, the same session continues).
    fn restart(&mut self, cx: &mut Context<Self>) {
        self.session = None;
        self.busy = false;
        self.status = None;
        self.start(cx);
    }

    /// Sign in through the CLI session like the extension: the CLI gives an OAuth URL, the browser is opened, then
    /// we wait until it finishes. `claudeai` = Claude subscription, `false` = Anthropic Console.
    fn sign_in(&mut self, claudeai: bool, cx: &mut Context<Self>) {
        if self.session.is_none() {
            self.start(cx);
        }
        let Some(session) = &self.session else { return };
        let auth = session.request("claude_authenticate", json!({"loginWithClaudeAi": claudeai}));
        if let Some(Page::Account(a)) = &mut self.page {
            (a.busy, a.error) = (true, None);
        }
        cx.spawn(async move |this, cx| {
            let outcome = async {
                let urls = auth.await?;
                let manual_url = urls["manualUrl"].as_str().map(str::to_string);
                let url = urls["automaticUrl"].as_str().map(str::to_string).or(manual_url.clone()).unwrap_or_default();
                let wait = this.update(cx, |this, cx| {
                    cx.open_url(&url);
                    let code = manual_url.is_some().then(|| this.new_input("Authorization code", cx));
                    if let Some(Page::Account(a)) = &mut this.page {
                        (a.url, a.manual_url, a.code) = (Some(url.clone()), manual_url, code);
                    }
                    cx.notify();
                    this.session.as_ref().map(|s| s.request("claude_oauth_wait_for_completion", Value::Null))
                })?;
                wait.ok_or_else(|| anyhow::anyhow!("Claude Code has stopped"))?.await
            }
            .await;
            this.update(cx, |this, cx| {
                match outcome {
                    Ok(_) => {
                        this.close_overlay();
                        this.restart(cx);
                    }
                    Err(e) => {
                        if let Some(Page::Account(a)) = &mut this.page {
                            (a.busy, a.error) = (false, Some(format!("Sign-in did not finish: {e}")));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Send the code from the manual sign-in page; the sign-in awaited by [`Self::sign_in`] finishes
    /// as soon as the CLI accepts it.
    fn submit_code(&mut self, cx: &mut Context<Self>) {
        let Some(Page::Account(a)) = &mut self.page else { return };
        let Some((code, state)) = a.code.as_ref().and_then(|input| split_code(&input.read(cx).text())) else { return };
        let Some(session) = &self.session else { return };
        if a.submitted {
            return;
        }
        (a.submitted, a.error) = (true, None);
        let request = session.request("claude_oauth_callback", json!({"authorizationCode": code, "state": state}));
        cx.spawn(async move |this, cx| {
            if let Err(e) = request.await {
                this.update(cx, |this, cx| {
                    if let Some(Page::Account(a)) = &mut this.page {
                        (a.submitted, a.error) = (false, Some(format!("The code was not accepted: {e}")));
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    /// `claude auth logout` in the background (like the extension), then the CLI is restarted without an account.
    pub(super) fn sign_out(&mut self, cx: &mut Context<Self>) {
        let cwd = self.cwd.clone();
        self.page = Some(Page::Account(Account { busy: true, ..Default::default() }));
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { claude::cli::run(&["auth", "logout"], None, &cwd) }).await;
            this.update(cx, |this, cx| {
                let error = result.err().map(|e| format!("Could not sign out: {e}"));
                if error.is_none() {
                    this.account = None;
                    this.usage = Usage::default();
                    this.restart(cx);
                }
                this.page = Some(Page::Account(Account { error, ..Default::default() }));
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Enter: save the input that is open.
    pub(super) fn page_enter(&mut self, cx: &mut Context<Self>) {
        match &self.page {
            Some(Page::Permissions(p)) if p.adding.is_some() => self.submit_rule(cx),
            Some(Page::Hooks(h)) if h.form.is_some() => self.submit_hook(cx),
            Some(Page::Plugins(p)) if p.tab == 2 => self.add_marketplace(cx),
            Some(Page::Account(a)) if a.code.is_some() => self.submit_code(cx),
            _ => {}
        }
    }

    /// Esc: close the open input, or the page. `false` if there is no page.
    pub(super) fn page_back(&mut self, cx: &mut Context<Self>) -> bool {
        match &mut self.page {
            Some(Page::Permissions(p)) if p.adding.is_some() => p.adding = None,
            Some(Page::Hooks(h)) if h.form.is_some() => h.form = None,
            Some(_) => {
                self.close_overlay();
            }
            None => return false,
        }
        self.refocus(cx);
        true
    }

    /// The focused input disappears with its form: focus returns to the composer so keys (Esc)
    /// still reach this view.
    fn refocus(&mut self, cx: &mut Context<Self>) {
        self.focus_next = Some(self.input.focus_handle(cx));
    }

    fn submit_rule(&mut self, cx: &mut Context<Self>) {
        let Some(Page::Permissions(p)) = &self.page else { return };
        let (Some(behavior), rule) = (p.adding, p.input.read(cx).text().trim().to_string()) else { return };
        if rule.is_empty() {
            return;
        }
        let op = json!({"op": "add", "rules": [rule], "behavior": BEHAVIORS[behavior].0, "destination": SCOPES[p.scope].0});
        self.page_cli(vec!["edit-permission-rules".into(), "--json".into()], Some(op), cx);
    }

    fn remove_rule(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(Page::Permissions(p)) = &self.page else { return };
        let Some(r) = p.rules.get(index) else { return };
        let op = json!({"op": "remove", "rule": r.rule, "behavior": r.behavior, "source": r.source});
        self.page_cli(vec!["edit-permission-rules".into(), "--json".into()], Some(op), cx);
    }

    fn submit_hook(&mut self, cx: &mut Context<Self>) {
        let Some(Page::Hooks(h @ Hooks { form: Some(f), .. })) = &self.page else { return };
        let command = f.command.read(cx).text().trim().to_string();
        if command.is_empty() {
            return;
        }
        let matcher = if uses_matcher(&f.event) { f.matcher.read(cx).text().trim().to_string() } else { String::new() };
        let op = match f.editing.and_then(|i| h.hooks.get(i)) {
            Some(hook) => hook_replace(hook, &f.event, &matcher, &command),
            None => Some(hook_add(SCOPES[f.scope].0, &f.event, &matcher, &command)),
        };
        if let Some(op) = op {
            self.page_cli(vec!["edit-hook".into(), "--json".into()], Some(op), cx);
        }
    }

    fn remove_hook(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(Page::Hooks(h)) = &self.page else { return };
        let Some(op) = h.hooks.get(index).and_then(hook_remove) else { return };
        self.page_cli(vec!["edit-hook".into(), "--json".into()], Some(op), cx);
    }

    /// New hook form, or a form filled with hook `editing` (index in the list) for editing.
    fn open_hook_form(&mut self, editing: Option<usize>, cx: &mut Context<Self>) {
        let Some(Page::Hooks(h)) = &self.page else { return };
        let hook = editing.and_then(|i| h.hooks.get(i));
        let (event, matcher_text, command_text) = match hook {
            Some(hook) => (hook.event.clone(), hook.matcher.clone(), hook_command(hook).unwrap_or_default().to_string()),
            None => (HOOK_EVENTS[0].0.to_string(), String::new(), String::new()),
        };
        let matcher = self.new_input("Tool name or pattern, e.g. Bash or Edit|Write (empty = all)", cx);
        let command = self.new_input("Shell command, e.g. npx prettier --write \"$FILE\"", cx);
        // Not `set_text`: that selects all content, and the selection stays drawn even when unfocused.
        matcher.update(cx, |v, _| v.editor = editor::Editor::from_text(&matcher_text));
        command.update(cx, |v, _| v.editor = editor::Editor::from_text(&command_text));
        self.focus_next = Some(command.focus_handle(cx));
        if let Some(Page::Hooks(h)) = &mut self.page {
            h.form = Some(HookForm { event, scope: 0, editing, matcher, command });
        }
    }

    /// `claude plugin <args> --json` for plugin `id` (that row is marked as working).
    fn plugin_cli(&mut self, id: &str, args: &[&str], cx: &mut Context<Self>) {
        let Some(Page::Plugins(p)) = &mut self.page else { return };
        if p.busy {
            return;
        }
        p.working = Some(id.to_string());
        let args = ["plugin"].iter().chain(args).map(|a| a.to_string()).collect();
        self.page_cli(args, None, cx);
    }

    fn add_marketplace(&mut self, cx: &mut Context<Self>) {
        let Some(Page::Plugins(p)) = &self.page else { return };
        let source = p.source.read(cx).text().trim().to_string();
        if !source.is_empty() {
            self.plugin_cli(&source.clone(), &["marketplace", "add", &source], cx);
        }
    }

    // ---------- render ----------

    pub(super) fn render_page(&self, page: &Page, exit: Option<f32>, cx: &Context<Self>) -> Div {
        let (title, body, error) = match page {
            Page::Account(a) => ("Account", self.render_account(a, cx), &a.error),
            Page::Permissions(p) => ("Permission rules", self.render_permissions(p, cx), &p.error),
            Page::Hooks(h) => ("Hooks", self.render_hooks(h, cx), &h.error),
            Page::Plugins(p) => ("Plugins", self.render_plugins(p, cx), &p.error),
        };
        let content = div()
            .flex()
            .flex_col()
            .min_h_0()
            .gap_2()
            .children(error.clone().map(|e| div().text_color(self.color("errorForeground")).child(e)))
            .child(div().id("page-body").flex().flex_col().min_h_0().overflow_y_scroll().child(body));
        self.overlay(title.into(), content, exit, cx)
    }

    /// Button on the management page; doesn't move focus to the composer (page inputs stay active).
    fn page_button(&self, id: impl Into<gpui::ElementId>, label: &'static str, primary: bool, cx: &Context<Self>, on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> Stateful<Div> {
        let (bg, fg, hover, border) = self.button_colors(primary);
        div()
            .id(id)
            .flex_none()
            .px(px(12.))
            .py(px(5.))
            .rounded(px(8.))
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .bg(bg)
            .text_color(fg)
            .text_size(self.fs(12.5))
            .font_weight(FontWeight::MEDIUM)
            .hover(move |s| s.bg(hover))
            .active(|s| s.opacity(0.85))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                on_click(this, cx);
                cx.notify();
            }))
    }

    /// Pill-style choice (scope, event, tab); `selected` is highlighted.
    fn pill(&self, id: impl Into<gpui::ElementId>, label: impl Into<SharedString>, selected: bool, cx: &Context<Self>, on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static) -> Stateful<Div> {
        let (bg, fg, border) = match selected {
            true => (self.tint("toolbar.activeBackground", 0.22), self.color("foreground"), self.tint("widget.border", 0.8)),
            false => (self.faint("toolbar.activeBackground", 0.7), self.color("descriptionForeground"), gpui::transparent_black().into()),
        };
        let hover = self.color("toolbar.hoverBackground");
        div()
            .id(id)
            .flex_none()
            .px(px(10.))
            .py(px(3.))
            .rounded_full()
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .bg(bg)
            .text_color(fg)
            .text_size(self.fs(12.))
            .when(!selected, |d| d.hover(move |s| s.bg(hover)))
            .child(label.into())
            .on_click(cx.listener(move |this, _, _, cx| {
                on_click(this, cx);
                cx.notify();
            }))
    }

    /// Single-line input box.
    fn field(&self, input: &Entity<EditorView>) -> Div {
        div()
            .px(px(10.))
            .py(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_color(self.tint("input.border", 0.6))
            .bg(self.color("input.background"))
            .child(div().h(px(self.line_height)).overflow_hidden().child(input.clone()))
    }

    fn muted_line(&self, text: impl Into<SharedString>) -> Div {
        div().text_size(self.fs(12.)).text_color(self.color("descriptionForeground")).child(text.into())
    }

    fn render_account(&self, a: &Account, cx: &Context<Self>) -> Div {
        let mut body = div().flex().flex_col().gap_2();
        if let Some(account) = &self.account {
            body = body.child(div().child(format!("Signed in as {account}")));
        }
        if a.busy {
            let manual = a.manual_url.clone().zip(a.code.clone()).map(|(url, input)| {
                let focus = input.focus_handle(cx);
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .pt_3()
                    .child(self.muted_line("Signing in on another device, or no browser window opened? Open the page that shows a code, then paste the code here:"))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(self.page_button("account-manual-open", "Open code page", false, cx, {
                                let url = url.clone();
                                move |this, cx| {
                                    cx.open_url(&url);
                                    this.focus_next = Some(focus.clone());
                                }
                            }))
                            .child(self.page_button("account-manual-copy", "Copy link", false, cx, move |_, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()))
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().child(self.field(&input)))
                            .child(self.page_button("account-code-submit", if a.submitted { "Checking…" } else { "Submit" }, true, cx, |this, cx| this.submit_code(cx))),
                    )
            });
            return body
                .child(self.muted_line(match a.url {
                    Some(_) => "Finish signing in in the browser window that opened. This page closes by itself when you're done.",
                    None => "Working…",
                }))
                .children(a.url.clone().map(|url| {
                    div().flex().gap_2().pt_1().child(self.page_button("account-reopen", "Open the sign-in page again", false, cx, move |_, cx| cx.open_url(&url)))
                }))
                .children(manual);
        }
        let choice = |id: &'static str, glyph: Icon, title: &str, detail: &str, claudeai: bool| {
            self.menu_row(id.into(), false, Some(glyph), (title.into(), detail.into()), cx, move |this, cx| this.sign_in(claudeai, cx))
                .py(px(8.))
                .border_1()
                .border_color(self.faint("widget.border", 0.8))
        };
        body.child(div().pt_1().child(if self.account.is_some() { "Sign in with another account:" } else { "Sign in to use Claude Code:" }))
            .child(choice("signin-claudeai", Icon::ClaudeLogo, "Claude subscription", "Pro, Max, Team, or Enterprise plan", true))
            .child(choice("signin-console", Icon::Terminal, "Anthropic Console", "API usage billing", false))
            .when(self.account.is_some(), |d| {
                d.child(div().flex().pt_2().child(self.page_button("account-signout", "Sign out", false, cx, |this, cx| this.sign_out(cx))))
            })
    }

    fn render_permissions(&self, p: &Permissions, cx: &Context<Self>) -> Div {
        if p.raw.is_none() {
            return div().child(self.muted_line("Loading permission rules…"));
        }
        let border = self.faint("widget.border", 0.8);
        let row_hover = self.faint("list.hoverBackground", 0.7);
        let sections = BEHAVIORS.iter().enumerate().map(|(bi, (behavior, label, detail))| {
            let rows: Vec<(usize, &Rule)> = p.rules.iter().enumerate().filter(|(_, r)| r.behavior == *behavior).collect();
            let header = div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(*label))
                .child(
                    div()
                        .px(px(7.))
                        .rounded_full()
                        .bg(self.faint("toolbar.activeBackground", 0.9))
                        .text_size(self.fs(11.5))
                        .text_color(self.color("descriptionForeground"))
                        .child(rows.len().to_string()),
                )
                .child(div().flex_1())
                .when(p.adding != Some(bi), |d| {
                    d.child(self.page_button(SharedString::from(format!("add-rule-{behavior}")), "Add rule", false, cx, move |this, cx| {
                        if let Some(Page::Permissions(p)) = &mut this.page {
                            p.adding = Some(bi);
                            p.input.update(cx, |v, cx| v.set_text("", cx));
                            this.focus_next = Some(p.input.focus_handle(cx));
                        }
                    }))
                });
            let form = (p.adding == Some(bi)).then(|| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(border)
                    .bg(self.color("editor.background"))
                    .child(self.field(&p.input))
                    .child(self.scope_picker("rule", p.scope, cx, |this, i| {
                        if let Some(Page::Permissions(p)) = &mut this.page {
                            p.scope = i;
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(self.page_button("rule-save", if p.busy { "Adding…" } else { "Add rule" }, true, cx, |this, cx| this.submit_rule(cx)))
                            .child(self.page_button("rule-cancel", "Cancel", false, cx, |this, cx| {
                                this.page_back(cx);
                            })),
                    )
            });
            let list = rows.into_iter().map(|(i, r)| {
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .py(px(6.))
                    .rounded(px(8.))
                    .hover(|s| s.bg(row_hover))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().truncate().font_family(self.mono.clone()).text_size(self.code_fs(12.5)).when(!r.in_effect, |d| d.line_through()).child(r.rule.clone()))
                            .child(self.muted_line(match r.in_effect {
                                true => source_label(&r.source).to_string(),
                                false => format!("{} · not in effect", source_label(&r.source)),
                            })),
                    )
                    .when(r.removable && !p.busy, |d| {
                        d.child(self.page_button(SharedString::from(format!("rule-remove-{i}")), "Remove", false, cx, move |this, cx| this.remove_rule(i, cx)))
                    })
            });
            div().flex().flex_col().gap_1().pt_3().child(header).child(self.muted_line(*detail)).children(form).children(list)
        });
        div().flex().flex_col().children(sections)
    }

    /// Storage scope pills with the selected scope's description below.
    fn scope_picker(&self, prefix: &'static str, selected: usize, cx: &Context<Self>, set: impl Fn(&mut Self, usize) + Clone + 'static) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div().flex().items_center().gap_1().child(self.muted_line("Save in")).children(SCOPES.iter().enumerate().map(|(i, (_, label, _))| {
                    let set = set.clone();
                    self.pill(SharedString::from(format!("{prefix}-scope-{i}")), *label, i == selected, cx, move |this, _| set(this, i))
                })),
            )
            .child(self.muted_line(SCOPES[selected].2))
    }

    fn render_hooks(&self, h: &Hooks, cx: &Context<Self>) -> Div {
        if h.raw.is_none() {
            return div().child(self.muted_line("Loading hooks…"));
        }
        let border = self.faint("widget.border", 0.8);
        let row_hover = self.faint("list.hoverBackground", 0.7);
        let top = match &h.form {
            None => div()
                .flex()
                .items_center()
                .child(div().flex_1().child(self.muted_line("Hooks run shell commands when Claude Code events happen.")))
                .child(self.page_button("hook-add", "Add hook", true, cx, |this, cx| this.open_hook_form(None, cx))),
            Some(f) => {
                let edited = f.editing.and_then(|i| h.hooks.get(i));
                // The edited hook's event can still be selected even if it isn't in the general list.
                let mut events: Vec<&str> = HOOK_EVENTS.iter().map(|e| e.0).collect();
                if !events.contains(&f.event.as_str()) {
                    events.push(&f.event);
                }
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(border)
                    .bg(self.color("editor.background"))
                    .child(div().font_weight(FontWeight::BOLD).child(if edited.is_some() { "Edit hook" } else { "Add hook" }))
                    .child(div().flex().flex_wrap().gap_1().children(events.into_iter().map(|name| {
                        let event = name.to_string();
                        self.pill(SharedString::from(format!("hook-event-{name}")), event.clone(), name == f.event, cx, move |this, _| {
                            if let Some(Page::Hooks(Hooks { form: Some(f), .. })) = &mut this.page {
                                f.event = event.clone();
                            }
                        })
                    })))
                    .when(uses_matcher(&f.event), |d| d.child(self.muted_line("Matcher")).child(self.field(&f.matcher)))
                    .child(self.muted_line("Command"))
                    .child(self.field(&f.command))
                    .child(match edited {
                        Some(hook) => self.muted_line(format!("Saved in {}", hook.source_label)),
                        None => self.scope_picker("hook", f.scope, cx, |this, i| {
                            if let Some(Page::Hooks(Hooks { form: Some(f), .. })) = &mut this.page {
                                f.scope = i;
                            }
                        }),
                    })
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(self.page_button("hook-save", match (h.busy, edited.is_some()) {
                                (true, _) => "Saving…",
                                (false, true) => "Save hook",
                                (false, false) => "Add hook",
                            }, true, cx, |this, cx| this.submit_hook(cx)))
                            .child(self.page_button("hook-cancel", "Cancel", false, cx, |this, cx| {
                                this.page_back(cx);
                            })),
                    )
            }
        };
        let mut events: Vec<&str> = Vec::new();
        for hook in &h.hooks {
            if !events.contains(&hook.event.as_str()) {
                events.push(&hook.event);
            }
        }
        let groups = events.into_iter().map(|event| {
            let summary = h.summaries.iter().find(|(name, _)| name == event).map(|(_, s)| s.clone()).unwrap_or_default();
            let rows = h.hooks.iter().enumerate().filter(|(_, hook)| hook.event == event).map(|(i, hook)| {
                let detail = match hook.matcher.as_str() {
                    "" => hook.source_label.clone(),
                    m => format!("Matcher: {m} · {}", hook.source_label),
                };
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .py(px(6.))
                    .rounded(px(8.))
                    .hover(|s| s.bg(row_hover))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().truncate().font_family(self.mono.clone()).text_size(self.code_fs(12.5)).child(hook.text.clone()))
                            .child(self.muted_line(detail)),
                    )
                    .when(hook_command(hook).is_some() && !h.busy, |d| {
                        d.child(self.page_button(SharedString::from(format!("hook-edit-{i}")), "Edit", false, cx, move |this, cx| this.open_hook_form(Some(i), cx)))
                    })
                    .when(hook.target.is_some() && !h.busy, |d| {
                        d.child(self.page_button(SharedString::from(format!("hook-remove-{i}")), "Remove", false, cx, move |this, cx| this.remove_hook(i, cx)))
                    })
            });
            div()
                .flex()
                .flex_col()
                .pt_3()
                .child(div().flex().gap_2().items_baseline().child(div().font_weight(FontWeight::BOLD).child(event.to_string())).child(self.muted_line(summary)))
                .children(rows)
        });
        div()
            .flex()
            .flex_col()
            .child(top)
            .when(h.hooks.is_empty(), |d| d.child(div().pt_3().child(self.muted_line("No hooks configured."))))
            .children(groups)
    }

    fn render_plugins(&self, p: &Plugins, cx: &Context<Self>) -> Div {
        let row_hover = self.faint("list.hoverBackground", 0.7);
        let installed: Vec<&Plugin> = p.plugins.iter().flatten().filter(|x| x.scope.is_some()).collect();
        let counts = [Some(installed.len()), None, Some(p.marketplaces.len())];
        // Segmented control: the selected tab shows as a raised card inside the rail.
        let (rail, raised, muted, fg) = (self.faint("toolbar.activeBackground", 0.8), self.color("editorWidget.background"), self.color("descriptionForeground"), self.color("foreground"));
        let tabs = div().flex().p(px(3.)).mb_3().rounded(px(10.)).bg(rail).children(PLUGIN_TABS.iter().enumerate().map(|(i, label)| {
            let label = match counts[i] {
                Some(n) if p.plugins.is_some() => format!("{label} ({n})"),
                _ => label.to_string(),
            };
            let selected = i == p.tab;
            div()
                .id(SharedString::from(format!("plugin-tab-{i}")))
                .flex_1()
                .flex()
                .justify_center()
                .py(px(5.))
                .rounded(px(7.))
                .cursor_pointer()
                .text_size(self.fs(12.5))
                .text_color(if selected { fg } else { muted })
                .when(selected, |d| d.bg(raised).shadow_sm().font_weight(FontWeight::MEDIUM))
                .when(!selected, |d| d.hover(|s| s.text_color(fg)))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(Page::Plugins(p)) = &mut this.page {
                    p.tab = i;
                    this.focus_next = match i {
                        1 => Some(p.search.focus_handle(cx)),
                        2 => Some(p.source.focus_handle(cx)),
                        _ => None,
                    };
                }
                cx.notify();
            }))
        }));
        if p.plugins.is_none() {
            return div().flex().flex_col().child(tabs).child(self.muted_line("Loading plugins…"));
        }
        let row = |key: String, title: String, detail: String, description: Option<String>| {
            let working = p.working.as_deref() == Some(key.as_str());
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_2()
                .py(px(8.))
                .rounded(px(8.))
                .hover(|s| s.bg(row_hover))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().flex().gap_2().items_baseline().child(div().flex_none().font_weight(FontWeight::BOLD).child(title)).child(div().min_w_0().truncate().child(self.muted_line(detail))))
                        .children(description.filter(|d| !d.is_empty()).map(|d| div().text_size(self.fs(12.5)).line_clamp(2).child(d)))
                        .when(working, |d| d.child(self.muted_line("Working…"))),
                )
        };
        let body: Vec<Div> = match p.tab {
            0 => installed
                .iter()
                .map(|x| {
                    let (id, scope) = (x.id.clone(), x.scope.clone().unwrap_or_default());
                    let detail = format!("{} · {} · {}", x.marketplace, x.version.as_deref().unwrap_or("unknown version"), scope);
                    let key = format!("{id}:{scope}");
                    let toggle = {
                        let (id, scope, enabled) = (id.clone(), scope.clone(), x.enabled);
                        let key = key.clone();
                        self.page_button(SharedString::from(format!("plugin-toggle-{key}")), if enabled { "Disable" } else { "Enable" }, false, cx, move |this, cx| {
                            let verb = if enabled { "disable" } else { "enable" };
                            this.plugin_cli(&key, &[verb, &id, "--scope", &scope, "--json"], cx)
                        })
                    };
                    let remove = {
                        let key = key.clone();
                        self.page_button(SharedString::from(format!("plugin-remove-{key}")), "Uninstall", false, cx, move |this, cx| {
                            this.plugin_cli(&key, &["uninstall", &id, "--scope", &scope, "--json"], cx)
                        })
                    };
                    let title = match x.enabled {
                        true => x.name.clone(),
                        false => format!("{} (disabled)", x.name),
                    };
                    row(key, title, detail, Some(x.description.clone())).when(!p.busy, |d| d.child(toggle).child(remove))
                })
                .collect(),
            1 => {
                let query = p.search.read(cx).text();
                discover(p.plugins.as_deref().unwrap_or_default(), query.trim())
                    .into_iter()
                    .map(|x| {
                        let id = x.id.clone();
                        let detail = format!("{} · {} installs", x.marketplace, x.installs);
                        let install = self.page_button(SharedString::from(format!("plugin-install-{id}")), "Install", true, cx, {
                            let id = id.clone();
                            move |this, cx| this.plugin_cli(&id, &["install", &id, "--scope", "user", "--json"], cx)
                        });
                        row(id, x.name.clone(), detail, Some(x.description.clone())).when(!p.busy, |d| d.child(install))
                    })
                    .collect()
            }
            _ => p
                .marketplaces
                .iter()
                .map(|m| {
                    let name = m.name.clone();
                    let update = self.page_button(SharedString::from(format!("market-update-{name}")), "Update", false, cx, {
                        let name = name.clone();
                        move |this, cx| this.plugin_cli(&name, &["marketplace", "update", &name], cx)
                    });
                    let remove = self.page_button(SharedString::from(format!("market-remove-{name}")), "Remove", false, cx, {
                        let name = name.clone();
                        move |this, cx| this.plugin_cli(&name, &["marketplace", "remove", &name], cx)
                    });
                    row(name, m.name.clone(), m.source.clone(), None).when(!p.busy, |d| d.child(update).child(remove))
                })
                .collect(),
        };
        let header = match p.tab {
            1 => Some(div().flex().flex_col().gap_1().child(self.field(&p.search)).child(self.muted_line("Installs to your user settings (all projects)."))),
            2 => Some(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(self.field(&p.source)))
                    .child(self.page_button("market-add", "Add marketplace", true, cx, |this, cx| this.add_marketplace(cx))),
            ),
            _ => None,
        };
        let empty = body.is_empty().then(|| {
            self.muted_line(match p.tab {
                0 => "No plugins installed.",
                1 => "No plugins match.",
                _ => "No marketplaces added.",
            })
        });
        div().flex().flex_col().child(tabs).children(header).children(empty).children(body)
    }
}

/// Code from the manual sign-in page (`code#state`) becomes `(code, state)`, like the extension.
fn split_code(text: &str) -> Option<(String, String)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (code, state) = text.split_once('#').unwrap_or((text, ""));
    Some((code.to_string(), state.to_string()))
}

/// Label for where a rule comes from, like in the extension.
fn source_label(source: &str) -> &str {
    match source {
        "userSettings" => "User settings",
        "projectSettings" => "Project settings (shared)",
        "localSettings" => "Project settings (local)",
        "policySettings" => "Managed by your organization",
        "flagSettings" => "Settings given at startup",
        "cliArg" => "Startup options",
        "session" => "This session only",
        other => other,
    }
}

/// Rules from the `list_permission_rules` response (`state`).
fn rules(state: &Value) -> Vec<Rule> {
    state["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            Some(Rule {
                rule: r["rule"].as_str()?.to_string(),
                behavior: r["behavior"].as_str()?.to_string(),
                source: r["source"].as_str().unwrap_or_default().to_string(),
                removable: r["editability"] == "persistent" && r["notInEffect"] != true,
                in_effect: r["notInEffect"] != true,
            })
        })
        .collect()
}

/// Hooks and event summaries from the `get_hooks_listing` response.
fn hooks(listing: &Value) -> (Vec<Hook>, Vec<(String, String)>) {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let hooks = listing["hooks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| {
            let source_label = match h["pluginName"].as_str() {
                Some(plugin) => format!("Plugin {plugin}"),
                None => text(&h["sourceLabel"]),
            };
            Hook {
                event: text(&h["event"]),
                matcher: text(&h["matcher"]),
                source: text(&h["source"]),
                source_label,
                text: h["commandText"].as_str().or(h["displayText"].as_str()).unwrap_or_default().to_string(),
                target: h["editable"].is_object().then(|| {
                    json!({"event": h["event"], "matcher": h["editable"]["matcher"], "hook": h["editable"]["config"]})
                }),
            }
        })
        .collect();
    let summaries = listing["events"].as_array().into_iter().flatten().map(|e| (text(&e["name"]), text(&e["summary"]))).collect();
    (hooks, summaries)
}

/// `claude edit-hook` input for a new command hook.
fn hook_add(source: &str, event: &str, matcher: &str, command: &str) -> Value {
    json!({"op": "add", "source": source, "event": event, "matcher": matcher, "hook": {"type": "command", "command": command}})
}

/// Whether event `event` uses a matcher; events outside the list are assumed to (the CLI validates).
fn uses_matcher(event: &str) -> bool {
    HOOK_EVENTS.iter().find(|e| e.0 == event).is_none_or(|e| e.1)
}

/// Command of a `command`-type hook that can be edited from here.
fn hook_command(hook: &Hook) -> Option<&str> {
    let config = &hook.target.as_ref()?["hook"];
    (config["type"] == "command").then(|| config["command"].as_str()).flatten()
}

/// `claude edit-hook` input to replace `hook` (event, matcher, new command) in its storage
/// location; other config content (e.g. `timeout`) is kept.
fn hook_replace(hook: &Hook, event: &str, matcher: &str, command: &str) -> Option<Value> {
    hook_command(hook)?;
    let target = hook.target.clone()?;
    let mut config = target["hook"].clone();
    config["command"] = command.into();
    Some(json!({"op": "replace", "source": hook.source, "event": event, "matcher": matcher, "hook": config, "target": target}))
}

/// `claude edit-hook` input to remove `hook` (only editable ones).
fn hook_remove(hook: &Hook) -> Option<Value> {
    Some(json!({"op": "remove", "source": hook.source, "event": hook.event, "target": hook.target.clone()?}))
}

/// Installed plugins (in this project or user scope) then the ones available in marketplaces, from
/// `claude plugin list --available --json`.
fn plugins(list: &Value, cwd: &Path) -> Vec<Plugin> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let available = list["available"].as_array().map(Vec::as_slice).unwrap_or_default();
    // Description of installed plugins: the marketplace catalog, the manifest in its install folder, or
    // the `summary` of CLI built-in plugins.
    let description = |id: &str, p: &Value| {
        let manifest = || {
            let path = Path::new(p["installPath"].as_str()?).join(".claude-plugin").join("plugin.json");
            let json: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
            json["description"].as_str().map(str::to_string)
        };
        available
            .iter()
            .find(|a| a["pluginId"] == id)
            .map(|a| text(&a["description"]))
            .filter(|d| !d.is_empty())
            .or_else(manifest)
            .unwrap_or_else(|| text(&p["summary"]))
    };
    // ponytail: paths are compared case-insensitively (Windows); on other OSes two folders
    // differing only in case are treated as the same.
    let norm = |p: &str| p.replace('\\', "/").trim_end_matches('/').to_lowercase();
    let here = norm(&cwd.to_string_lossy());
    let installed = list["installed"].as_array().into_iter().flatten().filter(|p| p["projectPath"].as_str().is_none_or(|path| norm(path) == here)).map(|p| {
        let id = text(&p["id"]);
        let (name, marketplace) = id.split_once('@').map_or((id.clone(), String::new()), |(n, m)| (n.to_string(), m.to_string()));
        Plugin {
            description: description(&id, p),
            name: p["displayName"].as_str().map_or(name, str::to_string),
            id,
            marketplace,
            version: p["version"].as_str().filter(|v| *v != "unknown").map(str::to_string),
            scope: Some(text(&p["scope"])),
            enabled: p["enabled"] != false,
            installs: 0,
        }
    });
    let mut out: Vec<Plugin> = installed.collect();
    let more: Vec<Plugin> = available
        .iter()
        .filter(|a| !out.iter().any(|p| a["pluginId"] == p.id.as_str()))
        .map(|a| Plugin {
            id: text(&a["pluginId"]),
            name: text(&a["name"]),
            marketplace: text(&a["marketplaceName"]),
            description: text(&a["description"]),
            version: None,
            scope: None,
            enabled: false,
            installs: a["installCount"].as_u64().unwrap_or(0),
        })
        .collect();
    out.extend(more);
    out
}

fn marketplaces(list: &Value) -> Vec<Marketplace> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let source = m["repo"].as_str().or(m["url"].as_str()).or(m["path"].as_str()).or(m["installLocation"].as_str()).unwrap_or_default();
            Some(Marketplace { name: m["name"].as_str()?.to_string(), source: source.to_string() })
        })
        .collect()
}

/// Plugins not yet installed that match `query` (name or description), most
/// installed first.
fn discover<'a>(plugins: &'a [Plugin], query: &str) -> Vec<&'a Plugin> {
    let query = query.to_lowercase();
    let mut found: Vec<&Plugin> = plugins
        .iter()
        .filter(|p| p.scope.is_none() && (p.name.to_lowercase().contains(&query) || p.description.to_lowercase().contains(&query)))
        .collect();
    found.sort_by_key(|p| std::cmp::Reverse(p.installs));
    found.truncate(MAX_DISCOVER);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_codes_split_at_hash() {
        assert_eq!(split_code(" abc#xyz \n"), Some(("abc".into(), "xyz".into())));
        assert_eq!(split_code("abc"), Some(("abc".into(), String::new())));
        assert_eq!(split_code("  "), None);
    }

    #[test]
    fn rules_mark_what_can_be_removed() {
        let state = json!({"rules": [
            {"rule": "Bash(npm test:*)", "behavior": "allow", "source": "localSettings", "editability": "persistent"},
            {"rule": "WebFetch", "behavior": "deny", "source": "policySettings", "editability": "managed"},
            {"rule": "Read", "behavior": "ask", "source": "userSettings", "editability": "persistent", "notInEffect": true},
        ]});
        let r = rules(&state);
        assert_eq!(r.iter().map(|r| r.removable).collect::<Vec<_>>(), [true, false, false]);
        assert!(!r[2].in_effect);
        assert_eq!(r[0].behavior, "allow");
    }

    #[test]
    fn hooks_from_listing_and_edit_payloads() {
        let listing = json!({
            "events": [{"name": "PreToolUse", "summary": "Before tool execution"}],
            "hooks": [
                {"event": "PreToolUse", "matcher": "Bash", "source": "userSettings", "sourceLabel": "User settings", "commandText": "check.sh",
                 "editable": {"matcher": "Bash", "config": {"type": "command", "command": "check.sh"}}},
                {"event": "SessionStart", "matcher": "", "source": "pluginHook", "pluginName": "ponytail@ponytail", "displayText": "Loading…"},
            ],
        });
        let (mut h, summaries) = hooks(&listing);
        assert_eq!(summaries, [("PreToolUse".to_string(), "Before tool execution".to_string())]);
        assert_eq!(h[1].source_label, "Plugin ponytail@ponytail");
        assert_eq!(h[1].text, "Loading…");
        assert_eq!(hook_remove(&h[1]), None, "plugin hooks can't be removed from here");
        assert_eq!(
            hook_remove(&h[0]),
            Some(json!({"op": "remove", "source": "userSettings", "event": "PreToolUse",
                "target": {"event": "PreToolUse", "matcher": "Bash", "hook": {"type": "command", "command": "check.sh"}}}))
        );
        assert_eq!(hook_add("localSettings", "Stop", "", "say done")["hook"], json!({"type": "command", "command": "say done"}));
        assert_eq!(hook_command(&h[0]), Some("check.sh"));
        assert_eq!(hook_replace(&h[1], "Stop", "", "x"), None, "plugin hooks can't be edited");
        let mut timed = h.remove(0);
        timed.target.as_mut().unwrap()["hook"]["timeout"] = json!(5);
        assert_eq!(
            hook_replace(&timed, "PostToolUse", "Edit", "fmt.sh"),
            Some(json!({"op": "replace", "source": "userSettings", "event": "PostToolUse", "matcher": "Edit",
                "hook": {"type": "command", "command": "fmt.sh", "timeout": 5},
                "target": {"event": "PreToolUse", "matcher": "Bash", "hook": {"type": "command", "command": "check.sh", "timeout": 5}}}))
        );
        assert!(uses_matcher("PreToolUse") && !uses_matcher("Stop") && uses_matcher("SomeNewEvent"));
    }

    #[test]
    fn plugins_installed_here_then_available() {
        let list = json!({
            "installed": [
                {"id": "a@m", "version": "1.0", "scope": "user", "enabled": true},
                {"id": "b@m", "version": "unknown", "scope": "local", "enabled": false, "projectPath": "D:\\proj"},
                {"id": "c@m", "scope": "local", "enabled": true, "projectPath": "D:\\other"},
            ],
            "available": [
                {"pluginId": "a@m", "name": "a", "marketplaceName": "m", "description": "A plugin", "installCount": 5},
                {"pluginId": "d@m", "name": "d", "marketplaceName": "m", "description": "Docs helper", "installCount": 9},
                {"pluginId": "e@m", "name": "e", "marketplaceName": "m", "description": "", "installCount": 30},
            ],
        });
        let p = plugins(&list, Path::new("d:/proj/"));
        assert_eq!(p.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["a@m", "b@m", "d@m", "e@m"], "c belongs to another project");
        // Description from the install folder manifest, or the `summary` of a built-in plugin.
        let dir = std::env::temp_dir().join("tubruk-plugin-manifest-test");
        std::fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        std::fs::write(dir.join(".claude-plugin/plugin.json"), r#"{"description": "From manifest"}"#).unwrap();
        let more = json!({"installed": [
            {"id": "f@m", "scope": "user", "installPath": dir.to_string_lossy()},
            {"id": "cc-plugin-verbs@builtin", "scope": "user", "displayName": "Verbs", "summary": "Spinner verbs"},
        ]});
        let p2 = plugins(&more, Path::new("."));
        assert_eq!((p2[0].description.as_str(), p2[1].name.as_str(), p2[1].description.as_str()), ("From manifest", "Verbs", "Spinner verbs"));
        assert_eq!((p[0].description.as_str(), p[1].version.as_deref(), p[1].enabled), ("A plugin", None, false));
        assert_eq!(discover(&p, "").iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["e", "d"], "not installed, most popular first");
        assert_eq!(discover(&p, "DOCS").len(), 1);
        let m = marketplaces(&json!([{"name": "official", "repo": "anthropics/x"}, {"name": "local", "path": "C:/m"}]));
        assert_eq!(m[1], Marketplace { name: "local".into(), source: "C:/m".into() });
    }
}
