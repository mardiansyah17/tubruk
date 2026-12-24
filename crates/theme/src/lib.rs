//! VS Code format themes (`{"name", "type", "colors": {...}, "tokenColors": [...]}`).
//! Colors are returned as `0xRRGGBBAA` so this crate doesn't depend on the UI.

pub mod icon_theme;

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
pub struct Theme {
    #[serde(default)]
    pub name: String,
    /// `"dark"` or `"light"`; determines the built-in theme used as fallback for missing keys.
    #[serde(default, rename = "type")]
    kind: String,
    /// Parsed when the theme is loaded (`0xRRGGBBAA`): `color` is called for every element drawn.
    /// Values that aren't colors are left out, so their keys fall back like missing ones.
    #[serde(default, deserialize_with = "colors")]
    colors: HashMap<String, u32>,
    #[serde(default, rename = "tokenColors", deserialize_with = "token_rules")]
    token_colors: Vec<TokenRule>,
    /// `"semanticHighlighting"`: the theme asks for semantic token colors. Used when
    /// `editor.semanticHighlighting.enabled` is `"configuredByTheme"` (VS Code default).
    #[serde(default, rename = "semanticHighlighting")]
    pub semantic_highlighting: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct TokenRule {
    #[serde(default)]
    scope: Scopes,
    #[serde(default)]
    settings: TokenSettings,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(untagged)]
enum Scopes {
    #[default]
    None,
    /// `"comment, punctuation.definition.comment"`
    One(String),
    Many(Vec<String>),
}

#[derive(Clone, Debug, Default, Deserialize)]
struct TokenSettings {
    foreground: Option<String>,
    #[serde(rename = "fontStyle")]
    font_style: Option<String>,
}

fn colors<'de, D: serde::Deserializer<'de>>(d: D) -> Result<HashMap<String, u32>, D::Error> {
    let raw = HashMap::<String, String>::deserialize(d)?;
    Ok(raw.into_iter().filter_map(|(key, hex)| Some((key, parse_hex(&hex)?))).collect())
}

/// `tokenColors` may be a path to a `.tmTheme` file; that's not supported yet and is ignored.
fn token_rules<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<TokenRule>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// Text style for one TextMate scope.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenStyle {
    pub foreground: Option<u32>,
    pub italic: bool,
    pub bold: bool,
    pub underline: bool,
}

/// Built-in themes, in theme picker display order: dark first, then light.
const BUILTIN: &[&str] = &[
    include_str!("../default-dark.json"),
    include_str!("../themes/midnight.json"),
    include_str!("../themes/ember.json"),
    // Popular themes: their original palettes (license on the first line of each file) mapped to our UI keys.
    include_str!("../themes/dracula.json"),
    include_str!("../themes/dracula-dark-plus.json"),
    include_str!("../themes/one-dark.json"),
    include_str!("../themes/monokai.json"),
    include_str!("../themes/nord.json"),
    include_str!("../themes/tokyo-night.json"),
    include_str!("../themes/catppuccin-mocha.json"),
    include_str!("../themes/gruvbox-dark.json"),
    include_str!("../themes/ayu-dark.json"),
    include_str!("../themes/ayu-mirage.json"),
    include_str!("../default-light.json"),
    include_str!("../themes/paper.json"),
    include_str!("../themes/sakura.json"),
    include_str!("../themes/ayu-light.json"),
    include_str!("../themes/catppuccin-latte.json"),
    include_str!("../themes/solarized-light.json"),
];

impl Theme {
    pub fn default_dark() -> Self {
        settings::parse_jsonc(BUILTIN[0]).expect("built-in theme is valid")
    }

    pub fn default_light() -> Self {
        settings::parse_jsonc(include_str!("../default-light.json")).expect("built-in theme is valid")
    }

    /// All built-in themes.
    pub fn builtin() -> Vec<Theme> {
        BUILTIN.iter().map(|json| settings::parse_jsonc(json).expect("built-in theme is valid")).collect()
    }

    /// Built-in theme named `name` (case-insensitive).
    pub fn named(name: &str) -> Option<Theme> {
        // Parsed one by one until found: the theme in use is all a starting window needs.
        BUILTIN.iter().map(|json| settings::parse_jsonc::<Theme>(json).expect("built-in theme is valid")).find(|t| t.name.eq_ignore_ascii_case(name))
    }

