//! Markdown (CommonMark + tables, strikethrough, task lists) → simple blocks ready to draw: paragraphs
//! and headings as text plus style ranges, list items with their depth and marker, code blocks,
//! tables, quotes, rules, images. Used by the Claude Code tab and Markdown Preview (which also needs
//! the location of each block in its source, [`Source`]).

use std::ops::Range;

use gpui::{FontStyle, FontWeight, HighlightStyle, Hsla, StrikethroughStyle, px};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: bool,
}

/// Text of one block along with the (byte) ranges whose style is not the default.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Inline {
    pub text: String,
    pub runs: Vec<(Range<usize>, Style)>,
    /// Ranges of link text along with their targets (URL or path).
    pub links: Vec<(Range<usize>, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Block {
    Heading(u8, Inline),
    Paragraph(Inline),
    /// `depth` 0 = top-level list; `marker` = "•", "3.", or "☐"/"☑" for tasks.
    Item { depth: usize, marker: String, body: Inline },
    Quote(Inline),
    Code { lang: String, text: String },
    /// First row = header.
    Table(Vec<Vec<Inline>>),
    Rule,
    /// A paragraph whose contents are only an image (`![alt](url)`); an image in the middle of text becomes a link.
    Image { url: String, alt: String },
}

/// Location of one block in the Markdown source (byte offsets).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Source {
    pub start: usize,
    /// Start of the code block contents.
    pub code: Option<usize>,
    /// `[ ]`/`[x]` of a task item.
    pub task: Option<usize>,
}

pub(crate) fn parse(markdown: &str) -> Vec<Block> {
    parse_with_sources(markdown).0
}

/// Blocks along with their locations in `markdown` (aligned by index).
pub(crate) fn parse_with_sources(markdown: &str) -> (Vec<Block>, Vec<Source>) {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut b = Builder::default();
    for (event, range) in Parser::new_ext(markdown, options).into_offset_iter() {
        b.event(event, range);
    }
    (b.blocks, b.sources)
}

/// GitHub-style heading anchor (`## Quick Start!` → `quick-start`), for `#…` links.
pub(crate) fn slug(text: &str) -> String {
    text.trim()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// GPUI style for each `inline` range: bold, italic, strikethrough, code (background `code.0`, text `code.1` if any);
/// links and `targets` (clickable ranges) are colored `link`.
pub(crate) fn highlights(inline: &Inline, targets: &[(Range<usize>, String)], code: (Hsla, Option<Hsla>), link: Hsla) -> Vec<(Range<usize>, HighlightStyle)> {
    let overlaps = |a: &Range<usize>, b: &Range<usize>| a.start < b.end && b.start < a.end;
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = inline
        .runs
        .iter()
        .map(|(range, s)| {
            let style = HighlightStyle {
                font_weight: s.bold.then_some(FontWeight::BOLD),
                font_style: s.italic.then_some(FontStyle::Italic),
                background_color: s.code.then_some(code.0),
                color: match s.link || targets.iter().any(|(t, _)| overlaps(t, range)) {
                    true => Some(link),
                    false => code.1.filter(|_| s.code),
                },
                strikethrough: s.strike.then(|| StrikethroughStyle { thickness: px(1.), color: None }),
                ..Default::default()
            };
            (range.clone(), style)
        })
        .collect();
    // Links in text without other styles (bare URLs).
    for (range, _) in targets {
        if !highlights.iter().any(|(r, _)| overlaps(r, range)) {
            highlights.push((range.clone(), HighlightStyle { color: Some(link), ..Default::default() }));
        }
    }
    highlights.sort_by_key(|(r, _)| r.start);
    highlights
}

/// Bare URLs (`https://…`) outside markdown links; pulldown-cmark doesn't link them. Sentence-ending
/// punctuation at the end is not included.
pub(crate) fn bare_urls(inline: &Inline) -> Vec<(Range<usize>, String)> {
    let text = &inline.text;
    let mut urls = Vec::new();
    let mut from = 0;
    while let Some(i) = ["https://", "http://"].iter().filter_map(|p| text[from..].find(p)).min() {
        let start = from + i;
        let len = text[start..].find(|c: char| c.is_whitespace() || "<>\"'`)]".contains(c)).unwrap_or(text.len() - start);
        let url = text[start..start + len].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        let range = start..start + url.len();
        from = start + len.max(1);
        if !inline.links.iter().any(|(r, _)| r.start < range.end && range.start < r.end) {
            urls.push((range, url.to_string()));
        }
    }
    urls
}

#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    sources: Vec<Source>,
    /// Start in the source of the block being built.
    mark: usize,
    /// Start of the contents of the currently open code block, and the marker of the task item being collected.
    code_at: Option<usize>,
    task: Option<usize>,
    /// The currently open image (start of alt text, url) and the finished ones in this block.
    image: Option<(usize, String)>,
    images: Vec<(Range<usize>, String)>,
    inline: Inline,
    bold: u32,
    italic: u32,
    strike: u32,
    link: u32,
    /// The currently open link: start of its text and its target.
    link_start: Option<(usize, String)>,
    /// Next number of each open list (`None` = bulleted list).
    lists: Vec<Option<u64>>,
    /// The item whose text is being collected: (depth, marker).
    item: Option<(usize, String)>,
    quote: u32,
    code: Option<(String, String)>,
    table: Option<Vec<Vec<Inline>>>,
}

