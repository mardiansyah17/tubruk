//! GitHub and GitLab via the REST API: accounts (personal access tokens), the account's repo list,
//! public repo search, and creating new repos. Requests go through `platform::http_request` (curl);
//! all functions block, run them on a background thread.
//!
//! Tokens aren't stored here; callers store them (e.g. in Credential Manager) and
//! pass a complete [`Account`].

use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    GitHub,
    GitLab,
}

impl Provider {
    pub const ALL: [Provider; 2] = [Provider::GitHub, Provider::GitLab];

    pub fn name(self) -> &'static str {
        match self {
            Provider::GitHub => "GitHub",
            Provider::GitLab => "GitLab",
        }
    }

    /// Default host (public instance).
    pub fn default_host(self) -> &'static str {
        match self {
            Provider::GitHub => "https://github.com",
            Provider::GitLab => "https://gitlab.com",
        }
    }

    /// Token creation page with the required scopes already checked.
    pub fn token_page(self, host: &str) -> String {
        match self {
            Provider::GitHub => format!("{}/settings/tokens/new?scopes=repo,read:org&description=Tubruk", host.trim_end_matches('/')),
            Provider::GitLab => format!("{}/-/user_settings/personal_access_tokens?name=Tubruk&scopes=api", host.trim_end_matches('/')),
        }
    }

    /// REST API base URL for instance `host`.
    fn api(self, host: &str) -> String {
        let host = host.trim_end_matches('/');
        match self {
            Provider::GitHub if host == "https://github.com" => "https://api.github.com".into(),
            // GitHub Enterprise Server.
            Provider::GitHub => format!("{host}/api/v3"),
            Provider::GitLab => format!("{host}/api/v4"),
        }
    }
}

/// A connected account: instance, user name, and its access token.
#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub provider: Provider,
    /// `https://github.com`, `https://gitlab.com`, or a self-hosted instance (no trailing `/`).
    pub host: String,
    pub user: String,
    pub token: String,
}

impl Account {
    /// No login on the public instance: only for searching public repos.
    pub fn anonymous(provider: Provider) -> Account {
        Account { provider, host: provider.default_host().into(), user: String::new(), token: String::new() }
    }

    /// Stored form (JSON) for secret storage.
    pub fn to_json(&self) -> String {
        json!({"host": self.host, "user": self.user, "token": self.token}).to_string()
    }

    pub fn from_json(provider: Provider, s: &str) -> Option<Account> {
        let v: Value = serde_json::from_str(s).ok()?;
        Some(Account { provider, host: v["host"].as_str()?.into(), user: v["user"].as_str()?.into(), token: v["token"].as_str()?.into() })
    }

    /// HTTP `extraHeader` header for git (HTTPS clone/push to this instance without a prompt):
    /// Basic auth with the token as password, accepted by GitHub and GitLab.
    pub fn git_auth_header(&self) -> String {
        format!("Authorization: Basic {}", base64(format!("{}:{}", self.user, self.token).as_bytes()))
    }

    /// `url` belongs to this account's instance (to pick the account used for clone/push).
    pub fn owns_url(&self, url: &str) -> bool {
        url.strip_prefix(&self.host).is_some_and(|rest| rest.starts_with('/'))
    }

    fn headers(&self) -> Vec<(&'static str, String)> {
        let mut h = vec![("Accept", "application/json".to_string()), ("User-Agent", "Tubruk".to_string())];
        // Without a token (anonymous account, see [`Account::anonymous`]) only public repos are visible.
        if !self.token.is_empty() {
            h.push(match self.provider {
                Provider::GitHub => ("Authorization", format!("Bearer {}", self.token)),
                Provider::GitLab => ("PRIVATE-TOKEN", self.token.clone()),
            });
        }
        h
    }

    fn request(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value, String> {
        request(method, &format!("{}{path}", self.provider.api(&self.host)), &self.headers(), body)
    }
}

/// Answer to a git askpass prompt (`Username for 'https://github.com': `, `Password for
/// 'https://user@github.com': `) from the account with the same instance: user name or token.
pub fn credential_answer(accounts: &[Account], prompt: &str) -> Option<String> {
    let url = prompt.split('\'').nth(1)?;
    let (scheme, rest) = url.split_once("://")?;
    let (user, host) = match rest.split_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, rest),
    };
    let host = format!("{scheme}://{}", host.trim_end_matches('/'));
    let account = accounts.iter().find(|a| a.host == host && !a.token.is_empty() && user.is_none_or(|u| u == a.user))?;
    match prompt.trim_start() {
        p if p.starts_with("Username") => Some(account.user.clone()),
        p if p.starts_with("Password") => Some(account.token.clone()),
        _ => None,
    }
}

