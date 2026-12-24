//! Semantic tokens: colors based on meaning from the language server (parameter, field, macro,
//! `mut` variable), layered on top of tree-sitter colors. Token types are mapped to standard TextMate
//! scopes, so the existing `tokenColors` of VS Code themes still apply. Small files are requested whole
//! (`full`, then `full/delta`), large files only the lines around the viewport (`range`).

use std::collections::HashMap;
use std::ops::Range;
use std::time::Duration;

use editor::Buffer;
use gpui::{Context, EntityId, Task};
use serde_json::{Value, json};

use super::Workspace;
use super::language::position;
use crate::editor_view::SemanticToken;

/// Files with this many lines or more are requested per viewport (if the server supports `range`).
const RANGE_LINES: usize = 3000;

/// Token type → TextMate scope (VS Code's default mapping, plus extra rust-analyzer types).
/// Keywords, strings, numbers, comments, and operators are not mapped: tree-sitter already
/// colors them, so their color doesn't change once the server is ready.
const TYPE_SCOPES: &[(&str, &str)] = &[
    ("namespace", "entity.name.namespace"),
    ("type", "entity.name.type"),
    ("class", "entity.name.type.class"),
    ("enum", "entity.name.type.enum"),
    ("interface", "entity.name.type.interface"),
    ("struct", "entity.name.type.struct"),
    ("trait", "entity.name.type.trait"),
    ("union", "entity.name.type.union"),
    ("typeAlias", "entity.name.type.alias"),
    ("typeParameter", "entity.name.type.parameter"),
    ("builtinType", "support.type.primitive"),
    ("parameter", "variable.parameter"),
    ("variable", "variable.other.readwrite"),
    ("property", "variable.other.property"),
    ("enumMember", "variable.other.enummember"),
    ("event", "variable.other.event"),
    ("constParameter", "variable.other.constant"),
    ("selfKeyword", "variable.language.self"),
    ("function", "entity.name.function"),
    ("method", "entity.name.function.member"),
    ("macro", "entity.name.function.macro"),
    ("decorator", "entity.name.function.decorator"),
    ("attribute", "meta.attribute"),
    ("label", "entity.name.label"),
    ("lifetime", "storage.modifier.lifetime"),
    ("boolean", "constant.language.boolean"),
    ("escapeSequence", "constant.character.escape"),
];

/// Scopes for specific modifiers, taking precedence over `TYPE_SCOPES`: (type, modifier, scope).
const MODIFIER_SCOPES: &[(&str, &str, &str)] = &[
    ("variable", "readonly", "variable.other.constant"),
    ("variable", "constant", "variable.other.constant"),
    ("property", "readonly", "variable.other.constant.property"),
    ("function", "defaultLibrary", "support.function"),
    ("method", "defaultLibrary", "support.function"),
    ("class", "defaultLibrary", "support.class"),
    ("type", "defaultLibrary", "support.type"),
    ("variable", "defaultLibrary", "support.variable"),
];

/// All scopes `scope_for` can produce, for the `EditorView` style table.
pub(crate) fn semantic_scopes() -> impl Iterator<Item = &'static str> {
    TYPE_SCOPES.iter().map(|(_, s)| *s).chain(MODIFIER_SCOPES.iter().map(|(_, _, s)| *s))
}

fn scope_for(kind: &str, modifiers: &[&str]) -> Option<&'static str> {
    MODIFIER_SCOPES
        .iter()
        .find(|(k, m, _)| *k == kind && modifiers.contains(m))
        .map(|(_, _, s)| *s)
        .or_else(|| TYPE_SCOPES.iter().find(|(k, _)| *k == kind).map(|(_, s)| *s))
}

/// `data` (five numbers per token, position relative to the previous token, UTF-16 columns) →
/// tokens with offset ranges in `buffer`. Tokens without a scope and not `mutable` are dropped.
fn decode(buffer: &Buffer, legend: &Value, data: &[u32]) -> Vec<SemanticToken> {
    let names = |key: &str| -> Vec<&str> { legend[key].as_array().into_iter().flatten().map(|v| v.as_str().unwrap_or("")).collect() };
    let (types, modifiers) = (names("tokenTypes"), names("tokenModifiers"));
    let lines = buffer.len_lines();
    let (mut line, mut start) = (0, 0);
    let mut out = Vec::new();
    for t in data.as_chunks::<5>().0 {
        let (dl, ds, len) = (t[0] as usize, t[1] as usize, t[2] as usize);
        line += dl;
        start = if dl > 0 { ds } else { start + ds };
        if line >= lines {
            break;
        }
        let kind = types.get(t[3] as usize).copied().unwrap_or("");
        let mods: Vec<&str> = (0..modifiers.len()).filter(|i| t[4] >> i & 1 == 1).map(|i| modifiers[i]).collect();
        let scope = scope_for(kind, &mods);
        let mutable = mods.contains(&"mutable");
        if scope.is_none() && !mutable {
            continue;
        }
        let a = buffer.offset_from_utf16(line, start);
        let b = buffer.offset_from_utf16(line, start + len);
        if b > a {
            out.push(SemanticToken { range: a..b, scope, mutable });
        }
    }
    out
}