impl Builder {
    fn style(&self) -> Style {
        Style { bold: self.bold > 0, italic: self.italic > 0, strike: self.strike > 0, link: self.link > 0, code: false }
    }

    fn push(&mut self, text: &str, style: Style) {
        if let Some((_, code)) = &mut self.code {
            return code.push_str(text);
        }
        let start = self.inline.text.len();
        self.inline.text.push_str(text);
        let end = self.inline.text.len();
        if style == Style::default() {
            return;
        }
        match self.inline.runs.last_mut() {
            Some((range, s)) if range.end == start && *s == style => range.end = end,
            _ => self.inline.runs.push((start..end, style)),
        }
    }

    /// Take the collected text (trailing spaces dropped); `None` if empty.
    fn take(&mut self) -> Option<Inline> {
        let mut inline = std::mem::take(&mut self.inline);
        let len = inline.text.trim_end().len();
        inline.text.truncate(len);
        for range in inline.runs.iter_mut().map(|(r, _)| r).chain(inline.links.iter_mut().map(|(r, _)| r)) {
            range.end = range.end.min(len);
        }
        inline.runs.retain(|(r, _)| !r.is_empty());
        inline.links.retain(|(r, _)| !r.is_empty());
        self.images.clear();
        (!inline.text.is_empty()).then_some(inline)
    }

    fn emit(&mut self, block: Block) {
        let code = if matches!(block, Block::Code { .. }) { self.code_at.take() } else { None };
        self.sources.push(Source { start: self.mark, code, task: None });
        self.blocks.push(block);
    }

    /// A paragraph whose contents are only images (text outside their alt is empty) → image block.
    fn take_images(&mut self) -> bool {
        let text = &self.inline.text;
        let only = !self.images.is_empty() && text.char_indices().all(|(i, c)| c.is_whitespace() || self.images.iter().any(|(r, _)| r.contains(&i)));
        if !only {
            return false;
        }
        let images: Vec<_> = self.images.drain(..).map(|(r, url)| Block::Image { alt: text[r].to_string(), url }).collect();
        self.inline = Inline::default();
        for image in images {
            self.emit(image);
        }
        true
    }

    /// Finish the item being collected (before a nested list or at the end of the item).
    fn finish_item(&mut self) {
        let task = self.task.take();
        if let Some((depth, marker)) = self.item.take()
            && let Some(body) = self.take()
        {
            self.emit(Block::Item { depth, marker, body });
            if let Some(source) = self.sources.last_mut() {
                source.task = task;
            }
        }
    }

