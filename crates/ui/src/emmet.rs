//! Emmet: abbreviations (`ul>li.item$*3`, `m10-20`) expanded into VS Code-format snippet bodies
//! (`$1`, `${1:text}`), without Node and without a language server. Used as a completion suggestion
//! (`emmet.showExpandedAbbreviation`) and on Tab (`emmet.triggerExpansionOnTab`).
//!
//! Markup: elements, `#id`, `.class`, `[attr=value]`, `{text}`, `>` `+` `^`, `*N` and numbering
//! `$`/`$$`/`$@-`/`$@3`, groups `( )`, implicit tags (`.x` → `div`, inside `ul` → `li`, ...), void
//! elements, and common aliases (`!`, `a`, `img`, `input:text`, `link:css`, `btn:s`, ...). The JSX profile
//! writes `className`/`htmlFor` and `<br />`.
//! CSS: a table of property abbreviations (`df`, `pos:a`, `jcc`), numbers with units (`m10`, `p10-20`,
//! `w100p`, `lh1.5`), colors (`c#f`), and `!important` (`m10!`).

// ponytail: alias and CSS property tables are hand-written (common ones only), CSS matching is exact
// per key, no fuzzy match and no filters (`|bem`), `lorem`, or Wrap with Abbreviation.
// Add table entries when a common abbreviation is not recognized yet.

use editor::Editor;
use settings::Settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Profile {
    Html,
    Jsx,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Markup(Profile),
    Stylesheet,
}

// ---------- extraction ----------

/// Start of the abbreviation ending at the end of `before` (line text before the cursor), char index.
/// Stops at spaces (except inside `[...]`/`{...}`) and at the closing `>` of an HTML tag.
pub(crate) fn abbreviation_start(before: &[char]) -> Option<usize> {
    let (mut square, mut brace) = (0usize, 0usize);
    let mut i = before.len();
    while i > 0 {
        let c = before[i - 1];
        if brace > 0 {
            match c {
                '}' => brace += 1,
                '{' => brace -= 1,
                _ => {}
            }
        } else if square > 0 {
            match c {
                ']' => square += 1,
                '[' => square -= 1,
                _ => {}
            }
        } else {
            match c {
                '}' => brace += 1,
                ']' => square += 1,
                '>' if closes_tag(&before[..i - 1]) => break,
                c if c.is_alphanumeric() || "-_.#!@$*:+^()=>%".contains(c) => {}
                _ => break,
            }
        }
        i -= 1;
    }
    (square == 0 && brace == 0 && i < before.len()).then_some(i)
}

/// Text `prefix` ends in an HTML tag not yet closed with `>` (`<div class="a"`, `</p`).
fn closes_tag(prefix: &[char]) -> bool {
    let Some(open) = prefix.iter().rposition(|&c| c == '<' || c == '>') else { return false };
    prefix[open] == '<' && prefix.get(open + 1).is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'))
}

// ---------- markup ----------

#[derive(Clone, Debug, Default, PartialEq)]
struct Node {
    name: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<(String, Option<String>)>,
    text: Option<String>,
    children: Vec<Node>,
    repeat: usize,
    group: bool,
}

struct Parser<'a> {
    s: &'a [char],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }

    fn take(&mut self, ok: impl Fn(char) -> bool) -> String {
        let start = self.i;
        while self.peek().is_some_and(&ok) {
            self.i += 1;
        }
        self.s[start..self.i].iter().collect()
    }

    /// Sequence of items joined by `>`, `+`, `^`.
    fn seq(&mut self) -> Option<Vec<Node>> {
        let mut levels: Vec<Vec<Node>> = vec![Vec::new()];
        loop {
            let node = self.item()?;
            levels.last_mut()?.push(node);
            match self.peek() {
                Some('>') => {
                    self.i += 1;
                    levels.push(Vec::new());
                }
                Some('+') => self.i += 1,
                Some('^') => {
                    while self.peek() == Some('^') {
                        self.i += 1;
                        if levels.len() > 1 {
                            close_level(&mut levels);
                        }
                    }
                }
                _ => break,
            }
        }
        while levels.len() > 1 {
            close_level(&mut levels);
        }
        levels.pop()
    }

    fn item(&mut self) -> Option<Node> {
        let mut node = match self.peek() {
            Some('(') => {
                self.i += 1;
                let children = self.seq()?;
                if self.peek() != Some(')') {
                    return None;
                }
                self.i += 1;
                Node { children, group: true, repeat: 1, ..Default::default() }
            }
            _ => self.element()?,
        };
        if self.peek() == Some('*') {
            self.i += 1;
            node.repeat = self.take(|c| c.is_ascii_digit()).parse().ok().filter(|&n| n > 0)?;
        }
        Some(node)
    }

    fn element(&mut self) -> Option<Node> {
        let ident = |c: char| c.is_alphanumeric() || "-_$@:!".contains(c);
        let mut node = Node { repeat: 1, ..Default::default() };
        let name = self.take(ident);
        if !name.is_empty() {
            node.name = Some(name);
        }
        loop {
            match self.peek() {
                Some('#') => {
                    self.i += 1;
                    node.id = Some(self.take(ident)).filter(|v| !v.is_empty());
                    node.id.as_ref()?;
                }
                Some('.') => {
                    self.i += 1;
                    let class = self.take(ident);
                    if class.is_empty() {
                        return None;
                    }
                    node.classes.push(class);
                }
                Some('[') => {
                    self.i += 1;
                    self.attrs(&mut node)?;
                }
                Some('{') => {
                    self.i += 1;
                    let text = self.take(|c| c != '}');
                    self.peek()?;
                    self.i += 1;
                    node.text = Some(text);
                }
                _ => break,
            }
        }
        let empty = node.name.is_none() && node.id.is_none() && node.classes.is_empty() && node.attrs.is_empty() && node.text.is_none();
        (!empty).then_some(node)
    }

    fn attrs(&mut self, node: &mut Node) -> Option<()> {
        loop {
            self.take(char::is_whitespace);
            match self.peek()? {
                ']' => {
                    self.i += 1;
                    return Some(());
                }
                _ => {
                    let name = self.take(|c| !c.is_whitespace() && c != '=' && c != ']');
                    if name.is_empty() {
                        return None;
                    }
                    let value = match self.peek() {
                        Some('=') => {
                            self.i += 1;
                            Some(match self.peek()? {
                                q @ ('"' | '\'') => {
                                    self.i += 1;
                                    let v = self.take(|c| c != q);
                                    self.peek()?;
                                    self.i += 1;
                                    v
                                }
                                _ => self.take(|c| !c.is_whitespace() && c != ']'),
                            })
                        }
                        _ => None,
                    };
                    node.attrs.push((name, value));
                }
            }
        }
    }
}