    pub fn is_light(&self) -> bool {
        self.kind.eq_ignore_ascii_case("light")
    }

    /// Runs `f` with the built-in theme of the same kind (dark/light) as fallback.
    fn with_base<R>(&self, f: impl FnOnce(&Theme) -> R) -> R {
        if self.is_light() { DEFAULT_LIGHT.with(f) } else { DEFAULT.with(f) }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("failed to open {}", path.display()))?;
        settings::parse_jsonc(&text).with_context(|| format!("invalid theme: {}", path.display()))
    }

    /// Overrides one color (`#rrggbb`/`#rrggbbaa`), e.g. a user-chosen palette for one component.
    pub fn set_color(&mut self, key: &str, hex: String) {
        match parse_hex(&hex) {
            Some(color) => self.colors.insert(key.to_string(), color),
            None => self.colors.remove(key),
        };
    }

    /// Color for a VS Code key (e.g. `editor.background`), falling back to the built-in theme of the
    /// same kind (dark/light) if this theme doesn't define it.
    pub fn color(&self, key: &str) -> u32 {
        let get = |t: &Theme| t.colors.get(key).copied();
        get(self)
            .or_else(|| self.with_base(get))
            .or_else(|| DEFAULT.with(get))
            .unwrap_or(0xff00ffff) // magenta: key missing from the built-in theme
    }

    /// Style for a TextMate scope (e.g. `entity.name.function`). Like VS Code, a selector
    /// matches if it equals the scope or a per-segment prefix of it; the longest wins, and
    /// color and `fontStyle` are chosen separately. Scopes may be nested, space-separated, parent first
    /// (`string punctuation.definition.string`): each property is taken from the deepest level that
    /// has a matching rule, so quotes take the string color if the theme doesn't style them.
    /// Nested selectors (`meta.function-call punctuation`) match if their parents appear in order
    /// at outer levels. Themes without `tokenColors` use the built-in theme of the same kind.
    // ponytail: selectors with exclusions (`-`) or direct children (`>`) are ignored.
    pub fn token_style(&self, scope: &str) -> TokenStyle {
        let rules = self.token_rules(scope);
        let fs = rules.font_style.map(|(_, fs)| fs).unwrap_or_default();
        TokenStyle {
            foreground: rules.foreground.map(|(_, c)| c),
            italic: fs.contains("italic"),
            bold: fs.contains("bold"),
            underline: fs.contains("underline"),
        }
    }

    /// The `tokenColors` rules that determine the style of `scope` (see `token_style`), for the
    /// Inspect Editor Tokens and Scopes command.
    pub fn token_rules(&self, scope: &str) -> TokenRules {
        if self.token_colors.is_empty() { self.with_base(|d| rules_for(&d.token_colors, scope)) } else { rules_for(&self.token_colors, scope) }
    }
}

/// Winning `tokenColors` selector with its value, per property.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TokenRules {
    pub foreground: Option<(String, u32)>,
    pub font_style: Option<(String, String)>,
}

fn rules_for(rules: &[TokenRule], scope: &str) -> TokenRules {
    let (mut foreground, mut font_style) = (None, None);
    let levels: Vec<&str> = scope.split(' ').collect();
    for i in (0..levels.len()).rev() {
        let (fg, fs) = level_style(rules, &levels[..=i]);
        foreground = foreground.or(fg);
        font_style = font_style.or(fs);
    }
    TokenRules {
        foreground: foreground.map(|(sel, c)| (sel.to_string(), c)),
        font_style: font_style.map(|(sel, fs)| (sel.to_string(), fs.to_string())),
    }
}

/// Selector `sel` matches `scope`: equal, or a per-segment prefix.
fn selects(sel: &str, scope: &str) -> bool {
    scope == sel || scope.strip_prefix(sel).is_some_and(|rest| rest.starts_with('.'))
}

/// Winning selector with its value.
type Match<'a, T> = Option<(&'a str, T)>;

