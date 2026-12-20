//! The minimal Markdown projection pair and the round-trip fixed-point law
//! (Phase 0 core; the full importer/exporter is Phase 2).
//!
//! The round-trip law is not a property of two functions in the abstract.
//! It is a **commit invariant on the document state space** (Root commit
//! discipline, adopted 2026-12-20 23:56): a document may be committed only
//! if it is a fixed point of round-trip normalization,
//! `fromMarkdown(toMarkdown(d)) == d`, over the exported part of the
//! document (text and structure; `NodeId`s and `Meta` are not exported, so
//! the comparison is structural — see [`structurally_equal`]). Documents
//! that would lose information in the projection — e.g. a wikilink whose
//! visible text differs from its target, or partially overlapping inline
//! spans that canonical Markdown cannot represent — are identified
//! mechanically by this gate as "not a fixed point", and the loss catalogue
//! of Phase 2 is derived from exactly this invariant.
//!
//! Canonical form notes for the core syntax:
//! - blocks are separated by a blank line at the top level;
//! - an embed block is written `![alt](url)` for images and
//!   `[alt](url "embed:file")` / `[alt](url "embed:external")` for the
//!   other kinds, so the sidecar kind survives the projection;
//! - ruby is written `｜base《reading》`; the reading itself never enters
//!   the plain text;
//! - literal marker characters in plain text are backslash-escaped by the
//!   exporter and unescaped by the importer.

use super::coord::{scalar_len, scalar_slice, ScalarPos};
use super::node_id::NodeIdAllocator;
use super::span::{BlockSpan, InlineSpan};
use super::value::{Doc, Meta, Structure};
use super::vocab::{BlockKind, EmbedKind, EmbedSidecar, InlineKind};
use std::fmt;

/// A failure of the minimal Markdown parser (unterminated fence, etc.).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "markdown parse error: {}", self.0)
    }
}

impl std::error::Error for ParseError {}

// ---------------------------------------------------------------------------
// Export: Doc -> Markdown
// ---------------------------------------------------------------------------

fn open_marker(kind: &InlineKind) -> &'static str {
    match kind {
        InlineKind::Strong => "**",
        InlineKind::Emphasis => "*",
        InlineKind::Strike => "~~",
        InlineKind::Code => "`",
        InlineKind::Link { .. } => "[",
        InlineKind::Wikilink { .. } => "[[",
        InlineKind::Ruby { .. } => "｜",
        InlineKind::Math => "$",
    }
}

fn close_marker(kind: &InlineKind) -> String {
    match kind {
        InlineKind::Strong => "**".to_string(),
        InlineKind::Emphasis => "*".to_string(),
        InlineKind::Strike => "~~".to_string(),
        InlineKind::Code => "`".to_string(),
        InlineKind::Link { href } => format!("]({href})"),
        InlineKind::Wikilink { .. } => "]]".to_string(),
        InlineKind::Ruby { reading } => format!("《{reading}》"),
        InlineKind::Math => "$".to_string(),
    }
}

fn escape_char(c: char, out: &mut String) {
    if matches!(c, '\\' | '*' | '`' | '[' | ']' | '｜' | '$' | '~') {
        out.push('\\');
    }
    out.push(c);
}