/// `>` finished (end, `^`, or `)`): the children at the top level become children of the last element
/// of the level below.
fn close_level(levels: &mut Vec<Vec<Node>>) {
    let children = levels.pop().unwrap_or_default();
    if let Some(parent) = levels.last_mut().and_then(|l| l.last_mut()) {
        parent.children.extend(children);
    }
}

fn parse(abbr: &str) -> Option<Vec<Node>> {
    let chars: Vec<char> = abbr.chars().collect();
    let mut p = Parser { s: &chars, i: 0 };
    let nodes = p.seq()?;
    (p.i == chars.len()).then_some(nodes)
}

const HTML5: &str = "<!DOCTYPE html>\n<html lang=\"${1:en}\">\n<head>\n\t<meta charset=\"UTF-8\">\n\t<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n\t<title>${2:Document}</title>\n</head>\n<body>\n\t$0\n</body>\n</html>";

/// Element aliases (Emmet snippets): name → replacement abbreviation.
const ALIASES: &[(&str, &str)] = &[
    ("a", "a[href]"),
    ("a:link", "a[href=http://]"),
    ("a:mail", "a[href=mailto:]"),
    ("img", "img[src alt]"),
    ("link", "link[rel=stylesheet href]"),
    ("link:css", "link[rel=stylesheet href=style.css]"),
    ("link:favicon", "link[rel=\"shortcut icon\" type=image/x-icon href=favicon.ico]"),
    ("script:src", "script[src]"),
    ("meta:utf", "meta[http-equiv=Content-Type content=\"text/html;charset=UTF-8\"]"),
    ("meta:vp", "meta[name=viewport content=\"width=device-width, initial-scale=1.0\"]"),
    ("form", "form[action]"),
    ("form:get", "form[action method=get]"),
    ("form:post", "form[action method=post]"),
    ("label", "label[for]"),
    ("input", "input[type=text]"),
    ("inp", "input[type=text name id]"),
    ("input:hidden", "input[type=hidden name]"),
    ("input:h", "input[type=hidden name]"),
    ("input:text", "input[type=text name id]"),
    ("input:t", "input[type=text name id]"),
    ("input:search", "input[type=search name id]"),
    ("input:email", "input[type=email name id]"),
    ("input:url", "input[type=url name id]"),
    ("input:password", "input[type=password name id]"),
    ("input:p", "input[type=password name id]"),
    ("input:date", "input[type=date name id]"),
    ("input:number", "input[type=number name id]"),
    ("input:checkbox", "input[type=checkbox name id]"),
    ("input:c", "input[type=checkbox name id]"),
    ("input:radio", "input[type=radio name id]"),
    ("input:r", "input[type=radio name id]"),
    ("input:range", "input[type=range name id]"),
    ("input:file", "input[type=file name id]"),
    ("input:f", "input[type=file name id]"),
    ("input:submit", "input[type=submit value]"),
    ("input:s", "input[type=submit value]"),
    ("input:button", "input[type=button value]"),
    ("input:b", "input[type=button value]"),
    ("input:reset", "input[type=reset value]"),
    ("select", "select[name id]"),
    ("option", "option[value]"),
    ("textarea", "textarea[name id cols=30 rows=10]"),
    ("iframe", "iframe[src frameborder=0]"),
    ("embed", "embed[src type]"),
    ("video", "video[src]"),
    ("audio", "audio[src]"),
    ("source", "source[src type]"),
    ("area", "area[shape coords href alt]"),
    ("btn", "button"),
    ("btn:s", "button[type=submit]"),
    ("btn:r", "button[type=reset]"),
    ("btn:b", "button[type=button]"),
    ("bq", "blockquote"),
    ("fig", "figure"),
    ("figc", "figcaption"),
    ("sect", "section"),
    ("art", "article"),
    ("hdr", "header"),
    ("ftr", "footer"),
    ("str", "strong"),
    ("emb", "embed"),
    ("obj", "object"),
    ("cap", "caption"),
    ("colg", "colgroup"),
    ("fst", "fieldset"),
    ("leg", "legend"),
    ("opt", "option[value]"),
    ("optg", "optgroup"),
    ("tarea", "textarea[name id cols=30 rows=10]"),
    ("mn", "main"),
    ("tem", "template"),
    ("prog", "progress"),
];