/// Apply `SemanticTokensEdit[]` (`start`, `deleteCount`, `data`) to the old `data`.
fn apply_delta(data: &mut Vec<u32>, edits: &Value) {
    let mut edits: Vec<&Value> = edits.as_array().into_iter().flatten().collect();
    edits.sort_by_key(|e| e["start"].as_u64().unwrap_or(0));
    // From the back, so earlier edit indices stay valid.
    for e in edits.into_iter().rev() {
        let start = (e["start"].as_u64().unwrap_or(0) as usize).min(data.len());
        let end = (start + e["deleteCount"].as_u64().unwrap_or(0) as usize).min(data.len());
        data.splice(start..end, numbers(&e["data"]));
    }
}

fn numbers(v: &Value) -> Vec<u32> {
    v.as_array().into_iter().flatten().filter_map(|n| n.as_u64()).map(|n| n as u32).collect()
}

/// Line range that needs requesting: `None` if the previous request (`asked`: version and
/// range) already covers `visible` at `version`. The new range extends by the height of `visible`
/// up and down, so short scrolls don't trigger a request.
pub(super) fn viewport_request(asked: Option<&(u64, Range<usize>)>, version: u64, visible: Range<usize>, lines: usize) -> Option<Range<usize>> {
    if asked.is_some_and(|(v, r)| *v == version && r.start <= visible.start && visible.end <= r.end) {
        return None;
    }
    let margin = visible.len();
    Some(visible.start.saturating_sub(margin)..(visible.end + margin).min(lines))
}

/// Semantic tokens state of one view.
#[derive(Default)]
pub(super) struct SemanticState {
    /// Text version and line range already requested.
    asked: Option<(u64, Range<usize>)>,
    /// Last `full` result: base for the next `full/delta`.
    result_id: Option<String>,
    data: Vec<u32>,
    task: Option<Task<()>>,
}

