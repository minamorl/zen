//! Vocabulary v1 (P0-02): the block and inline kinds a document may contain.
//!
//! The vocabulary is a closed set of typed variants, fixed by the design
//! document (section 3.3). Kinds outside v1 — `table` (deferred to v1.1),
//! `tcy` (a typesetting decision, never a document node), raw HTML / arbitrary
//! embeds, and footnotes — have no variant here and are therefore
//! unrepresentable in a [`super::value::Doc`].

/// What an embedded placeholder points at.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum EmbedKind {
    Image,
    File,
    External,
}

/// Sidecar payload of a zero-width `embed` block: information that never
/// appears in the plain text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmbedSidecar {
    pub url: String,
    pub kind: EmbedKind,
    pub alt: String,
}

/// A block kind. Blocks are laminar spans carrying a `NodeId`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BlockKind {
    Paragraph,
    Heading {
        /// 1..=6 (checked by the validator).
        level: u8,
    },
    /// Container: its children are blocks.
    Quote,
    /// Container: its children are `ListItem` blocks. Nesting of items is
    /// expressed by the items' `level`, not by nested list blocks.
    List {
        ordered: bool,
        start: Option<u64>,
    },
    ListItem {
        level: u8,
    },
    /// Verbatim plain text; no inline structure inside.
    Code {
        lang: Option<String>,
    },
    /// TeX source, held as plain text.
    Math,
    /// Zero-width block.
    Rule,
    /// Zero-width block; the payload lives in the sidecar.
    Embed {
        sidecar: EmbedSidecar,
    },
}

impl BlockKind {
    pub fn is_container(&self) -> bool {
        matches!(self, BlockKind::Quote | BlockKind::List { .. })
    }

    pub fn is_zero_width(&self) -> bool {
        matches!(self, BlockKind::Rule | BlockKind::Embed { .. })
    }
}

/// An inline kind. Inline spans form one independent set per kind; spans of
/// different kinds may partially overlap, spans of the same kind may not
/// (that is a validator invariant, resolved by normalization in later phases).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InlineKind {
    Strong,
    /// Canonical emphasis — not "italic". How emphasis is rendered
    /// (italic in horizontal Latin text, bouten in kumihan's vertical
    /// typesetting) is a renderer's decision, not stored in the document.
    Emphasis,
    Strike,
    /// Inline code; other marks do not apply inside a code span.
    Code,
    Link {
        href: String,
    },
    Wikilink {
        target: String,
    },
    /// The span covers the base text; the reading lives only in this
    /// sidecar and never in the plain text.
    Ruby {
        reading: String,
    },
    /// Inline TeX; the source is the span's plain text.
    Math,
}

impl InlineKind {
    /// Discriminant-level identity: two spans are "the same kind" for the
    /// no-overlap invariant when this returns equal values, regardless of
    /// sidecar payloads.
    pub fn discriminant(&self) -> u8 {
        match self {
            InlineKind::Strong => 0,
            InlineKind::Emphasis => 1,
            InlineKind::Strike => 2,
            InlineKind::Code => 3,
            InlineKind::Link { .. } => 4,
            InlineKind::Wikilink { .. } => 5,
            InlineKind::Ruby { .. } => 6,
            InlineKind::Math => 7,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vocabulary_v1_is_closed_and_typed() {
        // One representative per row of the design's v1 tables.
        let blocks = [
            BlockKind::Paragraph,
            BlockKind::Heading { level: 3 },
            BlockKind::Quote,
            BlockKind::List {
                ordered: true,
                start: Some(2),
            },
            BlockKind::ListItem { level: 1 },
            BlockKind::Code {
                lang: Some("rust".into()),
            },
            BlockKind::Math,
            BlockKind::Rule,
            BlockKind::Embed {
                sidecar: EmbedSidecar {
                    url: "https://example.invalid/a.png".into(),
                    kind: EmbedKind::Image,
                    alt: "a".into(),
                },
            },
        ];
        assert_eq!(blocks.iter().filter(|b| b.is_container()).count(), 2);
        assert_eq!(blocks.iter().filter(|b| b.is_zero_width()).count(), 2);

        let inlines = [
            InlineKind::Strong,
            InlineKind::Emphasis,
            InlineKind::Strike,
            InlineKind::Code,
            InlineKind::Link {
                href: "https://example.invalid".into(),
            },
            InlineKind::Wikilink {
                target: "Note".into(),
            },
            InlineKind::Ruby {
                reading: "よみ".into(),
            },
            InlineKind::Math,
        ];
        let mut discriminants: Vec<u8> = inlines.iter().map(|k| k.discriminant()).collect();
        discriminants.sort_unstable();
        discriminants.dedup();
        assert_eq!(discriminants.len(), inlines.len());
    }
}