const VOID: &[&str] = &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr"];

const INLINE: &[&str] = &[
    "a", "abbr", "acronym", "b", "bdo", "big", "br", "button", "cite", "code", "del", "dfn", "em", "i", "img", "input", "ins", "kbd", "label", "map",
    "object", "q", "s", "samp", "select", "small", "span", "strike", "strong", "sub", "sup", "textarea", "tt", "u", "var",
];

/// Known HTML tags: a single plain word in HTML is only offered if it is listed here (otherwise
/// words in plain text would become `<word></word>` suggestions).
const TAGS: &[&str] = &[
    "a", "abbr", "address", "area", "article", "aside", "audio", "b", "base", "bdi", "bdo", "blockquote", "body", "br", "button", "canvas", "caption",
    "cite", "code", "col", "colgroup", "data", "datalist", "dd", "del", "details", "dfn", "dialog", "div", "dl", "dt", "em", "embed", "fieldset",
    "figcaption", "figure", "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "head", "header", "hgroup", "hr", "html", "i", "iframe", "img",
    "input", "ins", "kbd", "label", "legend", "li", "link", "main", "map", "mark", "menu", "meta", "meter", "nav", "noscript", "object", "ol",
    "optgroup", "option", "output", "p", "param", "picture", "pre", "progress", "q", "rp", "rt", "ruby", "s", "samp", "script", "section", "select",
    "slot", "small", "source", "span", "strong", "style", "sub", "summary", "sup", "svg", "table", "tbody", "td", "template", "textarea", "tfoot",
    "th", "thead", "time", "title", "tr", "track", "u", "ul", "var", "video", "wbr",
];

/// Tag name for elements without a name (`.x`), based on the parent.
fn implicit_tag(parent: &str) -> &'static str {
    match parent {
        "ul" | "ol" => "li",
        "table" | "tbody" | "thead" | "tfoot" => "tr",
        "tr" => "td",
        "select" | "optgroup" => "option",
        p if INLINE.contains(&p) => "span",
        _ => "div",
    }
}

/// Replace number markers `$`, `$$` (zero-pad), `$@-` (reversed), `$@3` (start at 3) with the number
/// of copy `i` out of `n`.
fn number(s: &str, i: usize, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut k = 0;
    while k < chars.len() {
        if chars[k] != '$' {
            out.push(chars[k]);
            k += 1;
            continue;
        }
        let width = chars[k..].iter().take_while(|&&c| c == '$').count();
        k += width;
        let (mut reverse, mut base) = (false, 1);
        if chars.get(k) == Some(&'@') {
            k += 1;
            if chars.get(k) == Some(&'-') {
                reverse = true;
                k += 1;
            }
            let digits: String = chars[k..].iter().take_while(|c| c.is_ascii_digit()).collect();
            k += digits.len();
            base = digits.parse().unwrap_or(1);
        }
        let value = if reverse { base + n - i } else { base + i - 1 };
        out.push_str(&format!("{value:0width$}"));
    }
    out
}

/// Literal text in a snippet body.
fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('$', "\\$").replace('}', "\\}")
}

struct Render {
    profile: Profile,
    fields: usize,
}

impl Render {
    fn field(&mut self) -> String {
        self.fields += 1;
        format!("${{{}}}", self.fields)
    }

    /// Sibling sequence: (text, whether any is block/multi-line).
    fn list(&mut self, nodes: &[Node], parent: &str, counter: (usize, usize)) -> (String, bool) {
        let mut parts: Vec<(String, bool)> = Vec::new();
        for node in nodes {
            for i in 1..=node.repeat {
                let counter = if node.repeat > 1 { (i, node.repeat) } else { counter };
                parts.push(self.node(node, parent, counter));
            }
        }
        let block = parts.iter().any(|(t, b)| *b || t.contains('\n'));
        let joined: Vec<String> = parts.into_iter().map(|(t, _)| t).collect();
        (joined.join(if block { "\n" } else { "" }), block)
    }