fn render_inline(doc: &Doc, block: &BlockSpan) -> String {
    let body = scalar_slice(&doc.text, block.start, block.end);
    let chars: Vec<char> = body.chars().collect();
    let mut spans: Vec<&InlineSpan> = doc
        .structure
        .inlines
        .iter()
        .filter(|s| block.start <= s.start && s.end <= block.end)
        .collect();
    // Open order: earlier start first; at the same start, the wider span
    // (outer) first.
    spans.sort_by_key(|s| {
        (
            s.start.offset() - block.start.offset(),
            std::cmp::Reverse(s.end.offset()),
            s.kind.discriminant(),
        )
    });
    let base = block.start.offset();
    let mut out = String::new();
    let mut open_stack: Vec<&InlineSpan> = Vec::new();
    for pos in 0..=chars.len() {
        // Close spans ending here, innermost (latest start) first.
        let mut closing: Vec<&InlineSpan> = spans
            .iter()
            .copied()
            .filter(|s| s.end.offset() - base == pos)
            .collect();
        closing.sort_by_key(|s| {
            (
                std::cmp::Reverse(s.start.offset()),
                s.end.offset(),
                std::cmp::Reverse(s.kind.discriminant()),
            )
        });
        for span in &closing {
            out.push_str(&close_marker(&span.kind));
            open_stack.retain(|o| !std::ptr::eq(*o, *span));
        }
        // Open spans starting here, in sorted (outer-first) order.
        for span in spans
            .iter()
            .copied()
            .filter(|s| s.start.offset() - base == pos)
        {
            out.push_str(open_marker(&span.kind));
            open_stack.push(span);
            if span.is_empty() {
                out.push_str(&close_marker(&span.kind));
                open_stack.pop();
            }
        }
        if pos < chars.len() {
            let verbatim = open_stack
                .iter()
                .any(|s| matches!(s.kind, InlineKind::Code | InlineKind::Math));
            if verbatim {
                out.push(chars[pos]);
            } else {
                escape_char(chars[pos], &mut out);
            }
        }
    }
    out
}

