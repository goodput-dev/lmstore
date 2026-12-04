//! Media reference conventions for multimodal spans.
//!
//! Segments never contain media bytes. A span declares the media it carries
//! with a single string attribute, [`MEDIA_ATTRIBUTE`] (`lmql.media`), whose
//! value is a JSON array of [`MediaRef`] objects:
//!
//! ```json
//! [{"direction": "input", "modality": "image", "mime": "image/png",
//!   "size_bytes": 48213, "sha256": "9f86d0...", "blob_key": "blobs/1a2b.../9f86d0...",
//!   "width": 1024, "height": 768}]
//! ```
//!
//! All fields except `modality` and `mime` are optional. A producer may send
//! the bytes inline as `data_base64`; ingest moves inline payloads above a size
//! threshold into the content-addressed blob store (see `blobs.rs`) and
//! rewrites the entry to carry `sha256`, `size_bytes` and `blob_key` instead.
//!
//! The columnar segment format (v2) derives two columns from this attribute:
//! `modality` (one value per span) and `media` (a list of references). The
//! attribute itself stays in the span's attributes, so the derived columns
//! are an index for pushdown, not a second source of truth.

use lmql_core::{AttributeValue, Span};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Attribute that carries a span's media references (JSON array).
pub const MEDIA_ATTRIBUTE: &str = "lmql.media";

/// Per-span modality, stored as `UInt8` in the `modality` column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum Modality {
    /// No media: plain text / structured data.
    #[default]
    Text = 0,
    Image = 1,
    Audio = 2,
    Video = 3,
    Document = 4,
    /// More than one modality in a single span.
    Mixed = 5,
}

impl Modality {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Modality::Image,
            2 => Modality::Audio,
            3 => Modality::Video,
            4 => Modality::Document,
            5 => Modality::Mixed,
            _ => Modality::Text,
        }
    }

    /// Parse a modality name (`text`, `image`, `audio`, `video`, `document`, `mixed`).
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "text" => Some(Modality::Text),
            "image" => Some(Modality::Image),
            "audio" => Some(Modality::Audio),
            "video" => Some(Modality::Video),
            "document" => Some(Modality::Document),
            "mixed" => Some(Modality::Mixed),
            _ => None,
        }
    }

    /// Guess a modality from a MIME type.
    pub fn from_mime(mime: &str) -> Self {
        let mime = mime.to_ascii_lowercase();
        if mime.starts_with("image/") {
            Modality::Image
        } else if mime.starts_with("audio/") {
            Modality::Audio
        } else if mime.starts_with("video/") {
            Modality::Video
        } else if mime.starts_with("text/") {
            Modality::Text
        } else {
            Modality::Document
        }
    }
}

/// Whether a media item was an input to or an output of the operation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaDirection {
    #[default]
    Input,
    Output,
}

impl MediaDirection {
    pub fn as_u8(self) -> u8 {
        match self {
            MediaDirection::Input => 0,
            MediaDirection::Output => 1,
        }
    }
}

/// A reference to one media item attached to a span.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaRef {
    #[serde(default)]
    pub direction: MediaDirection,
    /// Modality; derived from `mime` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modality: Option<Modality>,
    #[serde(default)]
    pub mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// Lowercase hex SHA-256 of the bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Object storage key of the blob (`blobs/{project_hash}/{sha256}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Inline payload (base64). Only present before ingest offloads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
}

impl MediaRef {
    /// Effective modality (explicit, else derived from the MIME type).
    pub fn effective_modality(&self) -> Modality {
        self.modality
            .unwrap_or_else(|| Modality::from_mime(&self.mime))
    }

    /// SHA-256 as raw bytes, if present and well formed.
    pub fn sha256_bytes(&self) -> Option<[u8; 32]> {
        let hex = self.sha256.as_deref()?;
        if hex.len() != 64 {
            return None;
        }
        let mut out = [0u8; 32];
        for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
            let s = std::str::from_utf8(chunk).ok()?;
            out[i] = u8::from_str_radix(s, 16).ok()?;
        }
        Some(out)
    }
}

/// Parse the media references declared by a span's attributes.
///
/// Malformed values are ignored (the attribute is still stored verbatim).
pub fn media_from_attributes(attributes: &HashMap<String, AttributeValue>) -> Vec<MediaRef> {
    match attributes.get(MEDIA_ATTRIBUTE) {
        Some(AttributeValue::String(json)) => serde_json::from_str(json).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Media references of a span.
pub fn span_media(span: &Span) -> Vec<MediaRef> {
    media_from_attributes(&span.attributes)
}

/// The per-span modality implied by its media list.
pub fn modality_of(media: &[MediaRef]) -> Modality {
    let mut found: Option<Modality> = None;
    for m in media {
        let modality = m.effective_modality();
        match found {
            None => found = Some(modality),
            Some(prev) if prev != modality => return Modality::Mixed,
            _ => {}
        }
    }
    found.unwrap_or(Modality::Text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_modality_derivation() {
        let span = Span::new("op", "p");
        assert_eq!(modality_of(&span_media(&span)), Modality::Text);

        let span = Span::new("op", "p").with_attribute(
            MEDIA_ATTRIBUTE,
            r#"[{"mime":"image/png"},{"mime":"image/jpeg","direction":"output"}]"#,
        );
        let media = span_media(&span);
        assert_eq!(media.len(), 2);
        assert_eq!(media[1].direction, MediaDirection::Output);
        assert_eq!(modality_of(&media), Modality::Image);

        let span = Span::new("op", "p").with_attribute(
            MEDIA_ATTRIBUTE,
            r#"[{"mime":"image/png"},{"mime":"audio/wav"}]"#,
        );
        assert_eq!(modality_of(&span_media(&span)), Modality::Mixed);

        let span = Span::new("op", "p").with_attribute(MEDIA_ATTRIBUTE, "not json");
        assert!(span_media(&span).is_empty());
    }

    #[test]
    fn test_sha256_bytes() {
        let m = MediaRef {
            sha256: Some("00".repeat(31) + "ff"),
            ..Default::default()
        };
        let b = m.sha256_bytes().unwrap();
        assert_eq!(b[31], 0xff);
        assert!(MediaRef::default().sha256_bytes().is_none());
    }
}