    fn node(&mut self, node: &Node, parent: &str, (i, n): (usize, usize)) -> (String, bool) {
        if node.group {
            return self.list(&node.children, parent, (i, n));
        }
        let num = |s: &str| number(s, i, n);
        let mut node = node.clone();
        let mut attrs: Vec<(String, Option<String>)> = Vec::new();
        let name = match node.name.as_deref() {
            Some(name) => match ALIASES.iter().find(|(k, _)| *k == name).and_then(|(_, a)| parse(a)).and_then(|mut v| v.pop()) {
                Some(alias) => {
                    attrs = alias.attrs;
                    alias.name.unwrap_or_default()
                }
                None => num(name),
            },
            None => implicit_tag(parent).to_string(),
        };
        if let Some(id) = node.id.take() {
            attrs.push(("id".into(), Some(id)));
        }
        if !node.classes.is_empty() {
            attrs.push(("class".into(), Some(node.classes.join(" "))));
        }
        for (k, v) in node.attrs.drain(..) {
            match attrs.iter_mut().find(|(a, _)| *a == k) {
                Some(slot) => slot.1 = v,
                None => attrs.push((k, v)),
            }
        }
        let mut out = format!("<{name}");
        for (k, v) in &attrs {
            let k = match (self.profile, k.as_str()) {
                (Profile::Jsx, "class") => "className",
                (Profile::Jsx, "for") => "htmlFor",
                _ => k.as_str(),
            };
            let value = match v.as_deref().filter(|v| !v.is_empty()) {
                Some(v) => escape(&num(v)),
                None => self.field(),
            };
            out.push_str(&format!(" {k}=\"{value}\""));
        }
        let block = !INLINE.contains(&name.as_str());
        if VOID.contains(&name.as_str()) {
            out.push_str(if self.profile == Profile::Jsx { " />" } else { ">" });
            return (out, block);
        }
        out.push('>');
        let text = node.text.as_deref().map(|t| escape(&num(t))).unwrap_or_default();
        let (inner, inner_block) = self.list(&node.children, &name, (i, n));
        match (text.is_empty() && inner.is_empty(), inner_block) {
            (true, _) => out.push_str(&self.field()),
            (false, true) => {
                let body = format!("{text}{}{inner}", if text.is_empty() { "" } else { "\n" });
                out.push_str(&format!("\n\t{}\n", body.replace('\n', "\n\t")));
            }
            (false, false) => out.push_str(&format!("{text}{inner}")),
        }
        out.push_str(&format!("</{name}>"));
        (out, block)
    }
}

/// Expand a markup abbreviation into a snippet body; `None` if it is not a valid abbreviation.
pub(crate) fn expand_markup(abbr: &str, profile: Profile) -> Option<String> {
    if abbr == "!" || abbr == "html:5" {
        return Some(HTML5.to_string());
    }
    let nodes = parse(abbr)?;
    let mut r = Render { profile, fields: 0 };
    Some(r.list(&nodes, "", (1, 1)).0)
}

// ---------- stylesheet ----------

/// Properties for abbreviations with numeric values.
const PROPS: &[(&str, &str)] = &[
    ("m", "margin"), ("mt", "margin-top"), ("mr", "margin-right"), ("mb", "margin-bottom"), ("ml", "margin-left"),
    ("p", "padding"), ("pt", "padding-top"), ("pr", "padding-right"), ("pb", "padding-bottom"), ("pl", "padding-left"),
    ("w", "width"), ("h", "height"), ("maw", "max-width"), ("mah", "max-height"), ("miw", "min-width"), ("mih", "min-height"),
    ("t", "top"), ("r", "right"), ("b", "bottom"), ("l", "left"), ("z", "z-index"), ("fz", "font-size"), ("fw", "font-weight"),
    ("lh", "line-height"), ("lts", "letter-spacing"), ("ti", "text-indent"), ("bdrs", "border-radius"), ("bdw", "border-width"),
    ("op", "opacity"), ("fx", "flex"), ("fxg", "flex-grow"), ("fxsh", "flex-shrink"), ("fxb", "flex-basis"), ("ord", "order"),
    ("g", "gap"), ("rg", "row-gap"), ("cg", "column-gap"), ("c", "color"), ("bgc", "background-color"), ("bc", "border-color"),
    ("bd", "border"), ("bdt", "border-top"), ("bdb", "border-bottom"), ("bdl", "border-left"), ("bdr", "border-right"),
    ("ol", "outline"), ("olw", "outline-width"), ("ins", "inset"),
];

const UNITLESS: &[&str] = &["z-index", "font-weight", "line-height", "opacity", "flex", "flex-grow", "flex-shrink", "order"];