fn render_block(doc: &Doc, block: &BlockSpan) -> String {
    match &block.kind {
        BlockKind::Paragraph => render_inline(doc, block),
        BlockKind::Heading { level } => {
            format!(
                "{} {}",
                "#".repeat(*level as usize),
                render_inline(doc, block)
            )
        }
        BlockKind::Quote => {
            let inner = render_sequence(doc, &doc.children_of(block), "\n");
            inner
                .lines()
                .map(|line| {
                    if line.is_empty() {
                        ">".to_string()
                    } else {
                        format!("> {line}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        BlockKind::List { ordered, start } => {
            let children = doc.children_of(block);
            children
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    let level = match item.kind {
                        BlockKind::ListItem { level } => level,
                        _ => 0,
                    };
                    let marker = if *ordered {
                        format!("{}.", start.unwrap_or(1) + i as u64)
                    } else {
                        "-".to_string()
                    };
                    format!(
                        "{}{} {}",
                        "  ".repeat(level as usize),
                        marker,
                        render_inline(doc, item)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
        BlockKind::ListItem { .. } => render_inline(doc, block),
        BlockKind::Code { lang } => {
            let body = scalar_slice(&doc.text, block.start, block.end);
            format!("```{}\n{}\n```", lang.as_deref().unwrap_or(""), body)
        }
        BlockKind::Math => {
            let body = scalar_slice(&doc.text, block.start, block.end);
            format!("$$\n{}\n$$", body)
        }
        BlockKind::Rule => "---".to_string(),
        BlockKind::Embed { sidecar } => match sidecar.kind {
            EmbedKind::Image => format!("![{}]({})", sidecar.alt, sidecar.url),
            EmbedKind::File => format!("[{}]({} \"embed:file\")", sidecar.alt, sidecar.url),
            EmbedKind::External => {
                format!("[{}]({} \"embed:external\")", sidecar.alt, sidecar.url)
            }
        },
    }
}

fn render_sequence(doc: &Doc, siblings: &[&BlockSpan], separator: &str) -> String {
    siblings
        .iter()
        .map(|b| render_block(doc, b))
        .collect::<Vec<_>>()
        .join(separator)
}

/// `toMarkdown`: the deterministic serialization of a document's exported
/// part.
pub fn to_markdown(doc: &Doc) -> String {
    render_sequence(doc, &doc.top_level_blocks(), "\n\n")
}

// ---------------------------------------------------------------------------
// Import: Markdown -> Doc (minimal core)
// ---------------------------------------------------------------------------

struct Builder {
    chars: Vec<char>,
    blocks: Vec<BlockSpan>,
    inlines: Vec<InlineSpan>,
    allocator: NodeIdAllocator,
}

impl Builder {
    fn new() -> Self {
        Self {
            chars: Vec::new(),
            blocks: Vec::new(),
            inlines: Vec::new(),
            allocator: NodeIdAllocator::new(),
        }
    }

    fn len(&self) -> usize {
        self.chars.len()
    }

    fn push_text(&mut self, text: &str) {
        self.chars.extend(text.chars());
    }

    fn push_block(&mut self, kind: BlockKind, start: usize, end: usize) -> BlockSpan {
        let span = BlockSpan {
            node: self.allocator.allocate(),
            kind,
            start: ScalarPos(start),
            end: ScalarPos(end),
        };
        self.blocks.push(span.clone());
        span
    }

    /// Parses inline markup, appends the resulting plain text, and records
    /// the inline spans. Returns the (start, end) of the appended text.
    fn append_inline(&mut self, source: &str) -> (usize, usize) {
        let (plain, spans) = parse_inline(source);
        let start = self.len();
        self.push_text(&plain);
        for span in spans {
            self.inlines.push(InlineSpan {
                kind: span.kind,
                start: ScalarPos(start + span.start.offset()),
                end: ScalarPos(start + span.end.offset()),
            });
        }
        (start, self.len())
    }

    fn finish(self) -> Doc {
        Doc::new(
            self.chars.into_iter().collect(),
            Structure {
                blocks: self.blocks,
                inlines: self.inlines,
            },
            Meta::default(),
        )
    }
}

fn starts_with(chars: &[char], pos: usize, pat: &str) -> bool {
    let pat: Vec<char> = pat.chars().collect();
    chars.len() - pos >= pat.len() && chars[pos..pos + pat.len()] == pat[..]
}

fn find_subslice(chars: &[char], from: usize, pat: &str) -> Option<usize> {
    let pat: Vec<char> = pat.chars().collect();
    if pat.is_empty() || chars.len() < pat.len() {
        return None;
    }
    (from..=chars.len() - pat.len()).find(|&i| chars[i..i + pat.len()] == pat[..])
}

struct Segment {
    plain: String,
    spans: Vec<InlineSpan>,
    next: usize,
    found_stop: bool,
}

fn push_lit(plain: &mut String, plain_len: &mut usize, c: char) {
    plain.push(c);
    *plain_len += 1;
}

fn relative_span(kind: InlineKind, start: usize, end: usize) -> InlineSpan {
    InlineSpan {
        kind,
        start: ScalarPos(start),
        end: ScalarPos(end),
    }
}

/// Recursive-descent inline parser over canonical markup. Unterminated
/// constructs degrade to literal text (such input is simply not canonical;
/// the fixed-point gate, not the parser, judges documents).
fn parse_segment(chars: &[char], mut pos: usize, stop: Option<&str>) -> Segment {
    let mut plain = String::new();
    let mut spans: Vec<InlineSpan> = Vec::new();
    let mut plain_len = 0usize;
    while pos < chars.len() {
        // Stop token — except that a single-'*' stop does not fire on a
        // '**' that opens a nested strong span.
        if let Some(stop) = stop {
            let strong_exception = stop == "*" && starts_with(chars, pos, "**");
            if !strong_exception && starts_with(chars, pos, stop) {
                return Segment {
                    plain,
                    spans,
                    next: pos + stop.chars().count(),
                    found_stop: true,
                };
            }
        }
        if chars[pos] == '\\' && pos + 1 < chars.len() {
            push_lit(&mut plain, &mut plain_len, chars[pos + 1]);
            pos += 2;
            continue;
        }
        if starts_with(chars, pos, "**") || starts_with(chars, pos, "~~") {
            let (marker, kind) = if starts_with(chars, pos, "**") {
                ("**", InlineKind::Strong)
            } else {
                ("~~", InlineKind::Strike)
            };
            let inner = parse_segment(chars, pos + 2, Some(marker));
            if inner.found_stop {
                let start = plain_len;
                plain.push_str(&inner.plain);
                for s in inner.spans {
                    spans.push(relative_span(
                        s.kind,
                        start + s.start.offset(),
                        start + s.end.offset(),
                    ));
                }
                plain_len += scalar_len(&inner.plain);
                spans.push(relative_span(kind, start, plain_len));
                pos = inner.next;
                continue;
            }
        }
        if starts_with(chars, pos, "[[") {
            if let Some(close) = find_subslice(chars, pos + 2, "]]") {
                let target: String = chars[pos + 2..close].iter().collect();
                let start = plain_len;
                plain.push_str(&target);
                plain_len += scalar_len(&target);
                spans.push(relative_span(
                    InlineKind::Wikilink { target },
                    start,
                    plain_len,
                ));
                pos = close + 2;
                continue;
            }
        }
        if chars[pos] == '[' {
            let inner = parse_segment(chars, pos + 1, Some("]"));
            if inner.found_stop && inner.next < chars.len() && chars[inner.next] == '(' {
                if let Some(close) = find_subslice(chars, inner.next + 1, ")") {
                    let href: String = chars[inner.next + 1..close].iter().collect();
                    let start = plain_len;
                    plain.push_str(&inner.plain);
                    for s in inner.spans {
                        spans.push(relative_span(
                            s.kind,
                            start + s.start.offset(),
                            start + s.end.offset(),
                        ));
                    }
                    plain_len += scalar_len(&inner.plain);
                    spans.push(relative_span(InlineKind::Link { href }, start, plain_len));
                    pos = close + 1;
                    continue;
                }
            }
            push_lit(&mut plain, &mut plain_len, '[');
            pos += 1;
            continue;
        }
        if chars[pos] == '`' {
            if let Some(close) = find_subslice(chars, pos + 1, "`") {
                let content: String = chars[pos + 1..close].iter().collect();
                let start = plain_len;
                plain.push_str(&content);
                plain_len += scalar_len(&content);
                spans.push(relative_span(InlineKind::Code, start, plain_len));
                pos = close + 1;
                continue;
            }
        }
        if chars[pos] == '｜' {
            let inner = parse_segment(chars, pos + 1, Some("《"));
            if inner.found_stop {
                if let Some(close) = find_subslice(chars, inner.next, "》") {
                    let reading: String = chars[inner.next..close].iter().collect();
                    let start = plain_len;
                    plain.push_str(&inner.plain);
                    for s in inner.spans {
                        spans.push(relative_span(
                            s.kind,
                            start + s.start.offset(),
                            start + s.end.offset(),
                        ));
                    }
                    plain_len += scalar_len(&inner.plain);
                    spans.push(relative_span(
                        InlineKind::Ruby { reading },
                        start,
                        plain_len,
                    ));
                    pos = close + 1;
                    continue;
                }
            }
            push_lit(&mut plain, &mut plain_len, '｜');
            pos += 1;
            continue;
        }
        if chars[pos] == '$' {
            if let Some(close) = find_subslice(chars, pos + 1, "$") {
                let content: String = chars[pos + 1..close].iter().collect();
                let start = plain_len;
                plain.push_str(&content);
                plain_len += scalar_len(&content);
                spans.push(relative_span(InlineKind::Math, start, plain_len));
                pos = close + 1;
                continue;
            }
        }
        if chars[pos] == '*' {
            let inner = parse_segment(chars, pos + 1, Some("*"));
            if inner.found_stop {
                let start = plain_len;
                plain.push_str(&inner.plain);
                for s in inner.spans {
                    spans.push(relative_span(
                        s.kind,
                        start + s.start.offset(),
                        start + s.end.offset(),
                    ));
                }
                plain_len += scalar_len(&inner.plain);
                spans.push(relative_span(InlineKind::Emphasis, start, plain_len));
                pos = inner.next;
                continue;
            }
        }
        push_lit(&mut plain, &mut plain_len, chars[pos]);
        pos += 1;
    }
    Segment {
        plain,
        spans,
        next: pos,
        found_stop: false,
    }
}

fn parse_inline(source: &str) -> (String, Vec<InlineSpan>) {
    let chars: Vec<char> = source.chars().collect();
    let segment = parse_segment(&chars, 0, None);
    (segment.plain, segment.spans)
}

fn parse_embed_line(line: &str) -> Option<EmbedSidecar> {
    if let Some(rest) = line.strip_prefix("![") {
        let (alt, rest) = rest.split_once("](")?;
        let url = rest.strip_suffix(')')?;
        return Some(EmbedSidecar {
            url: url.to_string(),
            kind: EmbedKind::Image,
            alt: alt.to_string(),
        });
    }
    if let Some(rest) = line.strip_prefix('[') {
        let (alt, rest) = rest.split_once("](")?;
        let inner = rest.strip_suffix(')')?;
        for (suffix, kind) in [
            (" \"embed:file\"", EmbedKind::File),
            (" \"embed:external\"", EmbedKind::External),
        ] {
            if let Some(url) = inner.strip_suffix(suffix) {
                return Some(EmbedSidecar {
                    url: url.to_string(),
                    kind,
                    alt: alt.to_string(),
                });
            }
        }
    }
    None
}

fn parse_list_item(line: &str) -> Option<(u8, bool, u64, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let level = (indent / 2) as u8;
    let rest = &line[indent..];
    if let Some(content) = rest.strip_prefix("- ") {
        return Some((level, false, 1, content));
    }
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() {
        if let Some(content) = rest[digits.len()..].strip_prefix(". ") {
            return Some((level, true, digits.parse().ok()?, content));
        }
    }
    None
}

fn heading_level(line: &str) -> Option<(u8, &str)> {
    let hashes = line.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if let Some(content) = rest.strip_prefix(' ') {
            return Some((hashes as u8, content));
        }
        if rest.is_empty() {
            return Some((hashes as u8, ""));
        }
    }
    None
}

fn starts_block(line: &str) -> bool {
    line.starts_with("```")
        || line == "$$"
        || line == "---"
        || line.starts_with('>')
        || heading_level(line).is_some()
        || parse_list_item(line).is_some()
        || parse_embed_line(line).is_some()
}

/// Parses one sibling sequence of blocks from `lines`, appending to the
/// builder. Sibling separators follow the partition invariant: a `\n`
/// terminator is appended before a block exactly when the previous sibling
/// was not zero-width.
fn parse_sequence(builder: &mut Builder, lines: &[&str]) -> Result<(), ParseError> {
    let mut i = 0usize;
    let mut previous_zero_width = true; // first sibling: no separator
    while i < lines.len() {
        let line = lines[i];
        if line.trim().is_empty() {
            i += 1;
            continue;
        }
        if !previous_zero_width {
            builder.push_text("\n");
        }
        if let Some(rest) = line.strip_prefix("```") {
            let lang = {
                let trimmed = rest.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            };
            let mut body_lines: Vec<&str> = Vec::new();
            i += 1;
            let mut closed = false;
            while i < lines.len() {
                if lines[i].starts_with("```") {
                    closed = true;
                    i += 1;
                    break;
                }
                body_lines.push(lines[i]);
                i += 1;
            }
            if !closed {
                return Err(ParseError("unterminated code fence".into()));
            }
            let start = builder.len();
            builder.push_text(&body_lines.join("\n"));
            let end = builder.len();
            builder.push_block(BlockKind::Code { lang }, start, end);
            previous_zero_width = false;
            continue;
        }
        if line == "$$" {
            let mut body_lines: Vec<&str> = Vec::new();
            i += 1;
            let mut closed = false;
            while i < lines.len() {
                if lines[i] == "$$" {
                    closed = true;
                    i += 1;
                    break;
                }
                body_lines.push(lines[i]);
                i += 1;
            }
            if !closed {
                return Err(ParseError("unterminated math block".into()));
            }
            let start = builder.len();
            builder.push_text(&body_lines.join("\n"));
            let end = builder.len();
            builder.push_block(BlockKind::Math, start, end);
            previous_zero_width = false;
            continue;
        }
        if line == "---" {
            let at = builder.len();
            builder.push_block(BlockKind::Rule, at, at);
            previous_zero_width = true;
            i += 1;
            continue;
        }
        if let Some(sidecar) = parse_embed_line(line) {
            let at = builder.len();
            builder.push_block(BlockKind::Embed { sidecar }, at, at);
            previous_zero_width = true;
            i += 1;
            continue;
        }
        if line.starts_with('>') {
            let mut inner_lines: Vec<&str> = Vec::new();
            while i < lines.len() && lines[i].starts_with('>') {
                let stripped = lines[i]
                    .strip_prefix("> ")
                    .or_else(|| lines[i].strip_prefix('>'))
                    .unwrap_or("");
                inner_lines.push(stripped);
                i += 1;
            }
            let start = builder.len();
            parse_sequence(builder, &inner_lines)?;
            let end = builder.len();
            builder.push_block(BlockKind::Quote, start, end);
            previous_zero_width = false;
            continue;
        }
        if let Some((level, ordered, number, _)) = parse_list_item(line) {
            let start = builder.len();
            let mut first = true;
            while i < lines.len() {
                let Some((item_level, _, _, content)) = parse_list_item(lines[i]) else {
                    break;
                };
                if !first {
                    builder.push_text("\n");
                }
                first = false;
                let (item_start, item_end) = builder.append_inline(content);
                builder.push_block(
                    BlockKind::ListItem { level: item_level },
                    item_start,
                    item_end,
                );
                i += 1;
            }
            let end = builder.len();
            builder.push_block(
                BlockKind::List {
                    ordered,
                    start: ordered.then_some(number),
                },
                start,
                end,
            );
            let _ = level;
            previous_zero_width = false;
            continue;
        }
        if let Some((level, content)) = heading_level(line) {
            let (start, end) = builder.append_inline(content);
            builder.push_block(BlockKind::Heading { level }, start, end);
            previous_zero_width = false;
            i += 1;
            continue;
        }
        // Paragraph: gather lines until a blank line or another block.
        let mut paragraph_lines: Vec<&str> = vec![line];
        i += 1;
        while i < lines.len() && !lines[i].trim().is_empty() && !starts_block(lines[i]) {
            paragraph_lines.push(lines[i]);
            i += 1;
        }
        let (start, end) = builder.append_inline(&paragraph_lines.join("\n"));
        builder.push_block(BlockKind::Paragraph, start, end);
        previous_zero_width = false;
    }
    Ok(())
}

/// `fromMarkdown` (minimal core): parses canonical Markdown into a document
/// with fresh NodeIds.
pub fn from_markdown(source: &str) -> Result<Doc, ParseError> {
    let lines: Vec<&str> = source.lines().collect();
    let mut builder = Builder::new();
    parse_sequence(&mut builder, &lines)?;
    Ok(builder.finish())
}

// ---------------------------------------------------------------------------
// The fixed-point law (commit invariant)
// ---------------------------------------------------------------------------

/// Structural equality of the exported part: text, block kinds/attrs/spans
/// and inline kinds/sidecars/spans. NodeIds and Meta are not exported and
/// are excluded.
pub fn structurally_equal(a: &Doc, b: &Doc) -> bool {
    if a.text != b.text {
        return false;
    }
    let mut blocks_a: Vec<_> = a
        .structure
        .blocks
        .iter()
        .map(|b| (&b.kind, b.start, b.end))
        .collect();
    let mut blocks_b: Vec<_> = b
        .structure
        .blocks
        .iter()
        .map(|b| (&b.kind, b.start, b.end))
        .collect();
    blocks_a.sort_by_key(|(_, s, e)| (*s, *e));
    blocks_b.sort_by_key(|(_, s, e)| (*s, *e));
    if blocks_a != blocks_b {
        return false;
    }
    let mut inlines_a: Vec<_> = a
        .structure
        .inlines
        .iter()
        .map(|s| (&s.kind, s.start, s.end))
        .collect();
    let mut inlines_b: Vec<_> = b
        .structure
        .inlines
        .iter()
        .map(|s| (&s.kind, s.start, s.end))
        .collect();
    inlines_a.sort_by_key(|(_, s, e)| (*s, *e));
    inlines_b.sort_by_key(|(_, s, e)| (*s, *e));
    inlines_a == inlines_b
}

/// Round-trip normalization: `fromMarkdown ∘ toMarkdown`.
pub fn roundtrip_normalize(doc: &Doc) -> Result<Doc, ParseError> {
    from_markdown(&to_markdown(doc))
}

/// The fixed-point law: `fromMarkdown(toMarkdown(d)) == d` over the
/// exported part.
pub fn is_roundtrip_fixed_point(doc: &Doc) -> bool {
    match roundtrip_normalize(doc) {
        Ok(normalized) => structurally_equal(doc, &normalized),
        Err(_) => false,
    }
}

/// The commit gate (Root commit discipline): a document is committable
/// exactly when it satisfies the structural invariants **and** is a
/// round-trip fixed point.
pub fn committable(doc: &Doc) -> bool {
    doc.validate().is_ok() && is_roundtrip_fixed_point(doc)
}

/// `canonicalize(m) = toMarkdown(fromMarkdown(m))`: Markdown-side
/// normalization, the right-hand law of design section 1.2.
pub fn canonicalize(source: &str) -> Result<String, ParseError> {
    Ok(to_markdown(&from_markdown(source)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::doc::value::block;
    use crate::editor::doc::vocab::InlineKind;

    const CANONICAL: &[&str] = &[
        "# 見出し\n\nhello **world** and *emphasis*",
        "plain paragraph",
        "a ~~strike~~, `code`, $x^2$, [site](https://example.invalid), [[Note]]",
        "｜漢字《かんじ》を読む",
        "> quoted words\n> second line",
        "- one\n- two\n  - nested",
        "1. first\n2. second",
        "```rust\nfn main() {}\n```",
        "$$\nx^2 + y^2\n$$",
        "before\n\n---\n\nafter",
        "before\n\n![alt text](https://example.invalid/a.png)\n\nafter",
        "before\n\n[file](https://example.invalid/f \"embed:file\")\n\nafter",
    ];

    #[test]
    fn canonical_markdown_is_a_fixed_point() {
        for source in CANONICAL {
            let doc = from_markdown(source).unwrap();
            assert!(doc.validate().is_ok(), "validate failed for {source:?}");
            assert_eq!(
                to_markdown(&doc),
                *source,
                "canonical form drifted for {source:?}"
            );
            assert!(
                is_roundtrip_fixed_point(&doc),
                "not a fixed point: {source:?}"
            );
            assert!(committable(&doc), "not committable: {source:?}");
        }
    }

    #[test]
    fn hand_built_doc_fixed_point() {
        // text "hello world", strong over "world".
        let doc = Doc::new(
            "hello world".to_string(),
            Structure {
                blocks: vec![block(1, BlockKind::Paragraph, 0, 11)],
                inlines: vec![InlineSpan {
                    kind: InlineKind::Strong,
                    start: ScalarPos(6),
                    end: ScalarPos(11),
                }],
            },
            Meta::default(),
        );
        assert_eq!(to_markdown(&doc), "hello **world**");
        assert!(committable(&doc));
    }

    #[test]
    fn non_fixed_point_is_identified_by_the_gate() {
        // A wikilink whose visible text differs from its target cannot be
        // represented in the projection: the round trip rewrites the
        // target, so the document is not a fixed point and not committable.
        let doc = Doc::new(
            "see here".to_string(),
            Structure {
                blocks: vec![block(1, BlockKind::Paragraph, 0, 8)],
                inlines: vec![InlineSpan {
                    kind: InlineKind::Wikilink {
                        target: "OtherNote".into(),
                    },
                    start: ScalarPos(4),
                    end: ScalarPos(8),
                }],
            },
            Meta::default(),
        );
        assert!(doc.validate().is_ok());
        assert!(!is_roundtrip_fixed_point(&doc));
        assert!(!committable(&doc));
    }

    #[test]
    fn markdown_side_law_is_normalization_not_identity() {
        // Extra blank lines and a renumbered list collapse to canonical form.
        let messy = "# Title\n\n\n\n1. a\n7. b\n";
        let canonical = canonicalize(messy).unwrap();
        assert_eq!(canonical, "# Title\n\n1. a\n2. b");
        assert_eq!(canonicalize(&canonical).unwrap(), canonical);
    }

    #[test]
    fn literal_marker_characters_survive_via_escaping() {
        let doc = from_markdown("2 \\* 3 = 6").unwrap();
        assert_eq!(doc.text, "2 * 3 = 6");
        assert!(committable(&doc));
    }

    #[test]
    fn unterminated_fence_is_an_error() {
        assert!(from_markdown("```rust\nfn main() {}").is_err());
    }
}