/// A repo on GitHub/GitLab.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteRepo {
    pub provider: Provider,
    /// `owner/name` (GitLab: full path with groups).
    pub full_name: String,
    pub description: String,
    /// HTTPS clone URL.
    pub clone_url: String,
    pub web_url: String,
    pub private: bool,
    pub stars: u64,
}

/// Connect token `token` on instance `host`: verify the token and fetch its user name.
pub fn sign_in(provider: Provider, host: &str, token: &str) -> Result<Account, String> {
    let mut account = Account { provider, host: host.trim().trim_end_matches('/').to_string(), user: String::new(), token: token.trim().to_string() };
    let me = account.request("GET", "/user", None)?;
    let key = match provider {
        Provider::GitHub => "login",
        Provider::GitLab => "username",
    };
    account.user = me[key].as_str().ok_or("Unexpected answer from the server")?.to_string();
    Ok(account)
}

/// Repos of the account (including organizations/groups and collaborations), most recently active first.
pub fn my_repos(account: &Account) -> Result<Vec<RemoteRepo>, String> {
    let path = match account.provider {
        Provider::GitHub => "/user/repos?per_page=100&sort=updated&affiliation=owner,collaborator,organization_member",
        Provider::GitLab => "/projects?membership=true&simple=true&per_page=100&order_by=last_activity_at",
    };
    Ok(parse_repos(account.provider, &account.request("GET", path, None)?))
}

/// Search repos (public, plus private ones the account can access) for `query`.
pub fn search(account: &Account, query: &str) -> Result<Vec<RemoteRepo>, String> {
    let q = encode(query.trim());
    let path = match account.provider {
        Provider::GitHub => format!("/search/repositories?per_page=30&q={q}"),
        Provider::GitLab => format!("/projects?simple=true&per_page=30&order_by=star_count&search={q}"),
    };
    let answer = account.request("GET", &path, None)?;
    // GitHub wraps search results in `items`.
    Ok(parse_repos(account.provider, answer.get("items").unwrap_or(&answer)))
}

/// Create repo `name` on the account (empty, no README so the local folder's contents can be pushed right away).
pub fn create_repo(account: &Account, name: &str, description: &str, private: bool) -> Result<RemoteRepo, String> {
    let (path, body) = match account.provider {
        Provider::GitHub => ("/user/repos", json!({"name": name, "description": description, "private": private})),
        Provider::GitLab => ("/projects", json!({"name": name, "path": name, "description": description, "visibility": if private { "private" } else { "public" }})),
    };
    let created = account.request("POST", path, Some(body))?;
    parse_repo(account.provider, &created).ok_or_else(|| "Unexpected answer from the server".into())
}