/// Abbreviations with fixed values (without `;`); `${n}` is a placeholder.
const KEYWORDS: &[(&str, &str)] = &[
    ("d", "display: ${1}"), ("df", "display: flex"), ("d:f", "display: flex"), ("dif", "display: inline-flex"), ("d:if", "display: inline-flex"),
    ("db", "display: block"), ("d:b", "display: block"), ("dib", "display: inline-block"), ("d:ib", "display: inline-block"),
    ("di", "display: inline"), ("d:i", "display: inline"), ("dn", "display: none"), ("d:n", "display: none"), ("dg", "display: grid"),
    ("d:g", "display: grid"), ("dig", "display: inline-grid"), ("dt", "display: table"), ("d:t", "display: table"),
    ("pos", "position: ${1:relative}"), ("pos:a", "position: absolute"), ("poa", "position: absolute"), ("pos:r", "position: relative"),
    ("por", "position: relative"), ("pos:f", "position: fixed"), ("pof", "position: fixed"), ("pos:s", "position: static"),
    ("pos:st", "position: sticky"), ("fl", "float: ${1:left}"), ("fl:l", "float: left"), ("fl:r", "float: right"), ("fl:n", "float: none"),
    ("cl", "clear: ${1:both}"), ("cl:b", "clear: both"), ("ta", "text-align: ${1:left}"), ("ta:c", "text-align: center"), ("tac", "text-align: center"),
    ("ta:l", "text-align: left"), ("tal", "text-align: left"), ("ta:r", "text-align: right"), ("tar", "text-align: right"),
    ("ta:j", "text-align: justify"), ("taj", "text-align: justify"), ("fw:b", "font-weight: bold"), ("fwb", "font-weight: bold"),
    ("fw:n", "font-weight: normal"), ("fs", "font-style: ${1:italic}"), ("fs:i", "font-style: italic"), ("fs:n", "font-style: normal"),
    ("ff", "font-family: ${1}"), ("td", "text-decoration: ${1:none}"), ("td:n", "text-decoration: none"), ("tdn", "text-decoration: none"),
    ("td:u", "text-decoration: underline"), ("tdu", "text-decoration: underline"), ("tt", "text-transform: ${1:uppercase}"),
    ("tt:u", "text-transform: uppercase"), ("ttu", "text-transform: uppercase"), ("tt:l", "text-transform: lowercase"),
    ("ttl", "text-transform: lowercase"), ("tt:c", "text-transform: capitalize"), ("ttc", "text-transform: capitalize"),
    ("jc", "justify-content: ${1}"), ("jc:c", "justify-content: center"), ("jcc", "justify-content: center"),
    ("jc:sb", "justify-content: space-between"), ("jcsb", "justify-content: space-between"), ("jc:sa", "justify-content: space-around"),
    ("jcsa", "justify-content: space-around"), ("jc:fs", "justify-content: flex-start"), ("jcfs", "justify-content: flex-start"),
    ("jc:fe", "justify-content: flex-end"), ("jcfe", "justify-content: flex-end"), ("ai", "align-items: ${1}"), ("ai:c", "align-items: center"),
    ("aic", "align-items: center"), ("ai:fs", "align-items: flex-start"), ("aifs", "align-items: flex-start"), ("ai:fe", "align-items: flex-end"),
    ("aife", "align-items: flex-end"), ("ai:s", "align-items: stretch"), ("ais", "align-items: stretch"), ("ai:b", "align-items: baseline"),
    ("as", "align-self: ${1}"), ("as:c", "align-self: center"), ("fxd", "flex-direction: ${1}"), ("fxd:c", "flex-direction: column"),
    ("fdc", "flex-direction: column"), ("fxd:r", "flex-direction: row"), ("fdr", "flex-direction: row"), ("fxw", "flex-wrap: ${1:wrap}"),
    ("fxw:w", "flex-wrap: wrap"), ("fww", "flex-wrap: wrap"), ("fxw:nw", "flex-wrap: nowrap"), ("ov", "overflow: ${1:hidden}"),
    ("ov:h", "overflow: hidden"), ("ovh", "overflow: hidden"), ("ov:a", "overflow: auto"), ("ova", "overflow: auto"), ("ov:s", "overflow: scroll"),
    ("ov:v", "overflow: visible"), ("ovx:h", "overflow-x: hidden"), ("ovx:a", "overflow-x: auto"), ("ovy:h", "overflow-y: hidden"),
    ("ovy:a", "overflow-y: auto"), ("cur", "cursor: ${1:pointer}"), ("cur:p", "cursor: pointer"), ("cup", "cursor: pointer"),
    ("cur:d", "cursor: default"), ("bxz", "box-sizing: ${1:border-box}"), ("bxz:bb", "box-sizing: border-box"), ("bxsh", "box-shadow: ${1}"),
    ("bxsh:n", "box-shadow: none"), ("trs", "transition: ${1:all} ${2:0.3s}"), ("trf", "transform: ${1}"), ("anim", "animation: ${1}"),
    ("us", "user-select: ${1:none}"), ("us:n", "user-select: none"), ("v", "visibility: ${1:hidden}"), ("v:h", "visibility: hidden"),
    ("v:v", "visibility: visible"), ("bd:n", "border: none"), ("bd+", "border: ${1:1px} ${2:solid} ${3:#000}"), ("bdrs", "border-radius: ${1}"),
    ("lis", "list-style: ${1:none}"), ("lis:n", "list-style: none"), ("whs", "white-space: ${1:nowrap}"), ("whs:nw", "white-space: nowrap"),
    ("whs:p", "white-space: pre"), ("va", "vertical-align: ${1:middle}"), ("va:m", "vertical-align: middle"), ("va:t", "vertical-align: top"),
    ("va:b", "vertical-align: bottom"), ("ct", "content: '${1}'"), ("c", "color: ${1:#000}"), ("bg", "background: ${1:#000}"),
    ("bgc", "background-color: ${1:#fff}"), ("bgi", "background-image: url(${1})"), ("bgsz", "background-size: ${1:cover}"),
    ("bgsz:cv", "background-size: cover"), ("bgsz:ct", "background-size: contain"), ("bgr", "background-repeat: ${1:no-repeat}"),
    ("bgr:n", "background-repeat: no-repeat"), ("bgp", "background-position: ${1:center}"), ("gtc", "grid-template-columns: ${1}"),
    ("gtr", "grid-template-rows: ${1}"), ("gc", "grid-column: ${1}"), ("gr", "grid-row: ${1}"), ("ol:n", "outline: none"),
    ("m:a", "margin: auto"), ("ma", "margin: auto"), ("w:a", "width: auto"), ("h:a", "height: auto"), ("ov:c", "overflow: clip"),
    ("ws", "word-spacing: ${1}"), ("wob", "word-break: ${1:break-all}"), ("tov", "text-overflow: ${1:ellipsis}"), ("tov:e", "text-overflow: ellipsis"),
    ("op", "opacity: ${1:1}"), ("z", "z-index: ${1:1}"), ("m", "margin: ${1}"), ("p", "padding: ${1}"), ("w", "width: ${1}"), ("h", "height: ${1}"),
];

