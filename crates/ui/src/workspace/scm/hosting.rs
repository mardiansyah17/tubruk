//! GitHub/GitLab accounts in the workspace: sign in/out (personal access token in the OS credential
//! store, `platform::secret`), a Clone picker listing the account's repos and searching public repos, and
//! Publish to GitHub/GitLab (create repo, add remote, push the active branch).

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use git::Repo;
use git::hosting::{self, Account, Provider, RemoteRepo};
use gpui::{Context, Window};

use super::super::Workspace;
use super::super::chrome::MenuRun;
use super::super::picker::RunItem;
use super::git_failure;
use crate::icons::Icon;

/// Clone picker mode (see `Picker::mode`).
const MODE: char = 'g';
/// Delay before searching public repos while the user types (API request limits).
const SEARCH_DELAY: Duration = Duration::from_millis(350);

/// Continuation after signing in (e.g. Publish, which needs an account).
type AfterSignIn = Rc<dyn Fn(&mut Workspace, Account, &mut Window, &mut Context<Workspace>)>;

/// Credential name of the `provider` account in the OS store.
fn target(provider: Provider) -> String {
    format!("tubruk/{}", provider.name().to_lowercase())
}

fn account(provider: Provider) -> Option<Account> {
    platform::secret::get(&target(provider)).ok().flatten().and_then(|s| Account::from_json(provider, &s))
}

/// Connected accounts (read directly from the credential store, so the same in all windows).
pub(in crate::workspace) fn accounts() -> Vec<Account> {
    Provider::ALL.into_iter().filter_map(account).collect()
}

/// The text typed in the Clone picker is a repo URL, not a search term.
fn looks_like_url(s: &str) -> bool {
    let s = s.trim();
    s.contains("://") || s.starts_with("git@") || s.ends_with(".git")
}

/// Provider logo for the item icon.
fn provider_icon(provider: Provider) -> Icon {
    match provider {
        Provider::GitHub => Icon::GitHub,
        Provider::GitLab => Icon::GitLab,
    }
}

/// Clone picker content: sign-in prompts for providers not connected yet (at the top so they are
/// visible), the typed URL, matching account repos, then search results without duplicates.
fn clone_items(needle: &str, mine: &[RemoteRepo], found: &[RemoteRepo], signed_in: &[Provider]) -> Vec<RunItem> {
    let mut items = Vec::new();
    let needle = needle.trim();
    if needle.is_empty() {
        for provider in Provider::ALL.into_iter().filter(|p| !signed_in.contains(p)) {
            items.push(RunItem {
                icon: provider_icon(provider),
                color: "textLink.foreground",
                label: format!("Sign in to {}…", provider.name()),
                detail: "List your repositories, including private ones".into(),
                aside: String::new(),
                run: Box::new(move |this, window, cx| {
                    let reopen: AfterSignIn = Rc::new(|this, _, window, cx| this.git_clone(window, cx));
                    this.host_sign_in(provider, Some(reopen), window, cx)
                }),
            });
        }
    }
    if looks_like_url(needle) {
        let url = needle.to_string();
        items.push(RunItem {
            icon: Icon::Git,
            color: "icon.foreground",
            label: format!("Clone from URL {url}"),
            detail: String::new(),
            aside: String::new(),
            run: Box::new(move |this, window, cx| this.clone_repo(url.clone(), window, cx)),
        });
    }
    let matching = mine.iter().filter(|r| needle.is_empty() || project::fuzzy_score(needle, &r.full_name).is_some());
    let extra = found.iter().filter(|r| !mine.iter().any(|m| m.clone_url == r.clone_url));
    for repo in matching.chain(extra) {
        let url = repo.clone_url.clone();
        items.push(RunItem {
            icon: provider_icon(repo.provider),
            color: "icon.foreground",
            label: repo.full_name.clone(),
            detail: repo.description.lines().next().unwrap_or_default().to_string(),
            aside: repo_aside(repo),
            run: Box::new(move |this, window, cx| this.clone_repo(url.clone(), window, cx)),
        });
    }
    items
}