fn request(method: &str, url: &str, headers: &[(&'static str, String)], body: Option<Value>) -> Result<Value, String> {
    let mut headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    if body.is_some() {
        headers.push(("Content-Type", "application/json"));
    }
    let body = body.map(|b| b.to_string());
    let (status, out) = platform::http_request(method, url, &headers, body.as_deref()).map_err(|e| e.to_string())?;
    let value: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
    match status {
        200..=299 => Ok(value),
        _ => Err(error_message(status, &value)),
    }
}

/// Error message from a failed API answer.
fn error_message(status: u16, v: &Value) -> String {
    // GitHub: `message` + `errors[].message`; GitLab: `message` (string, array, or object per field) / `error`.
    let detail = match &v["message"] {
        Value::String(s) => {
            let extra: Vec<&str> = v["errors"].as_array().into_iter().flatten().filter_map(|e| e["message"].as_str()).collect();
            if extra.is_empty() { s.clone() } else { format!("{s}: {}", extra.join(", ")) }
        }
        Value::Object(fields) => fields.iter().map(|(k, e)| format!("{k} {}", e.as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))).collect::<Vec<_>>().join("; "),
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
        _ => v["error_description"].as_str().or(v["error"].as_str()).unwrap_or_default().to_string(),
    };
    match (status, detail.is_empty()) {
        (401, _) => "The token is invalid or expired. Sign in again.".into(),
        (_, true) => format!("The server answered HTTP {status}"),
        _ => detail,
    }
}

fn parse_repos(provider: Provider, v: &Value) -> Vec<RemoteRepo> {
    v.as_array().into_iter().flatten().filter_map(|r| parse_repo(provider, r)).collect()
}

fn parse_repo(provider: Provider, r: &Value) -> Option<RemoteRepo> {
    let text = |k: &str| r[k].as_str().unwrap_or_default().to_string();
    Some(match provider {
        Provider::GitHub => RemoteRepo {
            provider,
            full_name: r["full_name"].as_str()?.into(),
            description: text("description"),
            clone_url: r["clone_url"].as_str()?.into(),
            web_url: text("html_url"),
            private: r["private"] == true,
            stars: r["stargazers_count"].as_u64().unwrap_or(0),
        },
        Provider::GitLab => RemoteRepo {
            provider,
            full_name: r["path_with_namespace"].as_str()?.into(),
            description: text("description"),
            clone_url: r["http_url_to_repo"].as_str()?.into(),
            web_url: text("web_url"),
            // `simple=true` doesn't include `visibility`; assume public if unknown.
            private: matches!(r["visibility"].as_str(), Some("private" | "internal")),
            stars: r["star_count"].as_u64().unwrap_or(0),
        },
    })
}

/// Percent-encoding for URL query values.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ABC[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the real API (without login): `cargo test -p git -- --ignored live_search`.
    #[test]
    #[ignore]
    fn live_search() {
        for provider in Provider::ALL {
            match search(&Account::anonymous(provider), "gitlab runner") {
                Ok(repos) => {
                    assert!(!repos.is_empty(), "{provider:?}");
                    assert!(repos.iter().all(|r| r.clone_url.starts_with("https://")));
                }
                // GitHub search without login quickly hits the per-IP limit.
                Err(e) => assert!(provider == Provider::GitHub && e.contains("rate limit"), "{provider:?}: {e}"),
            }
        }
        assert!(sign_in(Provider::GitHub, "https://github.com", "not-a-token").unwrap_err().contains("invalid"));
    }

    #[test]
    fn answers_git_credential_prompts() {
        let a = vec![Account { provider: Provider::GitHub, host: "https://github.com".into(), user: "me".into(), token: "tok".into() }];
        assert_eq!(credential_answer(&a, "Username for 'https://github.com': ").as_deref(), Some("me"));
        assert_eq!(credential_answer(&a, "Password for 'https://me@github.com': ").as_deref(), Some("tok"));
        // Another user, another instance, or another prompt: asked to the user.
        assert_eq!(credential_answer(&a, "Password for 'https://other@github.com': "), None);
        assert_eq!(credential_answer(&a, "Username for 'https://gitlab.com': "), None);
        assert_eq!(credential_answer(&a, "Enter passphrase for key '/k': "), None);
    }

    #[test]
    fn api_base_per_instance() {
        assert_eq!(Provider::GitHub.api("https://github.com/"), "https://api.github.com");
        assert_eq!(Provider::GitHub.api("https://git.corp"), "https://git.corp/api/v3");
        assert_eq!(Provider::GitLab.api("https://gitlab.com"), "https://gitlab.com/api/v4");
    }

    #[test]
    fn parses_repos_from_both_providers() {
        let gh = json!({"items": [{"full_name": "a/b", "description": null, "clone_url": "https://github.com/a/b.git", "html_url": "https://github.com/a/b", "private": true, "stargazers_count": 7}]});
        let repos = parse_repos(Provider::GitHub, &gh["items"]);
        assert_eq!(repos[0].full_name, "a/b");
        assert!(repos[0].private && repos[0].description.is_empty() && repos[0].stars == 7);
        let gl = json!([{"path_with_namespace": "g/sub/p", "description": "x", "http_url_to_repo": "https://gitlab.com/g/sub/p.git", "web_url": "w", "star_count": 2}, {"broken": 1}]);
        let repos = parse_repos(Provider::GitLab, &gl);
        assert_eq!(repos.len(), 1);
        assert_eq!((repos[0].full_name.as_str(), repos[0].private), ("g/sub/p", false));
    }

    #[test]
    fn error_messages() {
        assert_eq!(error_message(422, &json!({"message": "Validation Failed", "errors": [{"message": "name already exists on this account"}]})), "Validation Failed: name already exists on this account");
        assert_eq!(error_message(400, &json!({"message": {"name": ["has already been taken"]}})), "name has already been taken");
        assert_eq!(error_message(401, &json!({"message": "Bad credentials"})), "The token is invalid or expired. Sign in again.");
        assert_eq!(error_message(500, &Value::Null), "The server answered HTTP 500");
    }

    #[test]
    fn account_round_trip_and_auth() {
        let a = Account { provider: Provider::GitLab, host: "https://gitlab.com".into(), user: "me".into(), token: "t\"k".into() };
        assert_eq!(Account::from_json(Provider::GitLab, &a.to_json()), Some(a.clone()));
        assert_eq!(base64(b"me:tok"), "bWU6dG9r");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(a.git_auth_header(), format!("Authorization: Basic {}", base64(b"me:t\"k")));
        assert!(a.owns_url("https://gitlab.com/g/p.git"));
        assert!(!a.owns_url("https://gitlab.company.com/g/p.git"));
        assert_eq!(encode("rust lang/é"), "rust%20lang%2F%C3%A9");
    }
}