impl Workspace {
    /// Semantic tokens for the editor shown in each pane, requested 200 ms after the text
    /// stops changing or the viewport (large file) moves out of the requested range.
    pub(super) fn sync_semantic(&mut self, cx: &mut Context<Self>) {
        let views = self.shown_views();
        self.lsp.semantic.retain(|id, _| views.iter().any(|v| v.entity_id() == *id));
        for view in views {
            let enabled = view.read(cx).settings().semantic_highlighting_enabled(self.theme.semantic_highlighting);
            let Some(caps) = self.server_for(&view, Some("semanticTokensProvider"), cx).and_then(|s| s.client.capabilities()) else { continue };
            let provider = caps["semanticTokensProvider"].clone();
            let id = view.entity_id();
            let (version, lines, visible) = {
                let v = view.read(cx);
                (v.editor.version(), v.editor.buffer().len_lines(), v.visible_lines(cx))
            };
            let state = self.lsp.semantic.entry(id).or_default();
            if !enabled || !provider.is_object() {
                if state.asked.take().is_some() || !state.data.is_empty() {
                    *state = SemanticState::default();
                    view.update(cx, |v, cx| v.set_semantic(Vec::new(), Buffer::from_text(""), 0, cx));
                }
                continue;
            }
            let truthy = |v: &Value| v.as_bool().unwrap_or(v.is_object());
            let ranged = truthy(&provider["range"]) && (lines >= RANGE_LINES || !truthy(&provider["full"]));
            let visible = if ranged { visible } else { 0..lines };
            let Some(want) = viewport_request(state.asked.as_ref(), version, visible, lines) else { continue };
            let want = if ranged { want } else { 0..lines };
            state.asked = Some((version, want.clone()));
            let delta = !ranged && truthy(&provider["full"]["delta"]);
            let (method, extra) = match (&state.result_id, ranged) {
                (_, true) => ("textDocument/semanticTokens/range", Value::Null),
                (Some(prev), false) if delta => ("textDocument/semanticTokens/full/delta", json!({"previousResultId": prev})),
                _ => ("textDocument/semanticTokens/full", json!({})),
            };
            let weak = view.downgrade();
            let legend = provider["legend"].clone();
            state.task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let request = this.update(cx, |this, cx| {
                    let view = weak.upgrade()?;
                    let base = view.read(cx).editor.buffer().clone();
                    let extra = match extra {
                        Value::Null => {
                            let end = if want.end >= base.len_lines() { base.len_chars() } else { base.line_start(want.end) };
                            json!({"range": {"start": position(&base, base.line_start(want.start)), "end": position(&base, end)}})
                        }
                        extra => extra,
                    };
                    Some((this.lsp_request(&view, method, extra, None, cx)?, base))
                });
                let Ok(Some((request, base))) = request else { return };
                let result = request.await;
                this.update(cx, |this, cx| {
                    let Some(state) = this.lsp.semantic.get_mut(&id) else { return };
                    let result = match result {
                        Ok(r) if !r.is_null() => r,
                        // Server still analyzing: request the whole thing again (via the delay above). Other
                        // errors (e.g. old `resultId` rejected): next time without delta.
                        Err(e) if lsp::ResponseError::is_retryable(&e) => {
                            state.asked = None;
                            state.result_id = None;
                            return cx.notify();
                        }
                        _ => {
                            state.result_id = None;
                            return;
                        }
                    };
                    match result.get("edits") {
                        Some(edits) => apply_delta(&mut state.data, edits),
                        None => state.data = numbers(&result["data"]),
                    }
                    state.result_id = result["resultId"].as_str().filter(|_| !ranged).map(str::to_string);
                    let tokens = decode(&base, &legend, &state.data);
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |v, cx| v.set_semantic(tokens, base, version, cx));
                    }
                })
                .ok();
            }));
        }
    }

    /// `workspace/semanticTokens/refresh`: request everything again (whole, without delta).
    pub(super) fn refresh_semantic(&mut self, cx: &mut Context<Self>) {
        for state in self.lsp.semantic.values_mut() {
            state.asked = None;
            state.result_id = None;
        }
        cx.notify();
    }
}

/// Map of view id → state, stored in `Lsp`.
pub(super) type SemanticViews = HashMap<EntityId, SemanticState>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_relative_tokens_and_deltas() {
        let buffer = Buffer::from_text("let mut x = 1;\nfoo(x);");
        let legend = json!({"tokenTypes": ["variable", "function", "keyword"], "tokenModifiers": ["declaration", "mutable"]});
        // `x` (variable, declaration|mutable), `foo` (function), `x` (variable), `let` keyword dropped.
        let mut data = vec![0, 0, 3, 2, 0, 0, 8, 1, 0, 3, 1, 0, 3, 1, 0, 0, 4, 1, 0, 0];
        let tokens = decode(&buffer, &legend, &data);
        let got: Vec<_> = tokens.iter().map(|t| (t.range.clone(), t.scope, t.mutable)).collect();
        assert_eq!(
            got,
            [
                (8..9, Some("variable.other.readwrite"), true),
                (15..18, Some("entity.name.function"), false),
                (19..20, Some("variable.other.readwrite"), false),
            ]
        );
        // Delta: replace the last token (indices 15..20) with modifier `mutable`.
        apply_delta(&mut data, &json!([{"start": 19, "deleteCount": 1, "data": [2]}]));
        assert!(decode(&buffer, &legend, &data)[2].mutable);
        apply_delta(&mut data, &json!([{"start": 0, "deleteCount": 5}]));
        assert_eq!(data.len(), 15);

        assert_eq!(scope_for("variable", &["readonly"]), Some("variable.other.constant"));
        assert_eq!(scope_for("keyword", &[]), None);
        assert!(semantic_scopes().any(|s| s == "entity.name.function.macro"));
    }

    #[test]
    fn viewport_requests_only_when_uncovered() {
        assert_eq!(viewport_request(None, 1, 100..140, 1000), Some(60..180));
        let asked = (1, 60..180);
        assert_eq!(viewport_request(Some(&asked), 1, 110..150, 1000), None, "still covered");
        assert_eq!(viewport_request(Some(&asked), 2, 110..150, 1000), Some(70..190), "text changed");
        assert_eq!(viewport_request(Some(&asked), 1, 170..210, 200), Some(130..200), "clipped at the end of the document");
    }
}