/// Values with units `10`, `-10`, `100p`, `1.5e`, separated by `-` (`10-20`, `10--20` = `10 -20`).
fn css_values(rest: &str, unitless: bool) -> Option<Vec<String>> {
    let chars: Vec<char> = rest.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !out.is_empty() {
            if chars[i] != '-' {
                return None;
            }
            i += 1;
        }
        let negative = chars.get(i) == Some(&'-');
        if negative {
            i += 1;
        }
        let num: String = chars[i..].iter().take_while(|c| c.is_ascii_digit() || **c == '.').collect();
        if num.is_empty() || num.parse::<f64>().is_err() {
            return None;
        }
        i += num.chars().count();
        let unit: String = chars[i..].iter().take_while(|c| c.is_ascii_alphabetic() || **c == '%').collect();
        i += unit.chars().count();
        let num = if num.starts_with('.') { format!("0{num}") } else { num };
        let zero = num.parse::<f64>() == Ok(0.);
        let unit = match unit.as_str() {
            "" if unitless || zero => "",
            "" if num.contains('.') => "em",
            "" => "px",
            "p" => "%",
            "e" => "em",
            "r" => "rem",
            "x" => "ex",
            u => u,
        };
        out.push(format!("{}{num}{unit}", if negative { "-" } else { "" }));
    }
    (!out.is_empty()).then_some(out)
}

/// `#f` → `#fff`, `#fc` → `#fcfcfc`, otherwise as is.
fn css_color(hex: &str) -> Option<String> {
    let h = hex.strip_prefix('#')?;
    if h.is_empty() || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(match h.len() {
        1 => format!("#{}", h.repeat(3)),
        2 => format!("#{}", h.repeat(3)),
        _ => format!("#{h}"),
    })
}

/// Expand a CSS abbreviation into a snippet declaration (`margin: 10px;`).
pub(crate) fn expand_stylesheet(abbr: &str) -> Option<String> {
    let (abbr, important) = match abbr.strip_suffix('!') {
        Some(a) => (a, " !important"),
        None => (abbr, ""),
    };
    if let Some((_, body)) = KEYWORDS.iter().find(|(k, _)| *k == abbr) {
        return Some(format!("{body}{important};"));
    }
    let letters: String = abbr.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let rest = &abbr[letters.len()..];
    let (_, prop) = PROPS.iter().find(|(k, _)| *k == letters)?;
    let value = match rest.strip_prefix(':').unwrap_or(rest) {
        "a" => "auto".to_string(),
        r if r.starts_with('#') => css_color(r)?,
        r => css_values(r, UNITLESS.contains(prop))?.join(" "),
    };
    Some(format!("{prop}: {value}{important};"))
}

// ---------- context ----------

const MARKUP: &[&str] = &["HTML", "HTML (PHP)", "Vue", "Svelte", "Astro", "Embedded Template", "Blade", "Twig", "Jinja", "Handlebars", "XML"];