/// Color and `fontStyle` for the last level of `path` (outer levels in front): the selector with
/// the longest matching last part wins, then the one with the most parents.
fn level_style<'a>(rules: &'a [TokenRule], path: &[&str]) -> (Match<'a, u32>, Match<'a, &'a str>) {
    let Some((leaf, outer)) = path.split_last() else { return (None, None) };
    let mut foreground = ((0, 0), None);
    let mut font_style = ((0, 0), None);
    for rule in rules {
        let selectors: Vec<&str> = match &rule.scope {
            Scopes::None => continue,
            Scopes::One(s) => s.split(',').collect(),
            Scopes::Many(v) => v.iter().map(String::as_str).collect(),
        };
        for sel in selectors {
            let sel = sel.trim();
            let mut parts: Vec<&str> = sel.split_whitespace().collect();
            let Some(last) = parts.pop() else { continue };
            if !selects(last, leaf) || parts.iter().any(|p| p.starts_with('-') || *p == ">") {
                continue;
            }
            // Selector parents must appear in order at outer levels (not necessarily adjacent).
            let mut rest = outer.iter();
            if !parts.iter().all(|p| rest.any(|level| selects(p, level))) {
                continue;
            }
            let rank = (last.len(), parts.len());
            if let Some(fg) = rule.settings.foreground.as_deref().and_then(parse_hex)
                && rank >= foreground.0
            {
                foreground = (rank, Some((sel, fg)));
            }
            if let Some(fs) = &rule.settings.font_style
                && rank >= font_style.0
            {
                font_style = (rank, Some((sel, fs.as_str())));
            }
        }
    }
    (foreground.1, font_style.1)
}

thread_local! {
    static DEFAULT: Theme = Theme::default_dark();
    static DEFAULT_LIGHT: Theme = Theme::default_light();
}