/// Repo note on the right: star count and visibility.
fn repo_aside(repo: &RemoteRepo) -> String {
    let stars = (repo.stars > 0).then(|| match repo.stars {
        n if n >= 1000 => format!("★ {:.1}k", n as f64 / 1000.),
        n => format!("★ {n}"),
    });
    let private = repo.private.then(|| "Private".to_string());
    stars.into_iter().chain(private).collect::<Vec<_>>().join(" · ")
}

impl Workspace {
    /// `git.clone`: picker holding the repos of the GitHub/GitLab account; typed text searches public
    /// repos, or is a URL to clone directly.
    pub(in crate::workspace) fn git_clone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.git.host_repos = None;
        self.show_search_picker("Clone Repository: type a URL or search", Icon::Git, MODE, window, cx);
    }

    /// Clone picker content for text `needle` (called by `filter_picker` whenever its text changes).
    pub(in crate::workspace) fn request_host_repos(&mut self, needle: String, cx: &mut Context<Self>) {
        let accounts = accounts();
        let signed_in: Vec<Provider> = accounts.iter().map(|a| a.provider).collect();
        let need_mine = self.git.host_repos.is_none() && !accounts.is_empty();
        let search = needle.trim().chars().count() >= 2 && !looks_like_url(&needle);
        let mine = self.git.host_repos.clone().unwrap_or_default();
        let notice = (accounts.is_empty() && needle.is_empty()).then_some("Paste a repository URL, or type to search public repositories");
        self.set_picker_runs(MODE, clone_items(&needle, &mine, &[], &signed_in), need_mine || search, notice, cx);
        if !need_mine && !search {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            if search {
                cx.background_executor().timer(SEARCH_DELAY).await;
            }
            let query = needle.clone();
            let (mine, found, errors) = cx
                .background_executor()
                .spawn(async move {
                    let mut errors = Vec::new();
                    let mine = need_mine.then(|| {
                        accounts
                            .iter()
                            .flat_map(|a| hosting::my_repos(a).unwrap_or_else(|e| {
                                errors.push(format!("{}: {e}", a.provider.name()));
                                Vec::new()
                            }))
                            .collect::<Vec<_>>()
                    });
                    let mut found = Vec::new();
                    if search {
                        // All providers at once; without an account public repos can still be searched on the
                        // public instance.
                        let results: Vec<_> = std::thread::scope(|s| {
                            let jobs: Vec<_> = Provider::ALL
                                .into_iter()
                                .map(|provider| {
                                    let account = accounts.iter().find(|a| a.provider == provider).cloned().unwrap_or_else(|| Account::anonymous(provider));
                                    let query = &query;
                                    (provider, s.spawn(move || hosting::search(&account, query)))
                                })
                                .collect();
                            jobs.into_iter().map(|(p, job)| (p, job.join().unwrap_or_else(|_| Err("search failed".into())))).collect()
                        });
                        for (provider, result) in results {
                            match result {
                                Ok(repos) => found.extend(repos),
                                Err(e) => errors.push(format!("{} search: {e}", provider.name())),
                            }
                        }
                    }
                    (mine, found, errors)
                })
                .await;
            this.update(cx, |this, cx| {
                for e in &errors {
                    this.panel.log(e);
                }
                if let Some(mine) = mine {
                    this.git.host_repos = Some(mine);
                }
                let mine = this.git.host_repos.clone().unwrap_or_default();
                let items = clone_items(&needle, &mine, &found, &signed_in);
                let notice = (items.is_empty() && !errors.is_empty()).then_some("Could not reach GitHub/GitLab (see Output)");
                this.set_picker_runs(MODE, items, false, notice, cx);
            })
            .ok();
        });
        if let Some(p) = &mut self.picker {
            p.task = Some(task);
        }
    }

    /// Clone `url` into a folder chosen by the user, then offer to open it. Repos on the instance of a
    /// connected account use that account's token (private repos without a prompt).
    fn clone_repo(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let auth = accounts().into_iter().find(|a| a.owns_url(&url)).map(|a| a.git_auth_header());
        let prompt = Some("Select as Repository Destination".into());
        let folder = cx.prompt_for_paths(gpui::PathPromptOptions { files: false, directories: true, multiple: false, prompt });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = folder.await else { return };
            let Some(parent) = paths.pop() else { return };
            this.update(cx, |this, cx| {
                this.git.busy = Some("Cloning…");
                cx.notify();
            })
            .ok();
            let result = cx.background_executor().spawn(async move { Repo::clone_with(&url, &parent, auth.as_deref()) }).await;
            this.update_in(cx, |this, window, cx| {
                this.git.busy = None;
                this.flush_git_log();
                match result {
                    Ok(dir) => this.offer_open(dir, "Would you like to open the cloned repository?", window, cx),
                    Err(e) => this.show_message(git_failure(&e), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Sign in to `provider` with a personal access token; `then` runs with the account after
    /// success. GitLab asks for its instance first (gitlab.com or self-hosted).
    pub(in crate::workspace) fn host_sign_in(&mut self, provider: Provider, then: Option<AfterSignIn>, window: &mut Window, cx: &mut Context<Self>) {
        match provider {
            Provider::GitHub => self.choose_token_source(provider, provider.default_host().into(), then, window, cx),
            Provider::GitLab => {
                let run: super::super::picker::InputRun = Box::new(move |this, host, window, cx| {
                    let host = host.trim().trim_end_matches('/').to_string();
                    if !host.starts_with("https://") && !host.starts_with("http://") {
                        return this.show_message("Enter the GitLab address, e.g. https://gitlab.com".into(), cx);
                    }
                    this.choose_token_source(provider, host, then.clone(), window, cx);
                });
                self.show_text_input("GitLab Instance URL", provider.default_host(), run, window, cx);
            }
        }
    }

    /// How to get a token: create it in the browser (token page with the required scopes),
    /// paste an existing token, or (GitHub) use the GitHub CLI login.
    fn choose_token_source(&mut self, provider: Provider, host: String, then: Option<AfterSignIn>, window: &mut Window, cx: &mut Context<Self>) {
        let page = provider.token_page(&host);
        let mut actions: Vec<(Icon, String, String, MenuRun)> = Vec::new();
        let (h, t) = (host.clone(), then.clone());
        actions.push((
            Icon::Globe,
            "Create a Token in the Browser".into(),
            format!("Opens {}, then paste the token here", page.split('?').next().unwrap_or(&page)),
            Box::new(move |this, window, cx| {
                cx.open_url(&page);
                this.ask_token(provider, h.clone(), t.clone(), window, cx);
            }),
        ));
        let (h, t) = (host.clone(), then.clone());
        actions.push((Icon::Lock, "Paste a Personal Access Token".into(), String::new(), Box::new(move |this, window, cx| this.ask_token(provider, h.clone(), t.clone(), window, cx))));
        if provider == Provider::GitHub && host == provider.default_host() && platform::find_program("gh").is_some() {
            actions.push((
                Icon::Terminal,
                "Use GitHub CLI Sign-In".into(),
                "Copies the token from `gh auth token`".into(),
                Box::new(move |_, window, cx| {
                    let (host, then) = (host.clone(), then.clone());
                    let token = cx.background_executor().spawn(async move { gh_token() });
                    cx.spawn_in(window, async move |this, cx| {
                        let token = token.await;
                        this.update_in(cx, |this, window, cx| match token {
                            Ok(token) => this.finish_sign_in(provider, host, token, then, window, cx),
                            Err(e) => this.show_message(e, cx),
                        })
                        .ok();
                    })
                    .detach();
                }),
            ));
        }
        self.show_action_picker(sign_in_title(provider), provider_icon(provider), actions, window, cx);
    }

    fn ask_token(&mut self, provider: Provider, host: String, then: Option<AfterSignIn>, window: &mut Window, cx: &mut Context<Self>) {
        let run: super::super::picker::InputRun = Box::new(move |this, token, window, cx| {
            if token.trim().is_empty() {
                return this.show_message("Enter a token to sign in".into(), cx);
            }
            this.finish_sign_in(provider, host.clone(), token, then.clone(), window, cx);
        });
        self.show_text_input(token_title(provider), "", run, window, cx);
        if let Some(p) = &self.picker {
            p.input.update(cx, |input, cx| {
                input.set_masked(true);
                input.set_placeholder(format!("{} personal access token", provider.name()), cx);
            });
        }
    }

    /// Verify the token with the server, save the account, then continue with `then`.
    fn finish_sign_in(&mut self, provider: Provider, host: String, token: String, then: Option<AfterSignIn>, window: &mut Window, cx: &mut Context<Self>) {
        self.git.busy = Some("Signing in…");
        cx.notify();
        let result = cx.background_executor().spawn(async move {
            let account = hosting::sign_in(provider, &host, &token)?;
            platform::secret::set(&target(provider), &account.to_json()).map_err(|e| format!("Could not save the token: {e}"))?;
            Ok::<_, String>(account)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = result.await;
            this.update_in(cx, |this, window, cx| {
                this.git.busy = None;
                this.git.host_repos = None;
                match result {
                    Ok(account) => {
                        this.show_success(format!("Signed in to {} as {}", provider.name(), account.user), cx);
                        if let Some(then) = then {
                            then(this, account, window, cx);
                        }
                    }
                    Err(e) => this.show_message(format!("{} sign-in failed: {e}", provider.name()), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    pub(in crate::workspace) fn host_sign_out(&mut self, provider: Provider, cx: &mut Context<Self>) {
        self.git.host_repos = None;
        match platform::secret::delete(&target(provider)) {
            Ok(()) => self.show_success(format!("Signed out of {}", provider.name()), cx),
            Err(e) => self.show_message(format!("Could not remove the {} token: {e}", provider.name()), cx),
        }
    }

    /// `github.publish` / `gitlab.publish`: create a new repo from the open folder (signing in
    /// first if needed), then add the remote and push the active branch.
    pub(in crate::workspace) fn publish_to_host(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.project.as_ref().map(|p| p.root.clone()) else {
            return self.show_message(format!("Open a folder to publish it to {}", provider.name()), cx);
        };
        if !self.trusted {
            return self.ask_trust(window, cx);
        }
        let then: AfterSignIn = Rc::new(move |this, account, window, cx| this.ask_repo_name(account, root.clone(), window, cx));
        match account(provider) {
            Some(account) => then(self, account, window, cx),
            None => self.host_sign_in(provider, Some(then), window, cx),
        }
    }

    fn ask_repo_name(&mut self, account: Account, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = root.file_name().map(|n| repo_name(&n.to_string_lossy())).unwrap_or_default();
        let provider = account.provider;
        let run: super::super::picker::InputRun = Box::new(move |this, name, window, cx| {
            let name = repo_name(&name);
            if name.is_empty() {
                return this.show_message("Enter a repository name".into(), cx);
            }
            let mut actions: Vec<(Icon, String, String, MenuRun)> = Vec::new();
            for (private, glyph, label, detail) in [
                (true, Icon::Lock, "Private Repository", "Only you and people you invite can see it"),
                (false, Icon::Globe, "Public Repository", "Anyone on the internet can see it"),
            ] {
                let (account, root, name) = (account.clone(), root.clone(), name.clone());
                let target = format!("{} · {}/{name}", account.provider.name(), account.user);
                actions.push((glyph, label.into(), format!("{detail} · {target}"), Box::new(move |this, _, cx| this.create_and_publish(account.clone(), root.clone(), name.clone(), private, cx))));
            }
            this.show_action_picker("Repository Visibility", Icon::Lock, actions, window, cx);
        });
        self.show_text_input(repo_name_title(provider), &name, run, window, cx);
    }

    fn create_and_publish(&mut self, account: Account, root: PathBuf, name: String, private: bool, cx: &mut Context<Self>) {
        let provider = account.provider;
        self.git.busy = Some("Publishing…");
        cx.notify();
        let result = cx.background_executor().spawn(async move { publish(&account, &root, &name, private) });
        cx.spawn(async move |this, cx| {
            let result = result.await;
            this.update(cx, |this, cx| {
                this.git.busy = None;
                this.flush_git_log();
                this.git.rediscover = true;
                this.force_refresh_git(cx);
                match result {
                    Ok((repo, true)) => this.show_success(format!("Published to {}: {}", provider.name(), repo.web_url), cx),
                    Ok((repo, false)) => this.show_success(format!("Created {} on {}. Commit your files, then use Publish Branch to push them.", repo.full_name, provider.name()), cx),
                    Err(e) => this.show_message(format!("Publish to {} failed: {}", provider.name(), git_failure(&e).trim_start_matches("Git: ")), cx),
                }
            })
            .ok();
        })
        .detach();
    }
}

/// Create repo `name` in the account, make it the remote of folder `root` (a new git repo if none),
/// then push the active branch if it has commits. Result: the new repo and whether it was pushed.
fn publish(account: &Account, root: &Path, name: &str, private: bool) -> Result<(RemoteRepo, bool), String> {
    let repo = match Repo::discover(root) {
        Some(repo) => repo,
        None => Repo::init(root)?,
    };
    let remotes = repo.remotes()?;
    let remote = if remotes.is_empty() { "origin".to_string() } else { account.provider.name().to_lowercase() };
    if remotes.contains(&remote) {
        return Err(format!("This repository already has a remote named {remote}"));
    }
    let created = hosting::create_repo(account, name, "", private)?;
    repo.add_remote(&remote, &created.clone_url)?;
    let status = repo.status()?;
    let branch = status.branch.filter(|b| b != "HEAD" && !status.unborn);
    if let Some(branch) = &branch {
        repo.publish_with(&remote, branch, &account.git_auth_header())?;
    }
    Ok((created, branch.is_some()))
}

/// GitHub CLI login token (`gh auth token`).
fn gh_token() -> Result<String, String> {
    let out = platform::background_command("gh").args(["auth", "token"]).output().map_err(|e| format!("GitHub CLI could not be run: {e}"))?;
    let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
    match out.status.success() && !token.is_empty() {
        true => Ok(token),
        false => Err("GitHub CLI is not signed in. Run `gh auth login` first, or use a token.".into()),
    }
}

/// Repo name accepted by GitHub/GitLab: spaces become `-`, other characters outside
/// letters/digits/`-_.` are dropped.
fn repo_name(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join("-").chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')).collect()
}

fn sign_in_title(provider: Provider) -> &'static str {
    match provider {
        Provider::GitHub => "Sign In to GitHub",
        Provider::GitLab => "Sign In to GitLab",
    }
}

fn token_title(provider: Provider) -> &'static str {
    match provider {
        Provider::GitHub => "GitHub Personal Access Token",
        Provider::GitLab => "GitLab Personal Access Token",
    }
}

fn repo_name_title(provider: Provider) -> &'static str {
    match provider {
        Provider::GitHub => "New GitHub Repository Name",
        Provider::GitLab => "New GitLab Repository Name",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str, url: &str) -> RemoteRepo {
        RemoteRepo { provider: Provider::GitHub, full_name: name.into(), description: String::new(), clone_url: url.into(), web_url: String::new(), private: false, stars: 0 }
    }

    #[test]
    fn clone_items_merge_url_mine_search_and_sign_in() {
        let labels = |items: Vec<RunItem>| items.into_iter().map(|i| i.label).collect::<Vec<_>>();
        let mine = [repo("me/editor", "https://github.com/me/editor.git"), repo("me/blog", "https://github.com/me/blog.git")];
        let found = [repo("me/editor", "https://github.com/me/editor.git"), repo("other/editor", "https://github.com/other/editor.git")];
        // Matching account repos first, search results without duplicates; sign-in prompts only without text.
        assert_eq!(labels(clone_items("edit", &mine, &found, &[Provider::GitHub])), ["me/editor", "other/editor"]);
        assert_eq!(labels(clone_items("", &mine, &[], &[Provider::GitHub])), ["Sign in to GitLab…", "me/editor", "me/blog"]);
        assert_eq!(labels(clone_items("https://x/y.git", &[], &[], &[]))[0], "Clone from URL https://x/y.git");
    }

    #[test]
    fn repo_aside_shows_stars_and_visibility() {
        let mut r = repo("me/x", "u");
        assert_eq!(repo_aside(&r), "");
        (r.stars, r.private) = (3, true);
        assert_eq!(repo_aside(&r), "★ 3 · Private");
        (r.stars, r.private) = (27781, false);
        assert_eq!(repo_aside(&r), "★ 27.8k");
    }

    #[test]
    fn repo_names_are_sanitized() {
        assert_eq!(repo_name(" my project (v2) "), "my-project-v2");
        assert_eq!(repo_name("tubruk.rs_x"), "tubruk.rs_x");
    }
}