/// Emmet expansion at cursor `head` of an editor whose document has languageId `language_id`: (start
/// offset of the abbreviation, abbreviation, snippet body). Follows `emmet.excludeLanguages` and
/// `emmet.includeLanguages`.
pub(crate) fn expansion_at(editor: &Editor, language_id: &str, settings: &Settings, head: usize) -> Option<(usize, String, String)> {
    let list = |key: &str| settings.other.get(key).and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect::<Vec<_>>());
    if list("emmet.excludeLanguages").unwrap_or_else(|| vec!["markdown".into()]).iter().any(|l| l == language_id) {
        return None;
    }
    let buffer = editor.buffer();
    let line_start = buffer.line_start(buffer.char_to_line(head));
    let before: Vec<char> = buffer.slice(line_start, head).chars().collect();
    drop(buffer);
    let start = abbreviation_start(&before)?;
    let abbr: String = before[start..].iter().collect();
    // Tag name being typed (`<di`).
    if start > 0 && before[start - 1] == '<' {
        return None;
    }
    let included = settings.other.get("emmet.includeLanguages").and_then(|m| m.get(language_id)).and_then(|v| v.as_str());
    let react = matches!(language_id, "javascriptreact" | "typescriptreact");
    let mode = match (included, editor.language_at(head.saturating_sub(1))) {
        (Some("html"), _) => Mode::Markup(Profile::Html),
        (Some("css" | "scss" | "less"), _) => Mode::Stylesheet,
        (_, l) if MARKUP.contains(&l) => Mode::Markup(Profile::Html),
        (_, "CSS" | "SCSS" | "Less") => Mode::Stylesheet,
        (_, "JavaScript" | "TypeScript JSX") if react => Mode::Markup(Profile::Jsx),
        _ => return None,
    };
    // No Emmet in comments, strings, or inside tags.
    let scopes = editor.highlights(head.saturating_sub(1)..head);
    if scopes.iter().any(|(_, s)| ["comment", "string", "entity.name.tag", "attribute-name", "meta.tag"].iter().any(|k| s.contains(k))) {
        return None;
    }
    let body = match mode {
        Mode::Stylesheet => {
            // Only at the start of a line inside a rule block (more `{` than `}` before it).
            let end = line_start + start;
            let text = editor.buffer().slice(head.saturating_sub(4000).min(end), end);
            let depth = text.matches('{').count() as isize - text.matches('}').count() as isize;
            if !before[..start].iter().all(|c| c.is_whitespace()) || depth <= 0 {
                return None;
            }
            expand_stylesheet(&abbr)?
        }
        Mode::Markup(profile) => {
            let word = abbr.chars().all(|c| c.is_alphanumeric() || c == '-');
            let head_name: String = abbr.chars().take_while(|c| c.is_alphanumeric() || *c == ':').collect();
            let known = TAGS.contains(&abbr.as_str()) || ALIASES.iter().any(|(k, _)| *k == abbr) || abbr == "!";
            if word && !known {
                return None;
            }
            // JSX: `a.b` from ordinary code only if it starts with an HTML tag name (or `.`/`#`).
            if profile == Profile::Jsx && !(head_name.is_empty() || TAGS.contains(&head_name.as_str()) || ALIASES.iter().any(|(k, _)| *k == head_name)) {
                return None;
            }
            expand_markup(&abbr, profile)?
        }
    };
    Some((line_start + start, abbr, body))
}

/// Detail of Emmet completion items (also a marker so the list is requested again on every keystroke).
pub(crate) const DETAIL: &str = "Emmet Abbreviation";

/// languageIds of markup/stylesheet files for `emmet.showExpandedAbbreviation:
/// "inMarkupAndStylesheetFilesOnly"`.
const MARKUP_FILES: &[&str] = &["html", "php", "vue", "svelte", "astro", "erb", "blade", "twig", "jinja", "handlebars", "xml", "css", "scss", "less"];

/// Body of the Emmet expansion at cursor `head` as text + tabstops ready to insert (indentation of the cursor
/// line and the editor's indent unit), with the start offset of its abbreviation. `tab`: for Tab
/// (`emmet.triggerExpansionOnTab`), otherwise for suggestions (`emmet.showExpandedAbbreviation`).
pub(crate) fn snippet_at(view: &crate::EditorView, head: usize, tab: bool) -> Option<Snippet> {
    let settings = view.settings();
    let language_id = view.editor.path().as_deref().map_or_else(|| "plaintext".to_string(), lsp::language_id);
    let show = settings.emmet_show.as_str();
    let enabled = match tab {
        true => settings.emmet_tab,
        false => show == "always" || (show == "inMarkupAndStylesheetFilesOnly" && MARKUP_FILES.contains(&language_id.as_str())),
    };
    if !enabled {
        return None;
    }
    let (start, abbr, body) = expansion_at(&view.editor, &language_id, settings, head)?;
    let line = {
        let buffer = view.editor.buffer();
        buffer.line(buffer.char_to_line(head))
    };
    let indent: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
    let body = body.replace('\t', &view.indent_unit()).replace('\n', &format!("\n{indent}"));
    let (text, tabstops) = lsp::expand_snippet(&body);
    Some(Snippet { start, abbr, text, tabstops })
}

/// Result of `snippet_at`: start offset of the abbreviation, the abbreviation, the resulting text, and tabstops (relative to
/// the start of the text).
pub(crate) struct Snippet {
    pub(crate) start: usize,
    pub(crate) abbr: String,
    pub(crate) text: String,
    pub(crate) tabstops: Vec<Vec<std::ops::Range<usize>>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(abbr: &str) -> Option<String> {
        expand_markup(abbr, Profile::Html)
    }