/// `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa` → `0xRRGGBBAA`.
pub fn parse_hex(s: &str) -> Option<u32> {
    let hex = s.strip_prefix('#')?;
    if !hex.is_ascii() {
        return None;
    }
    let expanded: String = match hex.len() {
        3 | 4 => hex.chars().flat_map(|c| [c, c]).collect(),
        6 | 8 => hex.to_string(),
        _ => return None,
    };
    let v = u32::from_str_radix(&expanded, 16).ok()?;
    Some(if expanded.len() == 6 { (v << 8) | 0xff } else { v })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_that_are_not_hex_fall_back_to_the_base_theme() {
        let mut t: Theme = settings::parse_jsonc(r##"{"colors": {"editor.background": "red", "foreground": "#102030"}}"##).unwrap();
        assert_eq!(t.color("foreground"), 0x102030ff);
        assert_eq!(t.color("editor.background"), Theme::default_dark().color("editor.background"));
        t.set_color("foreground", "#fff".into());
        assert_eq!(t.color("foreground"), 0xffffffff);
        t.set_color("foreground", "nope".into());
        assert_eq!(t.color("foreground"), Theme::default_dark().color("foreground"));
    }

    #[test]
    fn hex_formats() {
        assert_eq!(parse_hex("#abc"), Some(0xaabbccff));
        assert_eq!(parse_hex("#abcd"), Some(0xaabbccdd));
        assert_eq!(parse_hex("#112233"), Some(0x112233ff));
        assert_eq!(parse_hex("#11223344"), Some(0x11223344));
        assert_eq!(parse_hex("112233"), None);
        assert_eq!(parse_hex("#12345"), None);
    }

    #[test]
    fn falls_back_to_default_theme() {
        let t: Theme = settings::parse_jsonc(r##"{"colors": {"editor.background": "#000000"}}"##).unwrap();
        assert_eq!(t.color("editor.background"), 0x000000ff);
        assert_eq!(t.color("editor.foreground"), Theme::default_dark().color("editor.foreground"));
        assert_eq!(t.token_style("comment"), Theme::default_dark().token_style("comment"), "built-in tokenColors");
    }

    #[test]
    fn light_theme_falls_back_to_default_light() {
        let t: Theme = settings::parse_jsonc(r##"{"type": "light", "colors": {}}"##).unwrap();
        assert!(t.is_light());
        assert_eq!(t.color("editor.background"), Theme::default_light().color("editor.background"));
        assert_ne!(t.color("editor.background"), Theme::default_dark().color("editor.background"));
        assert_eq!(t.token_style("keyword"), Theme::default_light().token_style("keyword"));
    }

    #[test]
    fn builtin_themes_are_complete_and_unique() {
        let themes = Theme::builtin();
        let dark = Theme::default_dark();
        for t in &themes {
            assert!(!t.name.is_empty() && !t.token_colors.is_empty(), "{}", t.name);
            for key in dark.colors.keys() {
                assert!(t.colors.contains_key(key), "{} lacks {key}", t.name);
            }
            assert_eq!(Theme::named(&t.name.to_uppercase()).map(|n| n.name), Some(t.name.clone()));
        }
        assert!(themes.iter().any(Theme::is_light) && themes.iter().any(|t| !t.is_light()));
        let mut names: Vec<_> = themes.iter().map(|t| t.name.as_str()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), themes.len(), "theme names are unique");
        assert!(Theme::named("nonexistent").is_none());
    }

    #[test]
    fn token_style_picks_most_specific_selector() {
        let t: Theme = settings::parse_jsonc(
            r##"{"tokenColors": [
                {"scope": "entity, comment", "settings": {"foreground": "#111111"}},
                {"scope": ["entity.name.function"], "settings": {"foreground": "#222222"}},
                {"scope": "entity.name", "settings": {"fontStyle": "italic bold"}},
                {"scope": "entity.nam", "settings": {"foreground": "#333333"}},
                {"scope": "markup.underline", "settings": {"fontStyle": "underline"}},
                {"settings": {"foreground": "#444444"}}
            ]}"##,
        )
        .unwrap();
        let f = t.token_style("entity.name.function.macro");
        assert_eq!(f, TokenStyle { foreground: Some(0x222222ff), italic: true, bold: true, underline: false });
        assert!(t.token_style("markup.underline").underline);
        assert_eq!(t.token_style("entity.name.type").foreground, Some(0x111111ff), "per-segment prefix");
        assert_eq!(t.token_style("comment").foreground, Some(0x111111ff));
        assert_eq!(t.token_style("string"), TokenStyle::default());
        let nested = t.token_style("entity.name.function punctuation.x");
        assert_eq!((nested.foreground, nested.italic), (Some(0x222222ff), true), "no rule for the leaf: color and style from the parent");
        let nested = t.token_style("entity.name.function comment");
        assert_eq!((nested.foreground, nested.italic), (Some(0x111111ff), true), "color from the leaf, style from the parent");
    }

    #[test]
    fn token_style_matches_nested_selectors() {
        let t: Theme = settings::parse_jsonc(
            r##"{"tokenColors": [
                {"scope": "variable", "settings": {"foreground": "#111111"}},
                {"scope": "meta.call punctuation", "settings": {"foreground": "#222222"}},
                {"scope": "string.regexp punctuation.begin", "settings": {"foreground": "#333333"}},
                {"scope": "punctuation.begin", "settings": {"foreground": "#444444"}},
                {"scope": "source -string punctuation", "settings": {"foreground": "#555555"}}
            ]}"##,
        )
        .unwrap();
        let fg = |s| t.token_style(s).foreground;
        assert_eq!(fg("variable punctuation.dollar"), Some(0x111111ff), "no context: from the parent");
        assert_eq!(fg("meta.call variable punctuation.dollar"), Some(0x222222ff), "selector parents need not be adjacent");
        assert_eq!(fg("punctuation.dollar meta.call"), None, "parent order matters");
        assert_eq!(fg("string.regexp.x punctuation.begin.x"), Some(0x333333ff), "more parents wins");
        assert_eq!(fg("string punctuation.begin"), Some(0x444444ff));
        assert_eq!(fg("meta.call punctuation.begin"), Some(0x444444ff), "longer last part wins");
    }

    #[test]
    fn dracula_dark_plus_matches_vscode() {
        let t = Theme::named("Dracula Dark+").unwrap();
        assert!(t.semantic_highlighting, "like the original theme (theme/dracula.json v2.24.4)");
        assert!(Theme::default_dark().semantic_highlighting);
        let fg = |scope: &str| t.token_style(scope).foreground;
        assert_eq!(fg("source.shell variable.other.property"), Some(0xbd93f9ff), "selector `source.shell variable.other` via the language root");
        assert_eq!(fg("source.python variable.other.property"), Some(0xf0f0f0ff));
        assert_eq!(fg("source.rust string punctuation.definition.string.begin"), Some(0xe9f284ff), "quotes differ from string contents");
        assert_eq!(fg("source.rust string"), Some(0xffb86cff));
        let rules = t.token_rules("source.shell variable.other.property");
        assert_eq!(rules.foreground, Some(("source.shell variable.other".into(), 0xbd93f9ff)), "winning selector for Inspect");
        assert_eq!(rules.font_style, None);
    }
}