    fn event(&mut self, event: Event, range: Range<usize>) {
        if matches!(
            event,
            Event::Rule | Event::Start(Tag::Paragraph | Tag::Heading { .. } | Tag::Item | Tag::CodeBlock(_) | Tag::Table(_) | Tag::BlockQuote(_))
        ) {
            self.mark = range.start;
        }
        match event {
            Event::Start(tag) => match tag {
                Tag::Strong => self.bold += 1,
                Tag::Emphasis => self.italic += 1,
                Tag::Strikethrough => self.strike += 1,
                Tag::Link { dest_url, .. } => {
                    self.link += 1;
                    self.link_start = Some((self.inline.text.len(), dest_url.to_string()));
                }
                Tag::Image { dest_url, .. } => self.image = Some((self.inline.text.len(), dest_url.to_string())),
                Tag::BlockQuote(_) => self.quote += 1,
                Tag::CodeBlock(kind) => {
                    let lang = match kind {
                        CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or("").to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    self.code = Some((lang, String::new()));
                }
                Tag::List(start) => {
                    self.finish_item();
                    self.lists.push(start);
                }
                Tag::Item => {
                    let depth = self.lists.len().saturating_sub(1);
                    let marker = match self.lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{}.", *n - 1)
                        }
                        _ => "•".to_string(),
                    };
                    self.item = Some((depth, marker));
                }
                Tag::Table(_) => self.table = Some(Vec::new()),
                Tag::TableHead | Tag::TableRow => {
                    if let Some(t) = &mut self.table {
                        t.push(Vec::new());
                    }
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
                TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
                TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
                TagEnd::Link => {
                    self.link = self.link.saturating_sub(1);
                    if let Some((start, url)) = self.link_start.take() {
                        self.inline.links.push((start..self.inline.text.len(), url));
                    }
                }
                TagEnd::Image => {
                    if let Some((start, url)) = self.image.take() {
                        let range = start..self.inline.text.len();
                        self.inline.links.push((range.clone(), url.clone()));
                        self.images.push((range, url));
                    }
                }
                TagEnd::BlockQuote(_) => self.quote = self.quote.saturating_sub(1),
                TagEnd::Paragraph => {
                    if self.item.is_some() {
                        // Second paragraph in the same item: new line.
                        self.push("\n", Style::default());
                    } else if (self.quote > 0 || !self.take_images())
                        && let Some(inline) = self.take()
                    {
                        self.emit(if self.quote > 0 { Block::Quote(inline) } else { Block::Paragraph(inline) });
                    }
                }
                TagEnd::Heading(level) => {
                    if let Some(inline) = self.take() {
                        self.emit(Block::Heading(level as u8, inline));
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some((lang, mut text)) = self.code.take() {
                        text.truncate(text.trim_end_matches('\n').len());
                        self.emit(Block::Code { lang, text });
                    }
                }
                TagEnd::Item => {
                    self.finish_item();
                    // Text after a nested list in the same item.
                    if let Some(inline) = self.take() {
                        self.emit(Block::Paragraph(inline));
                    }
                }
                TagEnd::List(_) => {
                    self.lists.pop();
                }
                TagEnd::TableCell => {
                    let cell = self.take().unwrap_or_default();
                    if let Some(row) = self.table.as_mut().and_then(|t| t.last_mut()) {
                        row.push(cell);
                    }
                }
                TagEnd::Table => {
                    if let Some(rows) = self.table.take() {
                        self.emit(Block::Table(rows));
                    }
                }
                _ => {}
            },
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                if self.code.is_some() && self.code_at.is_none() {
                    self.code_at = Some(range.start);
                }
                self.push(&text, self.style())
            }
            Event::Code(text) => self.push(&text, Style { code: true, ..self.style() }),
            Event::SoftBreak => self.push(" ", self.style()),
            Event::HardBreak => self.push("\n", Style::default()),
            Event::TaskListMarker(done) => {
                if let Some((_, marker)) = &mut self.item {
                    *marker = if done { "☑" } else { "☐" }.to_string();
                    self.task = Some(range.start);
                }
            }
            Event::Rule => self.emit(Block::Rule),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> Inline {
        Inline { text: text.into(), ..Default::default() }
    }

    #[test]
    fn links_keep_their_target() {
        let blocks = parse("Visit [main.rs:3](src/main.rs#L3) and https://example.com/a?b=1.");
        let Block::Paragraph(inline) = &blocks[0] else { panic!("{blocks:?}") };
        assert_eq!(inline.text, "Visit main.rs:3 and https://example.com/a?b=1.");
        assert_eq!(inline.links, vec![(6..15, "src/main.rs#L3".to_string())]);
        assert_eq!(bare_urls(inline), vec![(20..45, "https://example.com/a?b=1".to_string())], "the sentence-ending period is not included");
        // A URL that is already a link is not counted twice.
        let Block::Paragraph(linked) = &parse("[https://a.io](https://a.io)")[0] else { panic!() };
        assert!(bare_urls(linked).is_empty());
        let Block::Paragraph(paren) = &parse("(see http://x.io/y)")[0] else { panic!() };
        assert_eq!(bare_urls(paren)[0].1, "http://x.io/y");
    }

    #[test]
    fn paragraphs_headings_and_inline_styles() {
        let blocks = parse("# Title\n\nText **bold** and `code`,\nthen *italic*.");
        let bold = Style { bold: true, ..Default::default() };
        let code = Style { code: true, ..Default::default() };
        let italic = Style { italic: true, ..Default::default() };
        assert_eq!(
            blocks,
            vec![
                Block::Heading(1, plain("Title")),
                Block::Paragraph(Inline {
                    text: "Text bold and code, then italic.".into(),
                    runs: vec![(5..9, bold), (14..18, code), (25..31, italic)],
                    links: vec![],
                }),
            ]
        );
    }

    #[test]
    fn nested_and_numbered_lists() {
        let blocks = parse("1. one\n   - a\n   - b\n2. two\n\n- [x] done");
        let item = |depth, marker: &str, text| Block::Item { depth, marker: marker.into(), body: plain(text) };
        assert_eq!(
            blocks,
            vec![item(0, "1.", "one"), item(1, "•", "a"), item(1, "•", "b"), item(0, "2.", "two"), item(0, "☑", "done")]
        );
    }

    #[test]
    fn sources_point_into_the_markdown() {
        let md = "# A\n\n- [ ] x\n- y\n\n```rust\nfn f() {}\n```\n\n![logo](img/a.png)\n\ntext ![b](b.png) more";
        let (blocks, sources) = parse_with_sources(md);
        let starts: Vec<&str> = sources.iter().map(|s| &md[s.start..s.start + 3]).collect();
        assert_eq!(starts, ["# A", "- [", "- y", "```", "![l", "tex"]);
        assert_eq!(&md[sources[1].task.unwrap()..][..3], "[ ]");
        assert_eq!(sources[2].task, None);
        assert_eq!(&md[sources[3].code.unwrap()..][..9], "fn f() {}");
        assert_eq!(blocks[4], Block::Image { url: "img/a.png".into(), alt: "logo".into() });
        // An image in the middle of text: a link to the image.
        let Block::Paragraph(inline) = &blocks[5] else { panic!("{blocks:?}") };
        assert_eq!(inline.links, vec![(5..6, "b.png".to_string())]);
        assert_eq!(slug("Quick Start: `cargo` (v2)!"), "quick-start-cargo-v2");
    }

    #[test]
    fn code_tables_quotes_rules() {
        let blocks = parse("```rust\nfn x() {}\n```\n\n| A | B |\n|---|---|\n| 1 | `2` |\n\n> quote\n\n---");
        assert_eq!(blocks[0], Block::Code { lang: "rust".into(), text: "fn x() {}".into() });
        let Block::Table(rows) = &blocks[1] else { panic!("{blocks:?}") };
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], vec![plain("A"), plain("B")]);
        assert_eq!(rows[1][1].runs, vec![(0..1, Style { code: true, ..Default::default() })]);
        assert_eq!(blocks[2], Block::Quote(plain("quote")));
        assert_eq!(blocks[3], Block::Rule);
    }

    #[test]
    fn unfinished_stream_still_renders() {
        // Text still streaming: code block not closed yet, bold not closed yet.
        let blocks = parse("Start **set\n\n```py\nprint(1)");
        assert_eq!(blocks[0], Block::Paragraph(plain("Start **set")));
        assert_eq!(blocks[1], Block::Code { lang: "py".into(), text: "print(1)".into() });
    }
}