    #[test]
    fn markup_syntax() {
        let cases = [
            ("div", "<div>${1}</div>"),
            ("p#a.b.c", "<p id=\"a\" class=\"b c\">${1}</p>"),
            ("a[href=# target]", "<a href=\"#\" target=\"${1}\">${2}</a>"),
            ("p{Hi}", "<p>Hi</p>"),
            ("ul>li.item$*3", "<ul>\n\t<li class=\"item1\">${1}</li>\n\t<li class=\"item2\">${2}</li>\n\t<li class=\"item3\">${3}</li>\n</ul>"),
            ("li{$$}*2", "<li>01</li>\n<li>02</li>"),
            ("li{$@-}*3", "<li>3</li>\n<li>2</li>\n<li>1</li>"),
            ("li{$@5}*2", "<li>5</li>\n<li>6</li>"),
            ("div>p+span", "<div>\n\t<p>${1}</p>\n\t<span>${2}</span>\n</div>"),
            ("div>p>span^em", "<div>\n\t<p><span>${1}</span></p>\n\t<em>${2}</em>\n</div>"),
            ("(header>nav)+main", "<header>\n\t<nav>${1}</nav>\n</header>\n<main>${2}</main>"),
            (".x", "<div class=\"x\">${1}</div>"),
            ("ul>.x", "<ul>\n\t<li class=\"x\">${1}</li>\n</ul>"),
            ("table>.r>.c", "<table>\n\t<tr class=\"r\">\n\t\t<td class=\"c\">${1}</td>\n\t</tr>\n</table>"),
            ("span>.x", "<span><span class=\"x\">${1}</span></span>"),
            ("img", "<img src=\"${1}\" alt=\"${2}\">"),
            ("br", "<br>"),
            ("a.link", "<a href=\"${1}\" class=\"link\">${2}</a>"),
            ("input:text", "<input type=\"text\" name=\"${1}\" id=\"${2}\">"),
            ("link:css", "<link rel=\"stylesheet\" href=\"style.css\">"),
            ("btn:s", "<button type=\"submit\">${1}</button>"),
            ("p{a $ b}", "<p>a 1 b</p>"),
        ];
        for (abbr, want) in cases {
            assert_eq!(html(abbr).as_deref(), Some(want), "{abbr}");
        }
        assert!(html("!").unwrap().starts_with("<!DOCTYPE html>"));
        for bad in ["div>", ")(", "*", "div*", "(div", "a[href", "p{x", ".", "div+"] {
            assert_eq!(html(bad), None, "{bad}");
        }
    }

    #[test]
    fn jsx_profile() {
        assert_eq!(expand_markup("label.a[for=x]", Profile::Jsx).as_deref(), Some("<label htmlFor=\"x\" className=\"a\">${1}</label>"));
        assert_eq!(expand_markup("br", Profile::Jsx).as_deref(), Some("<br />"));
    }

    #[test]
    fn stylesheet() {
        let cases = [
            ("m10", "margin: 10px;"),
            ("p10-20", "padding: 10px 20px;"),
            ("m-10", "margin: -10px;"),
            ("m10--5", "margin: 10px -5px;"),
            ("w100p", "width: 100%;"),
            ("lh1.5", "line-height: 1.5;"),
            ("op.5", "opacity: 0.5;"),
            ("fz1.2r", "font-size: 1.2rem;"),
            ("m0", "margin: 0;"),
            ("df", "display: flex;"),
            ("pos:a", "position: absolute;"),
            ("c#f", "color: #fff;"),
            ("bgc#fc0", "background-color: #fc0;"),
            ("m10!", "margin: 10px !important;"),
            ("m:a", "margin: auto;"),
            ("z10", "z-index: 10;"),
        ];
        for (abbr, want) in cases {
            assert_eq!(expand_stylesheet(abbr).as_deref(), Some(want), "{abbr}");
        }
        for bad in ["xyz10", "m10x-", "mq", "c#g"] {
            assert_eq!(expand_stylesheet(bad), None, "{bad}");
        }
    }

    #[test]
    fn extracts_abbreviation() {
        let start = |s: &str| {
            let chars: Vec<char> = s.chars().collect();
            abbreviation_start(&chars).map(|i| chars[i..].iter().collect::<String>())
        };
        assert_eq!(start("  ul>li.item*3").as_deref(), Some("ul>li.item*3"));
        assert_eq!(start("<p>ul>li").as_deref(), Some("ul>li"), "a tag-closing `>` is not an operator");
        assert_eq!(start("x a[title=\"a b\"]").as_deref(), Some("a[title=\"a b\"]"));
        assert_eq!(start("say p{hello world}").as_deref(), Some("p{hello world}"));
        assert_eq!(start("foo "), None);
        assert_eq!(start("a b]"), None, "unbalanced bracket");
    }

    #[test]
    fn context_follows_language() {
        // `|` = cursor position (default: end of text).
        let at = |file: &str, text: &str| {
            let head = text.find('|').map_or(text.chars().count(), |b| text[..b].chars().count());
            let e = Editor::new(editor::Buffer::from_text(&text.replace('|', "")), Some(file.into()));
            let id = lsp::language_id(std::path::Path::new(file));
            expansion_at(&e, &id, &Settings::default(), head).map(|(start, abbr, _)| (start, abbr))
        };
        assert_eq!(at("a.html", "<div>\n  ul>li"), Some((8, "ul>li".into())));
        assert_eq!(at("a.html", "<p>hello world"), None, "plain word in text");
        assert_eq!(at("a.html", "<!-- div.x| -->"), None, "comment");
        assert_eq!(at("a.html", "<div class=\"a.b|\"></div>"), None, "attribute value");
        assert_eq!(at("a.css", "a {\n  m10"), Some((6, "m10".into())));
        assert_eq!(at("a.css", "m10"), None, "outside a rule block");
        assert_eq!(at("a.md", "div.x"), None, "markdown excluded");
        assert_eq!(at("a.rs", "div.x"), None);
    }
}
