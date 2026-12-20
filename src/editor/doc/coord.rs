//! Coordinate boundary (P0-01).
//!
//! The document layer's public coordinates are Unicode scalar offsets, the
//! same coordinate system as zen's value layer (`crate::Edit` / `crate::Mark`).
//! Byte offsets exist only inside this module: every conversion between a
//! scalar offset and a byte offset (in particular a workspace
//! [`ByteSpan`]) goes through the functions here, so no byte offset ever
//! appears in a document-layer public type.

use crate::editor::text::span::{ByteSpan, SpanError};
use crate::editor::text::utf8::Text;

/// A position in a text, counted in Unicode scalar values from the start.
///
/// This is the document layer's only position type. It deliberately has no
/// byte-based constructor: bytes enter and leave through this module's
/// conversion functions only.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ScalarPos(pub usize);

impl ScalarPos {
    pub fn new(offset: usize) -> Self {
        Self(offset)
    }
    pub fn offset(self) -> usize {
        self.0
    }
}

/// Number of Unicode scalar values in `text`.
pub fn scalar_len(text: &str) -> usize {
    text.chars().count()
}

/// Converts a scalar offset to the byte offset of the same boundary.
///
/// Returns `None` when `pos` is past the end of the text. The end position
/// (`scalar_len(text)`) maps to `text.len()`.
pub fn scalar_to_byte(text: &str, pos: ScalarPos) -> Option<usize> {
    if pos.0 == 0 {
        return Some(0);
    }
    text.char_indices()
        .nth(pos.0)
        .map(|(byte, _)| byte)
        .or_else(|| (pos.0 == scalar_len(text)).then_some(text.len()))
}

/// Converts a byte offset to the scalar offset of the same boundary.
///
/// Returns `None` when `byte` is past the end of the text or falls inside a
/// multi-byte scalar.
pub fn byte_to_scalar(text: &str, byte: usize) -> Option<ScalarPos> {
    if byte > text.len() || !text.is_char_boundary(byte) {
        return None;
    }
    Some(ScalarPos(text[..byte].chars().count()))
}

/// The single bridge to the workspace layer's byte spans: converts a scalar
/// range in `text` into a validated [`ByteSpan`].
pub fn scalar_range_to_byte_span(
    text: &Text,
    start: ScalarPos,
    end: ScalarPos,
) -> Result<ByteSpan, SpanError> {
    let start_byte = scalar_to_byte(text.as_str(), start).ok_or(SpanError::OutOfBounds {
        offset: start.0,
        len: scalar_len(text.as_str()),
    })?;
    let end_byte = scalar_to_byte(text.as_str(), end).ok_or(SpanError::OutOfBounds {
        offset: end.0,
        len: scalar_len(text.as_str()),
    })?;
    ByteSpan::validate_in(text, start_byte, end_byte)
}

/// Slices `text` by scalar offsets. Panics if the range is out of bounds;
/// callers inside the document layer only pass validated spans.
pub fn scalar_slice(text: &str, start: ScalarPos, end: ScalarPos) -> &str {
    let start_byte = scalar_to_byte(text, start).expect("scalar start in bounds");
    let end_byte = scalar_to_byte(text, end).expect("scalar end in bounds");
    &text[start_byte..end_byte]
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLES: &[&str] = &[
        "",
        "ascii",
        "日本語漢字",
        "e\u{0301}",
        "😀a界",
        "｜親《よみ》",
    ];

    #[test]
    fn scalar_byte_roundtrip_is_identity() {
        for text in SAMPLES {
            for pos in 0..=scalar_len(text) {
                let scalar = ScalarPos(pos);
                let byte = scalar_to_byte(text, scalar).expect("in bounds");
                assert_eq!(byte_to_scalar(text, byte), Some(scalar), "text={text:?}");
            }
        }
    }

    #[test]
    fn byte_inside_multibyte_scalar_is_rejected() {
        // '界' is 3 bytes, '😀' is 4 bytes (a surrogate pair in UTF-16 terms).
        assert_eq!(byte_to_scalar("界", 1), None);
        assert_eq!(byte_to_scalar("界", 2), None);
        assert_eq!(byte_to_scalar("😀", 2), None);
        assert_eq!(byte_to_scalar("😀", 4), Some(ScalarPos(1)));
    }

    #[test]
    fn scalar_range_bridges_to_byte_span() {
        let text = Text::from_str("a界😀b");
        let span = scalar_range_to_byte_span(&text, ScalarPos(1), ScalarPos(3)).unwrap();
        assert_eq!(span.start().as_usize(), 1);
        assert_eq!(span.end().as_usize(), 1 + 3 + 4);
        assert!(scalar_range_to_byte_span(&text, ScalarPos(0), ScalarPos(99)).is_err());
    }
}
