//! Pure-Rust PDF backend for Charta powered by `krilla`.
//!
//! Embeds subsetted OpenType/TrueType fonts with Unicode `/ToUnicode` mappings,
//! renders shaped glyph runs, vector rectangles, and CSS borders into
//! deterministic PDF documents.

use std::collections::{HashMap, HashSet};
use std::num::{NonZeroU16, NonZeroU32};
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use charta_css::{
    BorderStyle, ClipFillRule, ClipPath, CmykColor, Color, CornerRadii, MixBlendMode, Pt,
    ShapeRadius,
};
use charta_layout::{
    ArtifactKind, BookmarkItem, DocumentMetadata, FontRef, FragmentTag, ImageSource, LinkTarget,
    ListNumbering as LayoutListNumbering, NamedAnchor, Rect, ShapedGlyph, StructNodeId, StructRole,
    StructTree, TableHeaderScope as LayoutTableHeaderScope, TextDirection as LayoutTextDirection,
};
use charta_paint::{DrawCommand, PageDisplayList};
use krilla::action::LinkAction;
use krilla::annotation::{Annotation, LinkAnnotation as KrillaLinkAnnotation, Target};
use krilla::blend::BlendMode as KrillaBlendMode;
use krilla::color::{cmyk as krilla_cmyk, rgb};
use krilla::configure::{
    Accessibility, Archival, Configuration, ConfigurationBuilder, ValidationError,
};
use krilla::destination::{NamedDestination, XyzDestination};
use krilla::embed::{AssociationKind, EmbedError, EmbeddedFile, MimeType};
use krilla::error::KrillaError;
use krilla::geom::{Path, PathBuilder, Point, Rect as KrillaRect, Size as KrillaSize, Transform};
use krilla::image::Image as KrillaImage;
use krilla::metadata::{
    DateTime as KrillaDateTime, Metadata, TextDirection as KrillaTextDirection,
};
use krilla::num::NormalizedF32;
use krilla::outline::{Outline, OutlineNode};
use krilla::page::PageSettings;
use krilla::paint::{
    Fill, FillRule, LineCap, LineJoin, LinearGradient, RadialGradient, SpreadMethod, Stop, Stroke,
    StrokeDash, SweepGradient,
};
use krilla::surface::Location;
use krilla::tagging::{
    Artifact, ArtifactType, ContentTag, Identifier, ListNumbering as KrillaListNumbering,
    Node as TagNode, SpanTag, TableHeaderScope as KrillaTableHeaderScope, Tag as KrillaTag,
    TagGroup, TagId, TagKind, TagTree,
};
use krilla::text::{Font, Glyph, GlyphId, Tag};
use krilla::{Data, Document, SerializeSettings};
use krilla_svg::{SurfaceExt, SvgSettings};
use thiserror::Error;

/// Target PDF conformance / accessibility / archival profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PdfStandard {
    /// Standard untagged PDF 1.7 (default; fastest and smallest output).
    #[default]
    Standard,
    /// Tagged PDF 1.7 with logical structure tree (`/StructTreeRoot`), XMP metadata,
    /// and language/table/list/link semantics, without strict PDF/UA-1 error rejection.
    Tagged,
    /// Strict PDF/UA-1 (ISO 14289-1) validated by `krilla`'s `Accessibility::UA1` validator:
    /// emits `pdfuaid:part=1` XMP metadata, `DisplayDocTitle=true`, `/MarkInfo`, `/Tabs /S`,
    /// `/Outlines`, `/Lang`, and rejects non-compliant documents (e.g., missing `<title>` or
    /// missing `alt` text on non-decorative figures).
    PdfUa1,
    /// Strict PDF/A-2b (ISO 19005-2 Level B) archival conformance validated by `krilla`'s
    /// `Archival::A2_B` validator: embeds sRGB `OutputIntent`, `pdfaid:part=2` / `conformance=B`
    /// XMP metadata, creation date, disables image interpolation, and forbids embedded files.
    PdfA2b,
    /// Strict PDF/A-2a (ISO 19005-2 Level A) accessible archival conformance validated by
    /// `krilla`'s `Archival::A2_A` validator: combines PDF/A-2b archival guarantees with Charta's
    /// logical structure tree (`/StructTreeRoot`), language tags, Unicode mappings, and alt text.
    PdfA2a,
    /// Strict PDF/A-3b (ISO 19005-3 Level B) archival conformance validated by `krilla`'s
    /// `Archival::A3_B` validator: everything in PDF/A-2b plus Associated File (`/AF`,
    /// `/AFRelationship`) embedded attachments (e.g., Factur-X / `ZUGFeRD` electronic invoices).
    PdfA3b,
    /// Strict PDF/A-3a (ISO 19005-3 Level A) accessible archival conformance validated by
    /// `krilla`'s `Archival::A3_A` validator: everything in PDF/A-2a plus Associated File (`/AF`,
    /// `/AFRelationship`) embedded attachments (e.g., Factur-X / `ZUGFeRD` electronic invoices).
    PdfA3a,
    /// Strict PDF/A-4 (ISO 19005-4, PDF 2.0) archival conformance validated by `krilla`'s
    /// `Archival::A4` validator: emits PDF 2.0 without `/Info`, `pdfaid:part=4` / `rev=2020`,
    /// sRGB `OutputIntent`, creation date, disables image interpolation, and forbids embedded files.
    PdfA4,
    /// Strict PDF/A-4f (ISO 19005-4, PDF 2.0) archival conformance validated by `krilla`'s
    /// `Archival::A4F` validator: PDF/A-4 with Associated File (`/AF`) embedded attachments.
    PdfA4f,
    /// Strict PDF/A-4e (ISO 19005-4, PDF 2.0) engineering archival conformance validated by
    /// `krilla`'s `Archival::A4E` validator: PDF/A-4 permitting embedded engineering files.
    PdfA4e,
}

impl PdfStandard {
    /// Returns `true` when logical structure tagging is enabled
    /// (`Tagged`, `PdfUa1`, `PdfA2a`, or `PdfA3a`).
    #[must_use]
    pub const fn enables_tagging(self) -> bool {
        matches!(
            self,
            Self::Tagged | Self::PdfUa1 | Self::PdfA2a | Self::PdfA3a
        )
    }

    /// Returns `true` for PDF/A archival profiles (`PdfA2b`, `PdfA2a`, `PdfA3b`, `PdfA3a`,
    /// `PdfA4`, `PdfA4f`, or `PdfA4e`).
    #[must_use]
    pub const fn is_pdf_a(self) -> bool {
        matches!(
            self,
            Self::PdfA2b
                | Self::PdfA2a
                | Self::PdfA3b
                | Self::PdfA3a
                | Self::PdfA4
                | Self::PdfA4f
                | Self::PdfA4e
        )
    }

    /// Returns `true` for profiles that serialize as PDF 2.0 (`PdfA4`, `PdfA4f`, or `PdfA4e`).
    #[must_use]
    pub const fn is_pdf_2_0(self) -> bool {
        matches!(self, Self::PdfA4 | Self::PdfA4f | Self::PdfA4e)
    }

    /// Returns `true` when XMP `/Metadata` emission is required by this profile.
    #[must_use]
    pub const fn requires_xmp(self) -> bool {
        self.enables_tagging() || self.is_pdf_a()
    }

    /// Returns the canonical human-readable / CLI identifier for this PDF standard.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Tagged => "tagged",
            Self::PdfUa1 => "pdf/ua-1",
            Self::PdfA2b => "pdf/a-2b",
            Self::PdfA2a => "pdf/a-2a",
            Self::PdfA3b => "pdf/a-3b",
            Self::PdfA3a => "pdf/a-3a",
            Self::PdfA4 => "pdf/a-4",
            Self::PdfA4f => "pdf/a-4f",
            Self::PdfA4e => "pdf/a-4e",
        }
    }

    /// Parses a case-insensitive PDF standard identifier (e.g., `"pdf/a-2a"`, `"pdf-a-3a"`,
    /// `"pdfa4"`, `"pdf/a-4f"`, `"pdf/a-4e"`, `"pdf/ua-1"`, `"tagged"`, `"standard"`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() || s.eq_ignore_ascii_case("standard") {
            Some(Self::Standard)
        } else if s.eq_ignore_ascii_case("tagged") {
            Some(Self::Tagged)
        } else if s.eq_ignore_ascii_case("pdf/ua-1")
            || s.eq_ignore_ascii_case("pdf-ua-1")
            || s.eq_ignore_ascii_case("pdfua1")
            || s.eq_ignore_ascii_case("ua1")
        {
            Some(Self::PdfUa1)
        } else if s.eq_ignore_ascii_case("pdf/a-2b")
            || s.eq_ignore_ascii_case("pdf-a-2b")
            || s.eq_ignore_ascii_case("pdfa2b")
            || s.eq_ignore_ascii_case("a2b")
        {
            Some(Self::PdfA2b)
        } else if s.eq_ignore_ascii_case("pdf/a-2a")
            || s.eq_ignore_ascii_case("pdf-a-2a")
            || s.eq_ignore_ascii_case("pdfa2a")
            || s.eq_ignore_ascii_case("a2a")
        {
            Some(Self::PdfA2a)
        } else if s.eq_ignore_ascii_case("pdf/a-3b")
            || s.eq_ignore_ascii_case("pdf-a-3b")
            || s.eq_ignore_ascii_case("pdfa3b")
            || s.eq_ignore_ascii_case("a3b")
        {
            Some(Self::PdfA3b)
        } else if s.eq_ignore_ascii_case("pdf/a-3a")
            || s.eq_ignore_ascii_case("pdf-a-3a")
            || s.eq_ignore_ascii_case("pdfa3a")
            || s.eq_ignore_ascii_case("a3a")
        {
            Some(Self::PdfA3a)
        } else if s.eq_ignore_ascii_case("pdf/a-4")
            || s.eq_ignore_ascii_case("pdf-a-4")
            || s.eq_ignore_ascii_case("pdfa4")
            || s.eq_ignore_ascii_case("a4")
        {
            Some(Self::PdfA4)
        } else if s.eq_ignore_ascii_case("pdf/a-4f")
            || s.eq_ignore_ascii_case("pdf-a-4f")
            || s.eq_ignore_ascii_case("pdfa4f")
            || s.eq_ignore_ascii_case("a4f")
        {
            Some(Self::PdfA4f)
        } else if s.eq_ignore_ascii_case("pdf/a-4e")
            || s.eq_ignore_ascii_case("pdf-a-4e")
            || s.eq_ignore_ascii_case("pdfa4e")
            || s.eq_ignore_ascii_case("a4e")
        {
            Some(Self::PdfA4e)
        } else {
            None
        }
    }
}

/// Deterministic PDF/XMP timestamp (no system clock dependency; identical across native and `wasm32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PdfDateTime {
    pub year: u16,
    pub month: Option<u8>,
    pub day: Option<u8>,
    pub hour: Option<u8>,
    pub minute: Option<u8>,
    pub second: Option<u8>,
    pub utc_offset_hour: Option<i8>,
    pub utc_offset_minute: u8,
}

impl PdfDateTime {
    /// Deterministic Unix epoch (`1970-01-01T00:00:00Z`) used as the fallback creation/modification
    /// timestamp for PDF/A when no explicit timestamp is provided, preserving byte-for-byte
    /// cross-platform determinism (`x86_64` == `wasm32`).
    pub const EPOCH: Self = Self::utc(1970, 1, 1, 0, 0, 0);

    /// Creates a minimal [`PdfDateTime`] with only the year specified.
    #[must_use]
    pub const fn new(year: u16) -> Self {
        Self {
            year,
            month: None,
            day: None,
            hour: None,
            minute: None,
            second: None,
            utc_offset_hour: None,
            utc_offset_minute: 0,
        }
    }

    /// Creates a full UTC [`PdfDateTime`].
    #[must_use]
    pub const fn utc(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Self {
        Self {
            year,
            month: Some(month),
            day: Some(day),
            hour: Some(hour),
            minute: Some(minute),
            second: Some(second),
            utc_offset_hour: Some(0),
            utc_offset_minute: 0,
        }
    }

    /// Sets the month (`1..=12`).
    #[must_use]
    pub const fn month(mut self, month: u8) -> Self {
        self.month = Some(month);
        self
    }

    /// Sets the day of month (`1..=31`).
    #[must_use]
    pub const fn day(mut self, day: u8) -> Self {
        self.day = Some(day);
        self
    }

    /// Sets the hour (`0..=23`).
    #[must_use]
    pub const fn hour(mut self, hour: u8) -> Self {
        self.hour = Some(hour);
        self
    }

    /// Sets the minute (`0..=59`).
    #[must_use]
    pub const fn minute(mut self, minute: u8) -> Self {
        self.minute = Some(minute);
        self
    }

    /// Sets the second (`0..=59`).
    #[must_use]
    pub const fn second(mut self, second: u8) -> Self {
        self.second = Some(second);
        self
    }

    /// Sets the signed UTC hour offset (`-23..=23`).
    #[must_use]
    pub const fn utc_offset_hour(mut self, offset_hour: i8) -> Self {
        self.utc_offset_hour = Some(offset_hour);
        self
    }

    /// Sets the UTC minute offset (`0..=59`).
    #[must_use]
    pub const fn utc_offset_minute(mut self, offset_minute: u8) -> Self {
        self.utc_offset_minute = offset_minute;
        self
    }

    /// Parses an ISO 8601 / RFC 3339 date-time string such as `"2026-12-22"`,
    /// `"2026-12-22T10:30:00Z"`, or `"2026-12-22T10:30:00+02:00"`.
    #[must_use]
    pub fn parse_iso8601(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.len() < 4 {
            return None;
        }
        let year = s.get(0..4)?.parse::<u16>().ok()?;
        let mut dt = Self::new(year);
        let rest = &s[4..];
        if rest.is_empty() {
            return Some(dt);
        }
        let rest = rest.strip_prefix('-')?;
        let month = rest.get(0..2)?.parse::<u8>().ok()?;
        if !(1..=12).contains(&month) {
            return None;
        }
        dt.month = Some(month);
        let rest = &rest[2..];
        if rest.is_empty() {
            return Some(dt);
        }
        let rest = rest.strip_prefix('-')?;
        let day = rest.get(0..2)?.parse::<u8>().ok()?;
        if !(1..=31).contains(&day) {
            return None;
        }
        dt.day = Some(day);
        let rest = &rest[2..];
        if rest.is_empty() {
            return Some(dt);
        }
        let rest = rest
            .strip_prefix('T')
            .or_else(|| rest.strip_prefix('t'))
            .or_else(|| rest.strip_prefix(' '))?;
        let hour = rest.get(0..2)?.parse::<u8>().ok()?;
        if hour > 23 {
            return None;
        }
        dt.hour = Some(hour);
        let rest = rest.get(2..)?.strip_prefix(':')?;
        let minute = rest.get(0..2)?.parse::<u8>().ok()?;
        if minute > 59 {
            return None;
        }
        dt.minute = Some(minute);
        let mut rest = &rest[2..];
        if let Some(after_colon) = rest.strip_prefix(':') {
            let second = after_colon.get(0..2)?.parse::<u8>().ok()?;
            if second > 59 {
                return None;
            }
            dt.second = Some(second);
            rest = &after_colon[2..];
            // Skip optional fractional seconds (`.123456`).
            if let Some(after_dot) = rest.strip_prefix('.') {
                let digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
                rest = &after_dot[digits..];
            }
        }
        if rest.is_empty() {
            return Some(dt);
        }
        if rest.eq_ignore_ascii_case("z") {
            dt.utc_offset_hour = Some(0);
            dt.utc_offset_minute = 0;
            return Some(dt);
        }
        let (sign, tz_rest) = if let Some(r) = rest.strip_prefix('+') {
            (1_i8, r)
        } else {
            let r = rest.strip_prefix('-')?;
            (-1_i8, r)
        };
        let tz_h = tz_rest.get(0..2)?.parse::<i8>().ok()?;
        if tz_h > 23 {
            return None;
        }
        let tz_after_h = &tz_rest[2..];
        let tz_m = if tz_after_h.is_empty() {
            0
        } else {
            let m_str = tz_after_h.strip_prefix(':').unwrap_or(tz_after_h);
            if m_str.len() != 2 {
                return None;
            }
            let m = m_str.parse::<u8>().ok()?;
            if m > 59 {
                return None;
            }
            m
        };
        dt.utc_offset_hour = Some(sign * tz_h);
        dt.utc_offset_minute = tz_m;
        Some(dt)
    }

    fn to_krilla(self) -> KrillaDateTime {
        let mut dt = KrillaDateTime::new(self.year);
        if let Some(m) = self.month {
            dt = dt.month(m);
        }
        if let Some(d) = self.day {
            dt = dt.day(d);
        }
        if let Some(h) = self.hour {
            dt = dt.hour(h);
        }
        if let Some(m) = self.minute {
            dt = dt.minute(m);
        }
        if let Some(s) = self.second {
            dt = dt.second(s);
        }
        if let Some(oh) = self.utc_offset_hour
            && (oh != 0 || self.utc_offset_minute != 0)
        {
            dt = dt.utc_offset_hour(oh);
            dt = dt.utc_offset_minute(self.utc_offset_minute);
        }
        dt
    }
}

/// PDF Associated File relationship (`/AFRelationship`) describing how an embedded
/// attachment relates to the enclosing PDF document (PDF/A-3 and PDF 2.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AttachmentRelationship {
    /// The PDF document was created from this source file.
    Source,
    /// Machine-readable data used to derive the visual presentation (e.g., Factur-X Minimum/BasicWL).
    Data,
    /// An alternative representation of this document (e.g., Factur-X / `ZUGFeRD` EN 16931 / Extended XML).
    Alternative,
    /// Additional supplemental resource accompanying the document.
    Supplement,
    /// No explicit relationship specified.
    #[default]
    Unspecified,
}

impl AttachmentRelationship {
    /// Parses a case-insensitive relationship name (`source`, `data`, `alternative`, `supplement`, `unspecified`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("source") {
            Some(Self::Source)
        } else if s.eq_ignore_ascii_case("data") {
            Some(Self::Data)
        } else if s.eq_ignore_ascii_case("alternative") {
            Some(Self::Alternative)
        } else if s.eq_ignore_ascii_case("supplement") {
            Some(Self::Supplement)
        } else if s.eq_ignore_ascii_case("unspecified") {
            Some(Self::Unspecified)
        } else {
            None
        }
    }

    const fn to_krilla(self) -> AssociationKind {
        match self {
            Self::Source => AssociationKind::Source,
            Self::Data => AssociationKind::Data,
            Self::Alternative => AssociationKind::Alternative,
            Self::Supplement => AssociationKind::Supplement,
            Self::Unspecified => AssociationKind::Unspecified,
        }
    }
}

/// A file embedded inside the PDF document (`/EmbeddedFiles` and PDF/A-3 `/AF`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfAttachment {
    /// Embedded filename displayed in PDF viewers (e.g., `"factur-x.xml"`).
    pub filename: String,
    /// Raw file payload bytes.
    pub data: Vec<u8>,
    /// MIME media type (e.g., `"text/xml"`, `"application/json"`). Required for PDF/A-3b.
    pub mime_type: Option<String>,
    /// Human-readable description of the attachment. Required for PDF/A-3b and PDF/UA-1.
    pub description: Option<String>,
    /// Associated File relationship (`/AFRelationship`) emitted in PDF/A-3b and PDF 2.0.
    pub relationship: AttachmentRelationship,
    /// Optional modification date. Under PDF/A-3b, defaults to the document creation date (or `PdfDateTime::EPOCH`) when `None`.
    pub modification_date: Option<PdfDateTime>,
    /// Optional explicit stream compression toggle (`None` = automatic).
    pub compress: Option<bool>,
}

impl PdfAttachment {
    /// Creates a new embedded file attachment with the given filename and payload bytes.
    #[must_use]
    pub fn new(filename: impl Into<String>, data: impl Into<Vec<u8>>) -> Self {
        Self {
            filename: filename.into(),
            data: data.into(),
            mime_type: None,
            description: None,
            relationship: AttachmentRelationship::Unspecified,
            modification_date: None,
            compress: None,
        }
    }

    /// Creates a Factur-X / `ZUGFeRD` 2.x electronic invoice XML attachment (`factur-x.xml`,
    /// MIME `text/xml`, `/AFRelationship /Alternative`).
    #[must_use]
    pub fn factur_x(xml: impl Into<Vec<u8>>) -> Self {
        Self {
            filename: String::from("factur-x.xml"),
            data: xml.into(),
            mime_type: Some(String::from("text/xml")),
            description: Some(String::from("Factur-X / ZUGFeRD electronic invoice XML")),
            relationship: AttachmentRelationship::Alternative,
            modification_date: None,
            compress: None,
        }
    }

    /// Creates a `ZUGFeRD` 2.x electronic invoice XML attachment (alias for [`Self::factur_x`]).
    #[must_use]
    pub fn zugferd(xml: impl Into<Vec<u8>>) -> Self {
        Self::factur_x(xml)
    }

    /// Sets the MIME type (e.g., `"text/xml"`, `"text/csv"`, `"application/json"`).
    #[must_use]
    pub fn with_mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.mime_type = Some(mime_type.into());
        self
    }

    /// Sets the human-readable description.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Sets the PDF Associated File relationship (`/AFRelationship`).
    #[must_use]
    pub const fn with_relationship(mut self, relationship: AttachmentRelationship) -> Self {
        self.relationship = relationship;
        self
    }

    /// Sets an explicit modification timestamp.
    #[must_use]
    pub const fn with_modification_date(mut self, date: PdfDateTime) -> Self {
        self.modification_date = Some(date);
        self
    }

    /// Overrides whether the embedded file stream should be Flate-compressed.
    #[must_use]
    pub const fn with_compress(mut self, compress: bool) -> Self {
        self.compress = Some(compress);
        self
    }
}

/// Document-level PDF metadata, accessibility structure tree, bookmarks (outline),
/// named anchor destinations, and embedded file attachments.
#[derive(Debug, Clone, Default)]
pub struct PdfDocumentMetadata {
    pub title: Option<String>,
    /// Rich PDF & XMP metadata extracted from HTML `<head>`/`<html>` (plus optional overrides).
    pub document_metadata: DocumentMetadata,
    /// Target PDF conformance / accessibility / archival standard.
    pub standard: PdfStandard,
    /// Explicitly emit XMP `/Metadata` stream even in [`PdfStandard::Standard`] mode.
    pub xmp_metadata: bool,
    /// Explicit deterministic document creation/modification timestamp (required for PDF/A;
    /// falls back to [`PdfDateTime::EPOCH`] when `None` under PDF/A profiles).
    pub creation_date: Option<PdfDateTime>,
    /// Embedded file attachments (`/EmbeddedFiles` and PDF/A-3 `/AF`).
    pub attachments: Vec<PdfAttachment>,
    /// Logical PDF structure tree built during layout (used when `standard.enables_tagging()`).
    pub struct_tree: StructTree,
    pub bookmarks: Vec<BookmarkItem>,
    pub anchors: Vec<NamedAnchor>,
    /// Extra in-memory SFNT font binaries (from `Engine::register_font` or `@font-face`)
    /// made available to inline `<svg><text>` rendering.
    pub svg_fonts: Vec<Arc<[u8]>>,
    /// When `true`, inline `<svg>` rendering will not load OS system fonts into `usvg::fontdb`.
    pub svg_disable_system_fonts: bool,
}

/// Errors emitted while serializing PDF bytes.
#[derive(Debug, Error)]
pub enum PdfError {
    #[error("cannot emit a PDF with zero pages")]
    EmptyDocument,
    #[error("invalid page dimensions on page {page_number}: {width}x{height}pt")]
    InvalidPageDimensions {
        page_number: usize,
        width: f32,
        height: f32,
    },
    #[error("failed to load embedded font (id={font_id}, index={index})")]
    FontLoadFailed { font_id: u64, index: u32 },
    #[error("PDF conformance validation failed: {}", .0.join("; "))]
    Validation(Vec<String>),
    #[error("PDF serialization failed: {0}")]
    Serialization(String),
}

type FontCacheKey = (u64, u32, Vec<([u8; 4], u32)>);

/// Adapter bridging Charta's layout-space [`ShapedGlyph`] (PDF points, Y-down)
/// to `krilla`'s normalized [`Glyph`] trait (em-relative, Y-up).
struct PdfGlyph<'a> {
    glyph: &'a ShapedGlyph,
    inv_font_size: f32,
}

impl Glyph for PdfGlyph<'_> {
    fn glyph_id(&self) -> GlyphId {
        GlyphId::new(self.glyph.glyph_id)
    }

    fn text_range(&self) -> Range<usize> {
        self.glyph.text_range.clone()
    }

    fn x_advance(&self, size: f32) -> f32 {
        (self.glyph.x_advance * self.inv_font_size) * size
    }

    fn x_offset(&self, size: f32) -> f32 {
        (self.glyph.x_offset * self.inv_font_size) * size
    }

    fn y_offset(&self, size: f32) -> f32 {
        (-self.glyph.y_offset * self.inv_font_size) * size
    }

    fn y_advance(&self, _size: f32) -> f32 {
        0.0
    }

    fn location(&self) -> Option<Location> {
        None
    }
}

/// Serializes per-page display lists into a deterministic PDF byte buffer using `krilla`.
///
/// # Errors
/// Returns [`PdfError`] if `pages` is empty, a page has non-positive dimensions,
/// a font cannot be parsed, or `krilla` serialization fails.
pub fn emit_pdf(pages: &[PageDisplayList]) -> Result<Vec<u8>, PdfError> {
    emit_pdf_with_metadata(pages, &PdfDocumentMetadata::default())
}

/// Serializes per-page display lists along with PDF bookmarks, named destinations,
/// and document metadata into a deterministic PDF byte buffer using `krilla`.
///
/// # Errors
/// Returns [`PdfError`] if `pages` is empty, a page has non-positive dimensions,
/// a font cannot be parsed, or `krilla` serialization fails.
#[allow(clippy::too_many_lines)]
pub fn emit_pdf_with_metadata(
    pages: &[PageDisplayList],
    metadata: &PdfDocumentMetadata,
) -> Result<Vec<u8>, PdfError> {
    if pages.is_empty() {
        return Err(PdfError::EmptyDocument);
    }

    let tagging_enabled = metadata.standard.enables_tagging();
    let emit_xmp = metadata.standard.requires_xmp() || metadata.xmp_metadata;
    let interpolate_images = !metadata.standard.is_pdf_a();
    let effective_creation_date = metadata
        .creation_date
        .or_else(|| metadata.standard.is_pdf_a().then_some(PdfDateTime::EPOCH));
    let configuration = match metadata.standard {
        PdfStandard::Standard | PdfStandard::Tagged => Configuration::default(),
        PdfStandard::PdfUa1 => ConfigurationBuilder::new()
            .with_accessibility_validator(Accessibility::UA1)
            .finish()
            .map_err(|err| PdfError::Serialization(format!("{err:?}")))?,
        PdfStandard::PdfA2b => ConfigurationBuilder::new()
            .with_archival_validator(Archival::A2_B)
            .finish()
            .map_err(|err| PdfError::Serialization(format!("{err:?}")))?,
        PdfStandard::PdfA2a => ConfigurationBuilder::new()
            .with_archival_validator(Archival::A2_A)
            .finish()
            .map_err(|err| PdfError::Serialization(format!("{err:?}")))?,
        PdfStandard::PdfA3b => ConfigurationBuilder::new()
            .with_archival_validator(Archival::A3_B)
            .finish()
            .map_err(|err| PdfError::Serialization(format!("{err:?}")))?,
        PdfStandard::PdfA3a => ConfigurationBuilder::new()
            .with_archival_validator(Archival::A3_A)
            .finish()
            .map_err(|err| PdfError::Serialization(format!("{err:?}")))?,
        PdfStandard::PdfA4 => ConfigurationBuilder::new()
            .with_archival_validator(Archival::A4)
            .finish()
            .map_err(|err| PdfError::Serialization(format!("{err:?}")))?,
        PdfStandard::PdfA4f => ConfigurationBuilder::new()
            .with_archival_validator(Archival::A4F)
            .finish()
            .map_err(|err| PdfError::Serialization(format!("{err:?}")))?,
        PdfStandard::PdfA4e => ConfigurationBuilder::new()
            .with_archival_validator(Archival::A4E)
            .finish()
            .map_err(|err| PdfError::Serialization(format!("{err:?}")))?,
    };

    let settings = SerializeSettings {
        compress_content_streams: true,
        xmp_metadata: emit_xmp,
        enable_tagging: tagging_enabled,
        configuration,
        ..SerializeSettings::default()
    };

    let mut document = Document::new_with(settings);
    if let Some(krilla_meta) = build_krilla_metadata(metadata, emit_xmp, effective_creation_date) {
        document.set_metadata(krilla_meta);
    }

    let mut tag_collector =
        TagLeafCollector::new(tagging_enabled, metadata.struct_tree.nodes.len());

    let mut font_cache: HashMap<FontCacheKey, Font> = HashMap::new();
    let mut blob_hashes: HashMap<u64, u64> = HashMap::new();
    let mut static_font_cache: HashMap<(u64, u32), Font> = HashMap::new();
    let mut custom_svg_fontdb: Option<Arc<usvg::fontdb::Database>> = None;
    let page_count = pages.len();

    let allow_device_cmyk = !metadata.standard.is_pdf_a();

    for page_dl in pages {
        let w = page_dl.size.width.raw();
        let h = page_dl.size.height.raw();
        let mut page_settings =
            PageSettings::from_wh(w, h).ok_or(PdfError::InvalidPageDimensions {
                page_number: page_dl.page_number,
                width: w,
                height: h,
            })?;
        if let Some(tb) = page_dl.trim_box
            && let Some(krect) =
                KrillaRect::from_xywh(tb.x.raw(), tb.y.raw(), tb.width.raw(), tb.height.raw())
        {
            page_settings = page_settings.with_trim_box(Some(krect));
        }
        if let Some(bb) = page_dl.bleed_box
            && let Some(krect) =
                KrillaRect::from_xywh(bb.x.raw(), bb.y.raw(), bb.width.raw(), bb.height.raw())
        {
            page_settings = page_settings.with_bleed_box(Some(krect));
        }

        let mut page = document.start_page_with(page_settings);
        let mut surface = page.surface();
        let mut clip_stack: Vec<bool> = Vec::new();
        let mut opacity_stack: Vec<bool> = Vec::new();
        let mut blend_stack: Vec<bool> = Vec::new();
        let mut transform_stack: Vec<bool> = Vec::new();
        let mut active_cmyk: Option<CmykColor> = None;

        for cmd in &page_dl.commands {
            match cmd {
                DrawCommand::FillRect { rect, color, tag } => {
                    if color.a == 0 {
                        continue;
                    }
                    let Some(krect) = KrillaRect::from_xywh(
                        rect.x.raw(),
                        rect.y.raw(),
                        rect.width.raw(),
                        rect.height.raw(),
                    ) else {
                        continue;
                    };
                    let mut pb = PathBuilder::new();
                    pb.push_rect(krect);
                    if let Some(path) = pb.finish() {
                        if tagging_enabled {
                            surface.start_tagged(make_artifact_content_tag(*tag, Some(krect)));
                        }
                        surface.set_fill(Some(make_fill(*color, active_cmyk, allow_device_cmyk)));
                        surface.set_stroke(None);
                        surface.draw_path(&path);
                        if tagging_enabled {
                            surface.end_tagged();
                        }
                    }
                }
                DrawCommand::FillRoundedRect {
                    rect,
                    radii,
                    color,
                    tag,
                } => {
                    if color.a == 0 {
                        continue;
                    }
                    if let Some(path) = build_rounded_rect_path(*rect, *radii) {
                        if tagging_enabled {
                            let krect = KrillaRect::from_xywh(
                                rect.x.raw(),
                                rect.y.raw(),
                                rect.width.raw(),
                                rect.height.raw(),
                            );
                            surface.start_tagged(make_artifact_content_tag(*tag, krect));
                        }
                        surface.set_fill(Some(make_fill(*color, active_cmyk, allow_device_cmyk)));
                        surface.set_stroke(None);
                        surface.draw_path(&path);
                        if tagging_enabled {
                            surface.end_tagged();
                        }
                    }
                }
                DrawCommand::FillLinearGradient {
                    rect,
                    radii,
                    x1,
                    y1,
                    x2,
                    y2,
                    stops,
                    repeating,
                    tag,
                } => {
                    if stops.len() < 2 {
                        continue;
                    }
                    if let Some(path) = build_box_path(*rect, *radii) {
                        let grad = LinearGradient {
                            x1: x1.raw(),
                            y1: y1.raw(),
                            x2: x2.raw(),
                            y2: y2.raw(),
                            transform: Transform::identity(),
                            spread_method: if *repeating {
                                SpreadMethod::Repeat
                            } else {
                                SpreadMethod::Pad
                            },
                            stops: make_gradient_stops(stops),
                            anti_alias: true,
                        };
                        if tagging_enabled {
                            let krect = KrillaRect::from_xywh(
                                rect.x.raw(),
                                rect.y.raw(),
                                rect.width.raw(),
                                rect.height.raw(),
                            );
                            surface.start_tagged(make_artifact_content_tag(*tag, krect));
                        }
                        surface.set_fill(Some(Fill {
                            paint: grad.into(),
                            opacity: NormalizedF32::ONE,
                            rule: FillRule::NonZero,
                        }));
                        surface.set_stroke(None);
                        surface.draw_path(&path);
                        if tagging_enabled {
                            surface.end_tagged();
                        }
                    }
                }
                DrawCommand::FillRadialGradient {
                    rect,
                    radii,
                    cx,
                    cy,
                    rx,
                    ry,
                    stops,
                    repeating,
                    tag,
                } => {
                    if stops.len() < 2 || rx.raw() <= 0.0 || ry.raw() <= 0.0 {
                        continue;
                    }
                    if let Some(path) = build_box_path(*rect, *radii) {
                        let grad = RadialGradient {
                            fx: 0.0,
                            fy: 0.0,
                            fr: 0.0,
                            cx: 0.0,
                            cy: 0.0,
                            cr: 1.0,
                            transform: Transform::from_row(
                                rx.raw(),
                                0.0,
                                0.0,
                                ry.raw(),
                                cx.raw(),
                                cy.raw(),
                            ),
                            spread_method: if *repeating {
                                SpreadMethod::Repeat
                            } else {
                                SpreadMethod::Pad
                            },
                            stops: make_gradient_stops(stops),
                            anti_alias: true,
                        };
                        if tagging_enabled {
                            let krect = KrillaRect::from_xywh(
                                rect.x.raw(),
                                rect.y.raw(),
                                rect.width.raw(),
                                rect.height.raw(),
                            );
                            surface.start_tagged(make_artifact_content_tag(*tag, krect));
                        }
                        surface.set_fill(Some(Fill {
                            paint: grad.into(),
                            opacity: NormalizedF32::ONE,
                            rule: FillRule::NonZero,
                        }));
                        surface.set_stroke(None);
                        surface.draw_path(&path);
                        if tagging_enabled {
                            surface.end_tagged();
                        }
                    }
                }
                DrawCommand::FillConicGradient {
                    rect,
                    radii,
                    cx,
                    cy,
                    start_angle_deg,
                    stops,
                    repeating,
                    tag,
                } => {
                    if stops.len() < 2 {
                        continue;
                    }
                    if let Some(path) = build_box_path(*rect, *radii) {
                        let grad = SweepGradient {
                            cx: cx.raw(),
                            cy: cy.raw(),
                            start_angle: 0.0,
                            end_angle: 360.0,
                            transform: Transform::from_rotate_at(
                                start_angle_deg - 90.0,
                                cx.raw(),
                                cy.raw(),
                            ),
                            spread_method: if *repeating {
                                SpreadMethod::Repeat
                            } else {
                                SpreadMethod::Pad
                            },
                            stops: make_gradient_stops(stops),
                            anti_alias: true,
                        };
                        if tagging_enabled {
                            let krect = KrillaRect::from_xywh(
                                rect.x.raw(),
                                rect.y.raw(),
                                rect.width.raw(),
                                rect.height.raw(),
                            );
                            surface.start_tagged(make_artifact_content_tag(*tag, krect));
                        }
                        surface.set_fill(Some(Fill {
                            paint: grad.into(),
                            opacity: NormalizedF32::ONE,
                            rule: FillRule::NonZero,
                        }));
                        surface.set_stroke(None);
                        surface.draw_path(&path);
                        if tagging_enabled {
                            surface.end_tagged();
                        }
                    }
                }
                DrawCommand::FillRoundedRing {
                    outer_rect,
                    outer_radii,
                    inner_rect,
                    inner_radii,
                    color,
                    tag,
                } => {
                    if color.a == 0 {
                        continue;
                    }
                    if let Some(path) =
                        build_ring_path(*outer_rect, *outer_radii, *inner_rect, *inner_radii)
                    {
                        if tagging_enabled {
                            let krect = KrillaRect::from_xywh(
                                outer_rect.x.raw(),
                                outer_rect.y.raw(),
                                outer_rect.width.raw(),
                                outer_rect.height.raw(),
                            );
                            surface.start_tagged(make_artifact_content_tag(*tag, krect));
                        }
                        let mut fill = make_fill(*color, active_cmyk, allow_device_cmyk);
                        fill.rule = FillRule::EvenOdd;
                        surface.set_fill(Some(fill));
                        surface.set_stroke(None);
                        surface.draw_path(&path);
                        if tagging_enabled {
                            surface.end_tagged();
                        }
                    }
                }
                DrawCommand::StrokeRoundedRect {
                    rect,
                    radii,
                    width,
                    style,
                    color,
                    tag,
                } => {
                    if color.a == 0
                        || width.raw() <= 0.0
                        || matches!(*style, BorderStyle::None | BorderStyle::Hidden)
                    {
                        continue;
                    }
                    if let Some(path) = build_rounded_rect_path(*rect, *radii) {
                        if tagging_enabled {
                            let krect = KrillaRect::from_xywh(
                                rect.x.raw(),
                                rect.y.raw(),
                                rect.width.raw(),
                                rect.height.raw(),
                            );
                            surface.start_tagged(make_artifact_content_tag(*tag, krect));
                        }
                        surface.set_fill(None);
                        surface.set_stroke(Some(make_stroke(
                            *color,
                            width.raw(),
                            *style,
                            active_cmyk,
                            allow_device_cmyk,
                        )));
                        surface.draw_path(&path);
                        if tagging_enabled {
                            surface.end_tagged();
                        }
                    }
                }
                DrawCommand::StrokeLine {
                    x1,
                    y1,
                    x2,
                    y2,
                    width,
                    style,
                    color,
                    tag,
                } => {
                    if color.a == 0
                        || width.raw() <= 0.0
                        || matches!(*style, BorderStyle::None | BorderStyle::Hidden)
                    {
                        continue;
                    }
                    let mut pb = PathBuilder::new();
                    pb.move_to(x1.raw(), y1.raw());
                    pb.line_to(x2.raw(), y2.raw());
                    if let Some(path) = pb.finish() {
                        if tagging_enabled {
                            surface.start_tagged(make_artifact_content_tag(*tag, None));
                        }
                        surface.set_fill(None);
                        surface.set_stroke(Some(make_stroke(
                            *color,
                            width.raw(),
                            *style,
                            active_cmyk,
                            allow_device_cmyk,
                        )));
                        surface.draw_path(&path);
                        if tagging_enabled {
                            surface.end_tagged();
                        }
                    }
                }
                DrawCommand::StrokeWavyLine {
                    x1,
                    y1,
                    x2,
                    width,
                    color,
                    tag,
                } => {
                    if color.a == 0 || width.raw() <= 0.0 || x2.raw() <= x1.raw() {
                        continue;
                    }
                    if let Some(path) =
                        build_wavy_line_path(x1.raw(), y1.raw(), x2.raw(), width.raw())
                    {
                        if tagging_enabled {
                            surface.start_tagged(make_artifact_content_tag(*tag, None));
                        }
                        surface.set_fill(None);
                        surface.set_stroke(Some(Stroke {
                            paint: rgb::Color::new(color.r, color.g, color.b).into(),
                            width: width.raw(),
                            miter_limit: 4.0,
                            line_cap: LineCap::Round,
                            line_join: LineJoin::Round,
                            opacity: NormalizedF32::new(f32::from(color.a) / 255.0)
                                .unwrap_or(NormalizedF32::ONE),
                            dash: None,
                        }));
                        surface.draw_path(&path);
                        if tagging_enabled {
                            surface.end_tagged();
                        }
                    }
                }
                DrawCommand::DrawGlyphRun { x, y, run, tag } => {
                    if run.color.a == 0 || run.glyphs.is_empty() || run.font_size.raw() <= 0.0 {
                        continue;
                    }
                    let font = resolve_krilla_font(
                        &run.font,
                        &mut blob_hashes,
                        &mut static_font_cache,
                        &mut font_cache,
                    )?;
                    let font_size = run.font_size.raw();
                    let inv_font_size = 1.0 / font_size;
                    let glyphs: Vec<PdfGlyph<'_>> = run
                        .glyphs
                        .iter()
                        .map(|g| PdfGlyph {
                            glyph: g,
                            inv_font_size,
                        })
                        .collect();

                    if tagging_enabled {
                        match *tag {
                            FragmentTag::Artifact(kind) => {
                                surface.start_tagged(ContentTag::Artifact(Artifact::with_kind(
                                    map_artifact_kind_non_bg(kind),
                                )));
                            }
                            FragmentTag::Struct(sid) => {
                                let span_tag = make_span_tag(&metadata.struct_tree, sid);
                                let ident = surface.start_tagged(ContentTag::Span(span_tag));
                                tag_collector.push_content(Some(sid), ident);
                            }
                            FragmentTag::None => {
                                let ident =
                                    surface.start_tagged(ContentTag::Span(SpanTag::empty()));
                                tag_collector.push_content(None, ident);
                            }
                        }
                    }

                    surface.set_fill(Some(make_fill(
                        run.color,
                        active_cmyk.or(run.cmyk_color),
                        allow_device_cmyk,
                    )));
                    surface.set_stroke(None);
                    surface.draw_glyphs(
                        Point::from_xy(x.raw(), y.raw()),
                        &glyphs,
                        font,
                        &run.text,
                        font_size,
                        false,
                    );

                    if tagging_enabled {
                        surface.end_tagged();
                    }
                }
                DrawCommand::DrawImage {
                    rect,
                    clip_rect,
                    source,
                    tag,
                } => {
                    let Some(size) = KrillaSize::from_wh(rect.width.raw(), rect.height.raw())
                    else {
                        continue;
                    };

                    if tagging_enabled {
                        match *tag {
                            FragmentTag::Artifact(kind) => {
                                let krect = KrillaRect::from_xywh(
                                    rect.x.raw(),
                                    rect.y.raw(),
                                    rect.width.raw(),
                                    rect.height.raw(),
                                );
                                surface.start_tagged(make_artifact_content_tag(
                                    FragmentTag::Artifact(kind),
                                    krect,
                                ));
                            }
                            FragmentTag::Struct(sid) => {
                                let ident = surface.start_tagged(ContentTag::Other);
                                tag_collector.push_content(Some(sid), ident);
                            }
                            FragmentTag::None => {
                                let ident = surface.start_tagged(ContentTag::Other);
                                tag_collector.push_content(None, ident);
                            }
                        }
                    }

                    let mut pushed_clip = false;
                    if let Some(clip) = clip_rect
                        && let Some(kclip) = KrillaRect::from_xywh(
                            clip.x.raw(),
                            clip.y.raw(),
                            clip.width.raw(),
                            clip.height.raw(),
                        )
                    {
                        let mut pb = PathBuilder::new();
                        pb.push_rect(kclip);
                        if let Some(clip_path) = pb.finish() {
                            surface.push_clip_path(&clip_path, &FillRule::NonZero);
                            pushed_clip = true;
                        }
                    }

                    let translate = Transform::from_translate(rect.x.raw(), rect.y.raw());
                    surface.push_transform(&translate);

                    match source {
                        ImageSource::Png(bytes) => {
                            if let Ok(image) = KrillaImage::from_png(
                                Data::from(Arc::clone(bytes)),
                                interpolate_images,
                            ) {
                                surface.draw_image(image, size);
                            }
                        }
                        ImageSource::Jpeg(bytes) => {
                            if let Ok(image) = KrillaImage::from_jpeg(
                                Data::from(Arc::clone(bytes)),
                                interpolate_images,
                            ) {
                                surface.draw_image(image, size);
                            }
                        }
                        ImageSource::Webp(bytes) => {
                            if let Ok(image) = KrillaImage::from_webp(
                                Data::from(Arc::clone(bytes)),
                                interpolate_images,
                            ) {
                                surface.draw_image(image, size);
                            }
                        }
                        ImageSource::Svg(bytes) => {
                            let fontdb = resolve_svg_fontdb(metadata, &mut custom_svg_fontdb);
                            let opts = usvg::Options {
                                fontdb,
                                ..usvg::Options::default()
                            };
                            if let Ok(tree) = usvg::Tree::from_data(bytes, &opts) {
                                let _ = surface.draw_svg(&tree, size, SvgSettings::default());
                            }
                        }
                    }

                    surface.pop();
                    if pushed_clip {
                        surface.pop();
                    }

                    if tagging_enabled {
                        surface.end_tagged();
                    }
                }
                DrawCommand::PushClip { rect, radii } => {
                    if let Some(path) = build_box_path(*rect, *radii) {
                        surface.push_clip_path(&path, &FillRule::NonZero);
                        clip_stack.push(true);
                    } else {
                        clip_stack.push(false);
                    }
                }
                DrawCommand::PushClipPath { rect, shape } => {
                    if let Some((path, rule)) = build_clip_path(*rect, shape) {
                        surface.push_clip_path(&path, &rule);
                        clip_stack.push(true);
                    } else {
                        clip_stack.push(false);
                    }
                }
                DrawCommand::PushClipOut {
                    bounds,
                    hole_rect,
                    hole_radii,
                } => {
                    if let Some(path) =
                        build_ring_path(*bounds, CornerRadii::default(), *hole_rect, *hole_radii)
                    {
                        surface.push_clip_path(&path, &FillRule::EvenOdd);
                        clip_stack.push(true);
                    } else {
                        clip_stack.push(false);
                    }
                }
                DrawCommand::PopClip => {
                    if clip_stack.pop() == Some(true) {
                        surface.pop();
                    }
                }
                DrawCommand::SetActiveCmyk(cmyk) => {
                    active_cmyk = *cmyk;
                }
                DrawCommand::PushOpacity(o) => {
                    let clamped = o.clamp(0.0, 1.0);
                    if clamped < 1.0 {
                        let norm = NormalizedF32::new(clamped).unwrap_or(NormalizedF32::ONE);
                        surface.push_opacity(norm);
                        opacity_stack.push(true);
                    } else {
                        opacity_stack.push(false);
                    }
                }
                DrawCommand::PopOpacity => {
                    if opacity_stack.pop() == Some(true) {
                        surface.pop();
                    }
                }
                DrawCommand::PushBlendMode(mode) => {
                    if *mode == MixBlendMode::Normal {
                        blend_stack.push(false);
                    } else {
                        surface.push_blend_mode(map_blend_mode(*mode));
                        blend_stack.push(true);
                    }
                }
                DrawCommand::PopBlendMode => {
                    if blend_stack.pop() == Some(true) {
                        surface.pop();
                    }
                }
                DrawCommand::PushTransform(m) => {
                    if m.iter().all(|v| v.is_finite()) {
                        let tf = Transform::from_row(m[0], m[1], m[2], m[3], m[4], m[5]);
                        surface.push_transform(&tf);
                        transform_stack.push(true);
                    } else {
                        transform_stack.push(false);
                    }
                }
                DrawCommand::PopTransform => {
                    if transform_stack.pop() == Some(true) {
                        surface.pop();
                    }
                }
            }
        }

        // Defensively unwind any unmatched state pushes before finishing the surface.
        while let Some(pushed) = clip_stack.pop() {
            if pushed {
                surface.pop();
            }
        }
        while let Some(pushed) = blend_stack.pop() {
            if pushed {
                surface.pop();
            }
        }
        while let Some(pushed) = opacity_stack.pop() {
            if pushed {
                surface.pop();
            }
        }
        while let Some(pushed) = transform_stack.pop() {
            if pushed {
                surface.pop();
            }
        }

        surface.finish();

        // Emit clickable link annotations on this page.
        for link in &page_dl.links {
            let Some(krect) = KrillaRect::from_xywh(
                link.rect.x.raw(),
                link.rect.y.raw(),
                link.rect.width.raw(),
                link.rect.height.raw(),
            ) else {
                continue;
            };
            let target = match &link.target {
                LinkTarget::Uri(uri) => Target::Action(LinkAction::new(uri.clone()).into()),
                LinkTarget::Internal {
                    page_index, x, y, ..
                } => {
                    if *page_index >= page_count {
                        continue;
                    }
                    let (ox, oy) = page_trim_offset(&pages[*page_index]);
                    Target::Destination(
                        XyzDestination::new(
                            *page_index,
                            Point::from_xy(x.raw() + ox, y.raw() + oy),
                        )
                        .into(),
                    )
                }
            };
            let alt_text = link.alt_text.clone().filter(|s| !s.is_empty()).or_else(|| {
                if tagging_enabled {
                    Some(match &link.target {
                        LinkTarget::Uri(uri) => uri.clone(),
                        LinkTarget::Internal {
                            anchor: Some(name), ..
                        } => format!("Jump to {name}"),
                        LinkTarget::Internal { page_index, .. } => {
                            format!("Jump to page {}", page_index + 1)
                        }
                    })
                } else {
                    None
                }
            });
            let annot = Annotation::new_link(KrillaLinkAnnotation::new(krect, target), alt_text);
            if tagging_enabled {
                let annot_ident = page.add_tagged_annotation(annot);
                tag_collector.push_annotation(link.struct_node, annot_ident);
            } else {
                page.add_annotation(annot);
            }
        }

        page.finish();
    }

    // Register unique PDF Named Destinations for HTML element `id="..."` anchors.
    let mut seen_anchors = HashSet::new();
    for anchor in &metadata.anchors {
        if anchor.page_index < page_count && seen_anchors.insert(anchor.name.as_str()) {
            let (ox, oy) = page_trim_offset(&pages[anchor.page_index]);
            let dest = NamedDestination::new(
                anchor.name.clone(),
                XyzDestination::new(
                    anchor.page_index,
                    Point::from_xy(anchor.x.raw() + ox, anchor.y.raw() + oy),
                ),
            );
            let _ = document.register_named_destination(dest);
        }
    }

    // Build hierarchical PDF outline (bookmarks) from document-order heading levels.
    if let Some(outline) = build_pdf_outline(&metadata.bookmarks, pages) {
        document.set_outline(outline);
    } else if metadata.standard == PdfStandard::PdfUa1 {
        document.set_outline(Outline::new());
    }

    // Attach logical structure tree when tagging is enabled.
    if tagging_enabled {
        let doc_lang = metadata
            .document_metadata
            .language
            .clone()
            .or_else(|| metadata.struct_tree.lang.clone());
        let tag_tree = build_krilla_tag_tree(&metadata.struct_tree, &tag_collector, doc_lang);
        document.set_tag_tree(tag_tree);
    }

    // Embed file attachments (`/EmbeddedFiles` and PDF/A-3 `/AF`).
    for att in &metadata.attachments {
        let filename = att.filename.trim();
        if filename.is_empty() {
            return Err(PdfError::Validation(vec![String::from(
                "embedded file attachment has an empty filename",
            )]));
        }
        let mime_type = match att
            .mime_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => match MimeType::new(raw) {
                Some(parsed) => Some(parsed),
                None => {
                    return Err(PdfError::Validation(vec![format!(
                        "invalid MIME type {raw:?} for attachment {filename:?}"
                    )]));
                }
            },
            None => None,
        };
        let modification_date = att
            .modification_date
            .or(effective_creation_date)
            .map(PdfDateTime::to_krilla);
        let embedded = EmbeddedFile {
            path: filename.to_owned(),
            mime_type,
            description: att
                .description
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            association_kind: att.relationship.to_krilla(),
            data: Data::from(att.data.clone()),
            modification_date,
            compress: att.compress,
            location: None,
        };
        if document.embed_file(embedded).is_none() {
            return Err(PdfError::Validation(vec![format!(
                "duplicate embedded file attachment filename {filename:?}"
            )]));
        }
    }

    document.finish().map_err(map_krilla_error)
}

const fn map_blend_mode(mode: MixBlendMode) -> KrillaBlendMode {
    match mode {
        MixBlendMode::Normal => KrillaBlendMode::Normal,
        MixBlendMode::Multiply => KrillaBlendMode::Multiply,
        MixBlendMode::Screen => KrillaBlendMode::Screen,
        MixBlendMode::Overlay => KrillaBlendMode::Overlay,
        MixBlendMode::Darken => KrillaBlendMode::Darken,
        MixBlendMode::Lighten => KrillaBlendMode::Lighten,
        MixBlendMode::ColorDodge => KrillaBlendMode::ColorDodge,
        MixBlendMode::ColorBurn => KrillaBlendMode::ColorBurn,
        MixBlendMode::HardLight => KrillaBlendMode::HardLight,
        MixBlendMode::SoftLight => KrillaBlendMode::SoftLight,
        MixBlendMode::Difference => KrillaBlendMode::Difference,
        MixBlendMode::Exclusion => KrillaBlendMode::Exclusion,
        MixBlendMode::Hue => KrillaBlendMode::Hue,
        MixBlendMode::Saturation => KrillaBlendMode::Saturation,
        MixBlendMode::Color => KrillaBlendMode::Color,
        MixBlendMode::Luminosity => KrillaBlendMode::Luminosity,
    }
}

fn build_krilla_metadata(
    metadata: &PdfDocumentMetadata,
    emit_xmp: bool,
    creation_date: Option<PdfDateTime>,
) -> Option<Metadata> {
    let doc = &metadata.document_metadata;
    let title = doc
        .title
        .as_deref()
        .or(metadata.title.as_deref())
        .filter(|s| !s.is_empty());
    let has_any = title.is_some()
        || doc.description.is_some()
        || !doc.authors.is_empty()
        || !doc.keywords.is_empty()
        || doc.language.is_some()
        || doc.creator.is_some()
        || doc.text_direction.is_some()
        || creation_date.is_some()
        || emit_xmp;

    if !has_any {
        return None;
    }

    let mut meta = Metadata::new().producer(String::from("Charta"));
    if let Some(t) = title {
        meta = meta.title(t.to_owned());
    }
    if let Some(desc) = &doc.description
        && !desc.is_empty()
    {
        meta = meta.description(desc.clone());
    }
    if !doc.authors.is_empty() {
        meta = meta.authors(doc.authors.clone());
    }
    if !doc.keywords.is_empty() {
        meta = meta.keywords(doc.keywords.clone());
    }
    if let Some(lang) = &doc.language
        && !lang.is_empty()
    {
        meta = meta.language(lang.clone());
    }
    if let Some(creator) = &doc.creator
        && !creator.is_empty()
    {
        meta = meta.creator(creator.clone());
    } else if emit_xmp {
        meta = meta.creator(String::from("Charta"));
    }
    if let Some(date) = creation_date {
        meta = meta.creation_date(date.to_krilla());
    }
    if let Some(dir) = doc.text_direction {
        meta = meta.text_direction(match dir {
            LayoutTextDirection::LeftToRight => KrillaTextDirection::LeftToRight,
            LayoutTextDirection::RightToLeft => KrillaTextDirection::RightToLeft,
        });
    }
    Some(meta)
}

fn map_krilla_error(err: KrillaError) -> PdfError {
    match err {
        KrillaError::Validation(errors) => {
            let messages = errors
                .into_iter()
                .map(|(v, _)| format_validation_error(&v))
                .collect();
            PdfError::Validation(messages)
        }
        other => PdfError::Serialization(format!("{other}")),
    }
}

fn format_validation_error(err: &ValidationError) -> String {
    match err {
        ValidationError::NoDocumentTitle => {
            String::from("missing document title (<title> or metadata.title)")
        }
        ValidationError::NoDocumentLanguage => {
            String::from("missing document language (<html lang=\"...\"> or metadata.language)")
        }
        ValidationError::MissingAltText(_) => {
            String::from("figure or formula is missing alternate text (alt/aria-label/<title>)")
        }
        ValidationError::MissingHeadingTitle => String::from("heading is missing a title"),
        ValidationError::MissingDocumentOutline => String::from("document outline is missing"),
        ValidationError::MissingAnnotationAltText(_) => {
            String::from("link annotation is missing alternate text")
        }
        ValidationError::MissingTagging => String::from("document structure tagging is missing"),
        ValidationError::ContainsNotDefGlyph(_, _, text) => {
            format!("font is missing glyph (.notdef) for text {text:?}")
        }
        ValidationError::NoCodepointMapping(_, _, _) => {
            String::from("glyph has no Unicode codepoint mapping")
        }
        ValidationError::InvalidCodepointMapping(_, _, ch, _) => {
            format!(
                "glyph maps to forbidden Unicode codepoint U+{:04X}",
                *ch as u32
            )
        }
        ValidationError::UnicodePrivateArea(_, _, ch, _) => {
            format!(
                "glyph maps to Unicode private-use area codepoint U+{:04X} (forbidden by PDF/A-2a/3a/4)",
                *ch as u32
            )
        }
        ValidationError::MissingCMYKProfile => {
            String::from("CMYK color used without a CMYK ICC profile (required by PDF/A)")
        }
        ValidationError::RestrictedLicense(_) => {
            String::from("font license forbids embedding for universal accessibility")
        }
        ValidationError::MissingDocumentDate => {
            String::from("document is missing a creation date (required by PDF/A)")
        }
        ValidationError::ImageInterpolation(_) => {
            String::from("image interpolation is forbidden by PDF/A")
        }
        ValidationError::EmbeddedFile(EmbedError::Existence, _) => String::from(
            "embedded file attachments are forbidden by the selected PDF standard (use PDF/A-3b, PDF/A-3a, PDF/A-4f, or PDF/A-4e)",
        ),
        ValidationError::EmbeddedFile(EmbedError::MissingDate, _) => {
            String::from("embedded file attachment is missing a modification date")
        }
        ValidationError::EmbeddedFile(EmbedError::MissingDescription, _) => {
            String::from("embedded file attachment is missing a human-readable description")
        }
        ValidationError::EmbeddedFile(EmbedError::MissingMimeType, _) => {
            String::from("embedded file attachment is missing a MIME type")
        }
        other => format!("{other:?}"),
    }
}

fn map_artifact_kind_non_bg(kind: ArtifactKind) -> ArtifactType {
    match kind {
        ArtifactKind::Header => ArtifactType::Header,
        ArtifactKind::Footer => ArtifactType::Footer,
        ArtifactKind::PageNumber => ArtifactType::PageNumber,
        ArtifactKind::PaginationOther => ArtifactType::PaginationOther,
        ArtifactKind::Layout | ArtifactKind::Background => ArtifactType::Layout,
    }
}

fn make_artifact_content_tag(tag: FragmentTag, bbox: Option<KrillaRect>) -> ContentTag<'static> {
    let artifact = match tag {
        FragmentTag::Artifact(ArtifactKind::Background) => match bbox {
            Some(rect) => Artifact::new(ArtifactType::Background, Some(rect)),
            None => Artifact::with_kind(ArtifactType::Layout),
        },
        FragmentTag::Artifact(kind) => Artifact::with_kind(map_artifact_kind_non_bg(kind)),
        FragmentTag::Struct(_) | FragmentTag::None => Artifact::with_kind(ArtifactType::Layout),
    };
    ContentTag::Artifact(artifact)
}

fn make_span_tag(struct_tree: &StructTree, sid: StructNodeId) -> SpanTag<'_> {
    let Some(node) = struct_tree.get(sid) else {
        return SpanTag::empty();
    };
    SpanTag::empty()
        .with_lang(node.lang.as_deref())
        .with_expanded(node.expanded.as_deref())
        .with_actual_text(node.actual_text.as_deref())
}

/// Collects `krilla` content MCID & annotation `Identifier`s emitted across all pages
/// while preserving exact paint/reading sequence numbers.
struct TagLeafCollector {
    next_seq: u64,
    content_leaves: Vec<Vec<(u64, Identifier)>>,
    annot_leaves: Vec<Vec<Identifier>>,
    orphan_content: Vec<(u64, Identifier)>,
    orphan_annots: Vec<Identifier>,
}

impl TagLeafCollector {
    fn new(enabled: bool, struct_node_count: usize) -> Self {
        if !enabled {
            return Self {
                next_seq: 0,
                content_leaves: Vec::new(),
                annot_leaves: Vec::new(),
                orphan_content: Vec::new(),
                orphan_annots: Vec::new(),
            };
        }
        Self {
            next_seq: 1,
            content_leaves: vec![Vec::new(); struct_node_count],
            annot_leaves: vec![Vec::new(); struct_node_count],
            orphan_content: Vec::new(),
            orphan_annots: Vec::new(),
        }
    }

    fn push_content(&mut self, sid: Option<StructNodeId>, ident: Identifier) {
        let seq = self.next_seq;
        self.next_seq += 1;
        if let Some(id) = sid
            && let Some(slot) = self.content_leaves.get_mut(id.index())
        {
            slot.push((seq, ident));
        } else {
            self.orphan_content.push((seq, ident));
        }
    }

    fn push_annotation(&mut self, sid: Option<StructNodeId>, ident: Identifier) {
        if let Some(id) = sid
            && let Some(slot) = self.annot_leaves.get_mut(id.index())
        {
            slot.push(ident);
        } else {
            self.orphan_annots.push(ident);
        }
    }
}

fn build_krilla_tag_tree(
    struct_tree: &StructTree,
    collector: &TagLeafCollector,
    doc_lang: Option<String>,
) -> TagTree {
    let mut tree = TagTree::new().with_lang(doc_lang.filter(|l| !l.is_empty()));

    if let Some(root_id) = struct_tree.root() {
        let n = struct_tree.nodes.len();
        // Pass 1: mark every structure node that has at least one descendant leaf identifier.
        let mut has_content = vec![false; n];
        mark_surviving_nodes(struct_tree, collector, root_id, &mut has_content);

        // Collect unique surviving element IDs so `TH`/`TD` `headers="..."` only references
        // `TagId`s that actually appear in the serialized tree (and never duplicates an ID).
        let mut seen_ids: HashSet<&str> = HashSet::new();
        let mut assign_id = vec![false; n];
        for (idx, node) in struct_tree.nodes.iter().enumerate() {
            if has_content[idx]
                && let Some(raw_id) = node.id.as_deref()
                && !raw_id.is_empty()
                && seen_ids.insert(raw_id)
            {
                assign_id[idx] = true;
            }
        }

        // Pass 2: assemble root children directly into `TagTree` (krilla already wraps the root
        // in a `Document` structure element).
        let root_children = build_node_children(
            struct_tree,
            collector,
            root_id,
            &has_content,
            &assign_id,
            &seen_ids,
        );
        for (_, child) in root_children {
            tree.push(child);
        }
    }

    // Attach any untagged/orphan content leaves or annotations so every emitted `Identifier`
    // has exactly one parent in the tag tree.
    for (_, ident) in &collector.orphan_content {
        let mut p = TagGroup::new(KrillaTag::P);
        p.push(*ident);
        tree.push(p);
    }
    for annot_ident in &collector.orphan_annots {
        let mut link = TagGroup::new(KrillaTag::Link);
        link.push(*annot_ident);
        tree.push(link);
    }

    tree
}

fn mark_surviving_nodes(
    struct_tree: &StructTree,
    collector: &TagLeafCollector,
    node_id: StructNodeId,
    has_content: &mut [bool],
) -> bool {
    let idx = node_id.index();
    let Some(node) = struct_tree.get(node_id) else {
        return false;
    };
    let mut alive =
        !collector.content_leaves[idx].is_empty() || !collector.annot_leaves[idx].is_empty();
    for &child_id in &node.children {
        if mark_surviving_nodes(struct_tree, collector, child_id, has_content) {
            alive = true;
        }
    }
    has_content[idx] = alive;
    alive
}

fn build_node_children(
    struct_tree: &StructTree,
    collector: &TagLeafCollector,
    node_id: StructNodeId,
    has_content: &[bool],
    assign_id: &[bool],
    valid_ids: &HashSet<&str>,
) -> Vec<(u64, TagNode)> {
    let idx = node_id.index();
    let Some(node) = struct_tree.get(node_id) else {
        return Vec::new();
    };

    let mut ordered: Vec<(u64, TagNode)> = Vec::new();

    // Link annotations go first inside their owning `Link` group per krilla/PDF/UA best practice.
    for &annot_id in &collector.annot_leaves[idx] {
        ordered.push((0, TagNode::Leaf(annot_id)));
    }

    // Direct content MCIDs owned by this node.
    for &(seq, ident) in &collector.content_leaves[idx] {
        ordered.push((seq, TagNode::Leaf(ident)));
    }

    // Surviving semantic child groups.
    for &child_id in &node.children {
        if !has_content[child_id.index()] {
            continue;
        }
        if let Some((min_seq, group)) = build_tag_group(
            struct_tree,
            collector,
            child_id,
            has_content,
            assign_id,
            valid_ids,
        ) {
            ordered.push((min_seq, TagNode::Group(group)));
        }
    }

    ordered.sort_by_key(|(seq, _)| *seq);
    ordered
}

fn build_tag_group(
    struct_tree: &StructTree,
    collector: &TagLeafCollector,
    node_id: StructNodeId,
    has_content: &[bool],
    assign_id: &[bool],
    valid_ids: &HashSet<&str>,
) -> Option<(u64, TagGroup)> {
    let idx = node_id.index();
    let node = struct_tree.get(node_id)?;
    let children = build_node_children(
        struct_tree,
        collector,
        node_id,
        has_content,
        assign_id,
        valid_ids,
    );
    if children.is_empty() {
        return None;
    }

    // Sort key in parent: earliest real content sequence number (ignoring seq=0 annotations if
    // content exists, so `<a href="...">` sorts at its exact inline reading position).
    let min_seq = children
        .iter()
        .filter(|(seq, _)| *seq > 0)
        .map(|(seq, _)| *seq)
        .min()
        .unwrap_or(0);

    let mut tag_kind = build_krilla_tag_kind(node, valid_ids);
    if assign_id[idx]
        && let Some(raw_id) = node.id.as_deref()
    {
        tag_kind.set_id(Some(TagId::from(raw_id.as_bytes().iter().copied())));
    }
    if let Some(lang) = &node.lang
        && !lang.is_empty()
    {
        tag_kind.set_lang(Some(lang.clone()));
    }
    if let Some(expanded) = &node.expanded
        && !expanded.is_empty()
    {
        tag_kind.set_expanded(Some(expanded.clone()));
    }
    if let Some(actual) = &node.actual_text
        && !actual.is_empty()
    {
        tag_kind.set_actual_text(Some(actual.clone()));
    }
    // `Figure` already receives `alt_text` in its constructor; apply `aria-label` to others.
    if !matches!(node.role, StructRole::Figure)
        && let Some(alt) = &node.alt_text
        && !alt.is_empty()
    {
        tag_kind.set_alt_text(Some(alt.clone()));
    }

    let mut group = TagGroup::new(tag_kind);
    for (_, child) in children {
        group.push(child);
    }
    Some((min_seq, group))
}

fn build_krilla_tag_kind(node: &charta_layout::StructNode, valid_ids: &HashSet<&str>) -> TagKind {
    match &node.role {
        StructRole::Document | StructRole::Div => KrillaTag::Div.into(),
        StructRole::Part => KrillaTag::Part.into(),
        StructRole::Article => KrillaTag::Article.into(),
        StructRole::Section => KrillaTag::Section.into(),
        StructRole::Heading { level, title } => {
            let nz = NonZeroU16::new(u16::from((*level).clamp(1, 6))).unwrap_or(NonZeroU16::MIN);
            let title_opt = (!title.is_empty()).then(|| title.clone());
            KrillaTag::Hn(nz, title_opt).into()
        }
        StructRole::Paragraph => KrillaTag::P.into(),
        StructRole::BlockQuote => KrillaTag::BlockQuote.into(),
        StructRole::Caption => KrillaTag::Caption.into(),
        StructRole::List { numbering } => KrillaTag::L(map_list_numbering(*numbering)).into(),
        StructRole::ListItem => KrillaTag::LI.into(),
        StructRole::ListLabel => KrillaTag::Lbl.into(),
        StructRole::ListBody => KrillaTag::LBody.into(),
        StructRole::Table { summary } => KrillaTag::Table.with_summary(summary.clone()).into(),
        StructRole::THead => KrillaTag::THead.into(),
        StructRole::TBody => KrillaTag::TBody.into(),
        StructRole::TFoot => KrillaTag::TFoot.into(),
        StructRole::TR => KrillaTag::TR.into(),
        StructRole::TH {
            scope,
            col_span,
            row_span,
            headers,
        } => {
            let mut tag = KrillaTag::TH(map_th_scope(*scope));
            if *col_span > 1 {
                tag = tag.with_col_span(NonZeroU32::new(*col_span));
            }
            if *row_span > 1 {
                tag = tag.with_row_span(NonZeroU32::new(*row_span));
            }
            let valid_refs = collect_valid_header_ids(headers, valid_ids);
            if !valid_refs.is_empty() {
                tag = tag.with_headers(Some(valid_refs));
            }
            tag.into()
        }
        StructRole::TD {
            col_span,
            row_span,
            headers,
        } => {
            let mut tag = KrillaTag::TD;
            if *col_span > 1 {
                tag = tag.with_col_span(NonZeroU32::new(*col_span));
            }
            if *row_span > 1 {
                tag = tag.with_row_span(NonZeroU32::new(*row_span));
            }
            let valid_refs = collect_valid_header_ids(headers, valid_ids);
            if !valid_refs.is_empty() {
                tag = tag.with_headers(Some(valid_refs));
            }
            tag.into()
        }
        StructRole::Figure => KrillaTag::Figure(node.alt_text.clone()).into(),
        StructRole::Code => KrillaTag::Code.into(),
        StructRole::InlineQuote => KrillaTag::InlineQuote.into(),
        StructRole::Strong => KrillaTag::Strong.into(),
        StructRole::Em => KrillaTag::Em.into(),
        StructRole::Span => KrillaTag::Span.into(),
        StructRole::Link { .. } => KrillaTag::Link.into(),
    }
}

fn collect_valid_header_ids(headers: &[String], valid_ids: &HashSet<&str>) -> Vec<TagId> {
    headers
        .iter()
        .filter(|h| valid_ids.contains(h.as_str()))
        .map(|h| TagId::from(h.as_bytes().iter().copied()))
        .collect()
}

const fn map_list_numbering(n: LayoutListNumbering) -> KrillaListNumbering {
    match n {
        LayoutListNumbering::None => KrillaListNumbering::None,
        LayoutListNumbering::Disc => KrillaListNumbering::Disc,
        LayoutListNumbering::Circle => KrillaListNumbering::Circle,
        LayoutListNumbering::Square => KrillaListNumbering::Square,
        LayoutListNumbering::Decimal => KrillaListNumbering::Decimal,
        LayoutListNumbering::LowerRoman => KrillaListNumbering::LowerRoman,
        LayoutListNumbering::UpperRoman => KrillaListNumbering::UpperRoman,
        LayoutListNumbering::LowerAlpha => KrillaListNumbering::LowerAlpha,
        LayoutListNumbering::UpperAlpha => KrillaListNumbering::UpperAlpha,
    }
}

const fn map_th_scope(s: LayoutTableHeaderScope) -> KrillaTableHeaderScope {
    match s {
        LayoutTableHeaderScope::Row => KrillaTableHeaderScope::Row,
        LayoutTableHeaderScope::Column => KrillaTableHeaderScope::Column,
        LayoutTableHeaderScope::Both => KrillaTableHeaderScope::Both,
    }
}

fn page_trim_offset(page: &PageDisplayList) -> (f32, f32) {
    match page.trim_box {
        Some(tb) => (tb.x.raw(), tb.y.raw()),
        None => (0.0, 0.0),
    }
}

fn build_pdf_outline(bookmarks: &[BookmarkItem], pages: &[PageDisplayList]) -> Option<Outline> {
    let mut outline = Outline::new();
    let mut stack: Vec<(u8, OutlineNode)> = Vec::new();
    let mut count = 0_usize;

    for bm in bookmarks {
        if bm.page_index >= pages.len() || bm.title.is_empty() {
            continue;
        }
        let (ox, oy) = page_trim_offset(&pages[bm.page_index]);
        let dest = XyzDestination::new(
            bm.page_index,
            Point::from_xy(bm.x.raw() + ox, bm.y.raw() + oy),
        );
        let node = OutlineNode::new(bm.title.clone(), dest).with_open(bm.open);

        while let Some(&(top_level, _)) = stack.last() {
            if top_level >= bm.level {
                let (_, finished) = stack.pop().expect("non-empty stack");
                if let Some((_, parent)) = stack.last_mut() {
                    parent.push_child(finished);
                } else {
                    outline.push_child(finished);
                }
            } else {
                break;
            }
        }

        stack.push((bm.level, node));
        count += 1;
    }

    while let Some((_, finished)) = stack.pop() {
        if let Some((_, parent)) = stack.last_mut() {
            parent.push_child(finished);
        } else {
            outline.push_child(finished);
        }
    }

    if count > 0 { Some(outline) } else { None }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for chunk in bytes.chunks(8) {
        let mut word = 0_u64;
        for (i, &b) in chunk.iter().enumerate() {
            word |= u64::from(b) << (i * 8);
        }
        hash ^= word;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= bytes.len() as u64;
    hash.wrapping_mul(0x0100_0000_01b3)
}

fn resolve_krilla_font(
    font_ref: &FontRef,
    blob_hashes: &mut HashMap<u64, u64>,
    static_cache: &mut HashMap<(u64, u32), Font>,
    cache: &mut HashMap<FontCacheKey, Font>,
) -> Result<Font, PdfError> {
    // Fast path for non-variable fonts (avoids allocating `Vec` for cache key on every glyph run).
    if font_ref.variations.is_empty()
        && let Some(existing) = static_cache.get(&(font_ref.id, font_ref.index))
    {
        return Ok(existing.clone());
    }

    // Deduplicate identical font files loaded across independent worker FontContexts by content hash.
    let content_hash = *blob_hashes
        .entry(font_ref.id)
        .or_insert_with(|| fnv1a_64(font_ref.data.as_ref().as_ref()));

    let key: FontCacheKey = (
        content_hash,
        font_ref.index,
        font_ref
            .variations
            .iter()
            .map(|(tag, val)| (*tag, val.to_bits()))
            .collect(),
    );

    if let Some(existing) = cache.get(&key) {
        if font_ref.variations.is_empty() {
            static_cache.insert((font_ref.id, font_ref.index), existing.clone());
        }
        return Ok(existing.clone());
    }

    let data = Data::from(Arc::clone(&font_ref.data));
    let vars: Vec<(Tag, f32)> = font_ref
        .variations
        .iter()
        .map(|(tag, val)| (Tag::new(tag), *val))
        .collect();

    let font = Font::new_variable(data, font_ref.index, &vars).ok_or(PdfError::FontLoadFailed {
        font_id: font_ref.id,
        index: font_ref.index,
    })?;

    if font_ref.variations.is_empty() {
        static_cache.insert((font_ref.id, font_ref.index), font.clone());
    }
    cache.insert(key, font.clone());
    Ok(font)
}

fn shared_svg_fontdb() -> &'static Arc<usvg::fontdb::Database> {
    static FONTDB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    FONTDB.get_or_init(|| {
        #[cfg(all(feature = "system-fonts", not(target_arch = "wasm32")))]
        let db = {
            let mut db = usvg::fontdb::Database::new();
            db.load_system_fonts();
            db
        };
        #[cfg(not(all(feature = "system-fonts", not(target_arch = "wasm32"))))]
        let db = usvg::fontdb::Database::new();
        Arc::new(db)
    })
}

fn resolve_svg_fontdb(
    metadata: &PdfDocumentMetadata,
    cache: &mut Option<Arc<usvg::fontdb::Database>>,
) -> Arc<usvg::fontdb::Database> {
    if metadata.svg_fonts.is_empty() && !metadata.svg_disable_system_fonts {
        return Arc::clone(shared_svg_fontdb());
    }
    Arc::clone(cache.get_or_insert_with(|| {
        let mut db = usvg::fontdb::Database::new();
        #[cfg(all(feature = "system-fonts", not(target_arch = "wasm32")))]
        if !metadata.svg_disable_system_fonts {
            db.load_system_fonts();
        }
        let mut first_family: Option<String> = None;
        for blob in &metadata.svg_fonts {
            let ids = db.load_font_source(usvg::fontdb::Source::Binary(Arc::new(blob.to_vec())));
            if first_family.is_none()
                && let Some(face) = ids.first().and_then(|id| db.face(*id))
                && let Some((name, _)) = face.families.first()
            {
                first_family = Some(name.clone());
            }
        }
        if let Some(fam) = first_family {
            if metadata.svg_disable_system_fonts
                || !cfg!(all(feature = "system-fonts", not(target_arch = "wasm32")))
            {
                db.set_sans_serif_family(fam.clone());
                db.set_serif_family(fam.clone());
                db.set_monospace_family(fam);
            }
        }
        Arc::new(db)
    }))
}

fn make_gradient_stops(stops: &[(f32, Color)]) -> Vec<Stop> {
    stops
        .iter()
        .map(|&(offset, color)| Stop {
            offset: NormalizedF32::new(offset.clamp(0.0, 1.0)).unwrap_or(NormalizedF32::ZERO),
            color: rgb::Color::new(color.r, color.g, color.b).into(),
            opacity: NormalizedF32::new(f32::from(color.a) / 255.0).unwrap_or(NormalizedF32::ONE),
        })
        .collect()
}

fn build_box_path(rect: Rect, radii: CornerRadii) -> Option<Path> {
    if radii.is_zero() {
        let krect = KrillaRect::from_xywh(
            rect.x.raw(),
            rect.y.raw(),
            rect.width.raw(),
            rect.height.raw(),
        )?;
        let mut pb = PathBuilder::new();
        pb.push_rect(krect);
        pb.finish()
    } else {
        build_rounded_rect_path(rect, radii)
    }
}

fn build_ring_path(
    outer_rect: Rect,
    outer_radii: CornerRadii,
    inner_rect: Rect,
    inner_radii: CornerRadii,
) -> Option<Path> {
    let mut pb = PathBuilder::new();
    if !push_rounded_rect(&mut pb, outer_rect, outer_radii) {
        return None;
    }
    let _ = push_rounded_rect(&mut pb, inner_rect, inner_radii);
    pb.finish()
}

fn build_wavy_line_path(x1: f32, y: f32, x2: f32, width: f32) -> Option<Path> {
    let span = x2 - x1;
    if span <= 0.0 || width <= 0.0 {
        return None;
    }
    let half_wave = (width * 2.2).max(2.0);
    let amp = (width * 1.1).max(0.8);
    let mut pb = PathBuilder::new();
    pb.move_to(x1, y);
    let mut x = x1;
    let mut dir = -1.0_f32;
    while x < x2 {
        let next_x = (x + half_wave).min(x2);
        let mid_x = f32::midpoint(x, next_x);
        let frac = (next_x - x) / half_wave;
        pb.quad_to(mid_x, y + dir * amp * frac, next_x, y);
        x = next_x;
        dir = -dir;
    }
    pb.finish()
}

fn push_rounded_rect(pb: &mut PathBuilder, rect: Rect, radii: CornerRadii) -> bool {
    const KAPPA: f32 = 0.552_284_8;

    let x = rect.x.raw();
    let y = rect.y.raw();
    let w = rect.width.raw();
    let h = rect.height.raw();
    if w <= 0.0 || h <= 0.0 {
        return false;
    }

    if radii.is_zero() {
        if let Some(krect) = KrillaRect::from_xywh(x, y, w, h) {
            pb.push_rect(krect);
            return true;
        }
        return false;
    }

    let mut tl = radii.top_left.raw().max(0.0);
    let mut tr = radii.top_right.raw().max(0.0);
    let mut br = radii.bottom_right.raw().max(0.0);
    let mut bl = radii.bottom_left.raw().max(0.0);

    // Scale down proportionally if adjacent corner radii exceed box dimensions.
    let mut scale = 1.0_f32;
    if tl + tr > w && (tl + tr) > 0.0 {
        scale = scale.min(w / (tl + tr));
    }
    if bl + br > w && (bl + br) > 0.0 {
        scale = scale.min(w / (bl + br));
    }
    if tl + bl > h && (tl + bl) > 0.0 {
        scale = scale.min(h / (tl + bl));
    }
    if tr + br > h && (tr + br) > 0.0 {
        scale = scale.min(h / (tr + br));
    }
    tl *= scale;
    tr *= scale;
    br *= scale;
    bl *= scale;

    pb.move_to(x + tl, y);
    pb.line_to(x + w - tr, y);
    if tr > 0.0 {
        let ctrl = tr * KAPPA;
        pb.cubic_to(x + w - tr + ctrl, y, x + w, y + tr - ctrl, x + w, y + tr);
    }
    pb.line_to(x + w, y + h - br);
    if br > 0.0 {
        let ctrl = br * KAPPA;
        pb.cubic_to(
            x + w,
            y + h - br + ctrl,
            x + w - br + ctrl,
            y + h,
            x + w - br,
            y + h,
        );
    }
    pb.line_to(x + bl, y + h);
    if bl > 0.0 {
        let ctrl = bl * KAPPA;
        pb.cubic_to(x + bl - ctrl, y + h, x, y + h - bl + ctrl, x, y + h - bl);
    }
    pb.line_to(x, y + tl);
    if tl > 0.0 {
        let ctrl = tl * KAPPA;
        pb.cubic_to(x, y + tl - ctrl, x + tl - ctrl, y, x + tl, y);
    }
    pb.close();
    true
}

/// Builds a CSS rounded-rectangle path using cubic Bezier quarter-circle arcs,
/// clamping corner radii per CSS Backgrounds & Borders Level 3 §5.5.
fn build_rounded_rect_path(rect: Rect, radii: CornerRadii) -> Option<Path> {
    let mut pb = PathBuilder::new();
    if !push_rounded_rect(&mut pb, rect, radii) {
        return None;
    }
    pb.finish()
}

fn resolve_clip_radius(r: ShapeRadius, dist_closest: f32, dist_farthest: f32, ref_len: f32) -> f32 {
    match r {
        ShapeRadius::ClosestSide => dist_closest.max(0.0),
        ShapeRadius::FarthestSide => dist_farthest.max(0.0),
        ShapeRadius::Length(len) => len.resolve(Pt(ref_len)).raw().max(0.0),
    }
}

fn push_ellipse_path(pb: &mut PathBuilder, cx: f32, cy: f32, rx: f32, ry: f32) {
    const KAPPA: f32 = 0.552_284_8;
    let kx = rx * KAPPA;
    let ky = ry * KAPPA;
    pb.move_to(cx + rx, cy);
    pb.cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
    pb.cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
    pb.cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
    pb.cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
    pb.close();
}

fn empty_clip_path() -> Option<(Path, FillRule)> {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(0.0, 0.0);
    pb.close();
    pb.finish().map(|p| (p, FillRule::NonZero))
}

/// Converts a CSS `clip-path` basic shape into a `krilla` [`Path`] and [`FillRule`]
/// relative to `rect` (the element's border box).
///
/// Degenerate shapes (`inset(60%)`, `circle(0)`, `ellipse(0, 10pt)`, `< 3`-point polygon,
/// zero-size box) return an empty zero-area clip path so the element is clipped out per
/// CSS Masking Level 1 rather than left unclipped.
#[allow(clippy::too_many_lines)]
fn build_clip_path(rect: Rect, shape: &ClipPath) -> Option<(Path, FillRule)> {
    if matches!(shape, ClipPath::None) {
        return None;
    }
    let x = rect.x.raw();
    let y = rect.y.raw();
    let w = rect.width.raw();
    let h = rect.height.raw();
    if w <= 0.0 || h <= 0.0 {
        return empty_clip_path();
    }

    match shape {
        ClipPath::None => None,
        ClipPath::Inset {
            top,
            right,
            bottom,
            left,
            round,
        } => {
            let pad_top = top.resolve(Pt(h)).raw();
            let pad_right = right.resolve(Pt(w)).raw();
            let pad_bottom = bottom.resolve(Pt(h)).raw();
            let pad_left = left.resolve(Pt(w)).raw();
            let iw = (w - pad_left - pad_right).max(0.0);
            let ih = (h - pad_top - pad_bottom).max(0.0);
            if iw <= 0.0 || ih <= 0.0 {
                return empty_clip_path();
            }
            let inset_rect = Rect {
                x: Pt(x + pad_left),
                y: Pt(y + pad_top),
                width: Pt(iw),
                height: Pt(ih),
            };
            let rad_ref = Pt(iw.min(ih));
            let radii = CornerRadii {
                top_left: Pt(round.top_left.resolve(rad_ref).raw().max(0.0)),
                top_right: Pt(round.top_right.resolve(rad_ref).raw().max(0.0)),
                bottom_right: Pt(round.bottom_right.resolve(rad_ref).raw().max(0.0)),
                bottom_left: Pt(round.bottom_left.resolve(rad_ref).raw().max(0.0)),
            };
            build_box_path(inset_rect, radii)
                .map(|p| (p, FillRule::NonZero))
                .or_else(empty_clip_path)
        }
        ClipPath::Circle { radius, center } => {
            let cx = x + center.x.resolve(Pt(w)).raw();
            let cy = y + center.y.resolve(Pt(h)).raw();
            let dx_l = (cx - x).abs();
            let dx_r = (x + w - cx).abs();
            let dy_t = (cy - y).abs();
            let dy_b = (y + h - cy).abs();
            let closest = dx_l.min(dx_r).min(dy_t).min(dy_b);
            let farthest = dx_l.max(dx_r).max(dy_t).max(dy_b);
            let ref_diag = (w * w + h * h).sqrt() * std::f32::consts::FRAC_1_SQRT_2;
            let radius_pt = resolve_clip_radius(*radius, closest, farthest, ref_diag);
            if radius_pt <= 0.0 {
                return empty_clip_path();
            }
            let mut pb = PathBuilder::new();
            push_ellipse_path(&mut pb, cx, cy, radius_pt, radius_pt);
            pb.finish()
                .map(|p| (p, FillRule::NonZero))
                .or_else(empty_clip_path)
        }
        ClipPath::Ellipse { rx, ry, center } => {
            let cx = x + center.x.resolve(Pt(w)).raw();
            let cy = y + center.y.resolve(Pt(h)).raw();
            let dx_l = (cx - x).abs();
            let dx_r = (x + w - cx).abs();
            let dy_t = (cy - y).abs();
            let dy_b = (y + h - cy).abs();
            let rad_h = resolve_clip_radius(*rx, dx_l.min(dx_r), dx_l.max(dx_r), w);
            let rad_v = resolve_clip_radius(*ry, dy_t.min(dy_b), dy_t.max(dy_b), h);
            if rad_h <= 0.0 || rad_v <= 0.0 {
                return empty_clip_path();
            }
            let mut pb = PathBuilder::new();
            push_ellipse_path(&mut pb, cx, cy, rad_h, rad_v);
            pb.finish()
                .map(|p| (p, FillRule::NonZero))
                .or_else(empty_clip_path)
        }
        ClipPath::Polygon { fill_rule, points } => {
            if points.len() < 3 {
                return empty_clip_path();
            }
            let mut pb = PathBuilder::new();
            for (i, (px, py)) in points.iter().enumerate() {
                let abs_x = x + px.resolve(Pt(w)).raw();
                let abs_y = y + py.resolve(Pt(h)).raw();
                if i == 0 {
                    pb.move_to(abs_x, abs_y);
                } else {
                    pb.line_to(abs_x, abs_y);
                }
            }
            pb.close();
            let rule = match fill_rule {
                ClipFillRule::NonZero => FillRule::NonZero,
                ClipFillRule::EvenOdd => FillRule::EvenOdd,
            };
            pb.finish().map(|p| (p, rule)).or_else(empty_clip_path)
        }
    }
}

fn cmyk_channel_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn make_paint_and_opacity(
    color: Color,
    cmyk: Option<CmykColor>,
    allow_device_cmyk: bool,
) -> (krilla::paint::Paint, NormalizedF32) {
    if allow_device_cmyk && let Some(c) = cmyk {
        let paint = krilla_cmyk::Color::new(
            cmyk_channel_u8(c.c),
            cmyk_channel_u8(c.m),
            cmyk_channel_u8(c.y),
            cmyk_channel_u8(c.k),
        )
        .into();
        let opacity = NormalizedF32::new(c.a.clamp(0.0, 1.0)).unwrap_or(NormalizedF32::ONE);
        (paint, opacity)
    } else {
        let paint = rgb::Color::new(color.r, color.g, color.b).into();
        let opacity = NormalizedF32::new(f32::from(color.a) / 255.0).unwrap_or(NormalizedF32::ONE);
        (paint, opacity)
    }
}

fn make_fill(color: Color, cmyk: Option<CmykColor>, allow_device_cmyk: bool) -> Fill {
    let (paint, opacity) = make_paint_and_opacity(color, cmyk, allow_device_cmyk);
    Fill {
        paint,
        opacity,
        rule: FillRule::NonZero,
    }
}

fn make_stroke(
    color: Color,
    width: f32,
    style: BorderStyle,
    cmyk: Option<CmykColor>,
    allow_device_cmyk: bool,
) -> Stroke {
    let (line_cap, dash) = match style {
        BorderStyle::Dashed => (
            LineCap::Butt,
            Some(StrokeDash {
                array: vec![(width * 3.0).max(2.0), (width * 2.0).max(1.5)],
                offset: 0.0,
            }),
        ),
        BorderStyle::Dotted => (
            LineCap::Round,
            Some(StrokeDash {
                array: vec![0.01, (width * 2.0).max(1.5)],
                offset: 0.0,
            }),
        ),
        BorderStyle::None | BorderStyle::Hidden | BorderStyle::Solid | BorderStyle::Double => {
            (LineCap::Butt, None)
        }
    };
    let (paint, opacity) = make_paint_and_opacity(color, cmyk, allow_device_cmyk);

    Stroke {
        paint,
        width,
        miter_limit: 4.0,
        line_cap,
        line_join: LineJoin::Miter,
        opacity,
        dash,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use charta_css::{Color, PageSize, Pt};
    use charta_layout::Rect;

    #[test]
    fn emits_valid_deterministic_pdf_with_krilla() {
        let page = PageDisplayList {
            page_number: 1,
            size: PageSize::A4,
            trim_box: None,
            bleed_box: None,
            links: Vec::new(),
            commands: vec![
                DrawCommand::FillRect {
                    rect: Rect {
                        x: Pt(36.0),
                        y: Pt(36.0),
                        width: Pt(200.0),
                        height: Pt(40.0),
                    },
                    color: Color::rgb(37, 99, 235),
                    tag: FragmentTag::None,
                },
                DrawCommand::FillRoundedRect {
                    rect: Rect {
                        x: Pt(36.0),
                        y: Pt(110.0),
                        width: Pt(120.0),
                        height: Pt(32.0),
                    },
                    radii: CornerRadii::uniform(Pt(6.0)),
                    color: Color::rgb(241, 245, 249),
                    tag: FragmentTag::None,
                },
                DrawCommand::StrokeRoundedRect {
                    rect: Rect {
                        x: Pt(36.5),
                        y: Pt(110.5),
                        width: Pt(119.0),
                        height: Pt(31.0),
                    },
                    radii: CornerRadii::uniform(Pt(5.5)),
                    width: Pt(1.0),
                    style: BorderStyle::Solid,
                    color: Color::rgb(148, 163, 184),
                    tag: FragmentTag::None,
                },
                DrawCommand::DrawImage {
                    rect: Rect {
                        x: Pt(36.0),
                        y: Pt(160.0),
                        width: Pt(120.0),
                        height: Pt(60.0),
                    },
                    clip_rect: None,
                    source: ImageSource::Svg(Arc::new(
                        br##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60" viewBox="0 0 120 60"><rect x="4" y="4" width="112" height="52" rx="6" fill="#2563eb"/></svg>"##.to_vec(),
                    )),
                    tag: FragmentTag::None,
                },
                DrawCommand::StrokeLine {
                    x1: Pt(36.0),
                    y1: Pt(90.0),
                    x2: Pt(236.0),
                    y2: Pt(90.0),
                    width: Pt(1.5),
                    style: BorderStyle::Dashed,
                    color: Color::BLACK,
                    tag: FragmentTag::None,
                },
            ],
        };

        let first = emit_pdf(std::slice::from_ref(&page)).unwrap();
        let second = emit_pdf(&[page]).unwrap();

        assert!(first.starts_with(b"%PDF-1."));
        assert!(first.ends_with(b"%%EOF") || first.ends_with(b"%%EOF\n"));
        assert_eq!(
            first, second,
            "PDF output must be byte-for-byte deterministic"
        );
    }

    #[test]
    fn rejects_empty_document() {
        assert!(matches!(emit_pdf(&[]), Err(PdfError::EmptyDocument)));
    }

    #[test]
    fn emits_links_named_destinations_and_hierarchical_outlines() {
        use charta_layout::LinkAnnotation;

        let p1 = PageDisplayList {
            page_number: 1,
            size: PageSize::A4,
            trim_box: None,
            bleed_box: None,
            commands: Vec::new(),
            links: vec![
                LinkAnnotation {
                    rect: Rect {
                        x: Pt(40.0),
                        y: Pt(80.0),
                        width: Pt(120.0),
                        height: Pt(14.0),
                    },
                    target: LinkTarget::Uri(String::from("https://charta.dev")),
                    alt_text: Some(String::from("Charta Website")),
                    struct_node: None,
                },
                LinkAnnotation {
                    rect: Rect {
                        x: Pt(40.0),
                        y: Pt(100.0),
                        width: Pt(100.0),
                        height: Pt(14.0),
                    },
                    target: LinkTarget::Internal {
                        page_index: 1,
                        x: Pt(40.0),
                        y: Pt(60.0),
                        anchor: Some(String::from("chapter-2")),
                    },
                    alt_text: None,
                    struct_node: None,
                },
            ],
        };
        let p2 = PageDisplayList {
            page_number: 2,
            size: PageSize::A4.landscape(),
            trim_box: None,
            bleed_box: None,
            commands: Vec::new(),
            links: Vec::new(),
        };

        let meta = PdfDocumentMetadata {
            title: Some(String::from("Charta Paged Media")),
            bookmarks: vec![
                BookmarkItem {
                    title: String::from("Chapter 1"),
                    level: 1,
                    page_index: 0,
                    x: Pt(40.0),
                    y: Pt(40.0),
                    open: true,
                },
                BookmarkItem {
                    title: String::from("Section 1.1"),
                    level: 2,
                    page_index: 0,
                    x: Pt(40.0),
                    y: Pt(120.0),
                    open: true,
                },
                BookmarkItem {
                    title: String::from("Chapter 2"),
                    level: 1,
                    page_index: 1,
                    x: Pt(40.0),
                    y: Pt(60.0),
                    open: false,
                },
            ],
            anchors: vec![NamedAnchor {
                name: String::from("chapter-2"),
                page_index: 1,
                x: Pt(40.0),
                y: Pt(60.0),
            }],
            ..PdfDocumentMetadata::default()
        };

        let pages = [p1, p2];
        let pdf1 = emit_pdf_with_metadata(&pages, &meta).unwrap();
        let pdf2 = emit_pdf_with_metadata(&pages, &meta).unwrap();
        assert_eq!(
            pdf1, pdf2,
            "annotated PDF must be byte-for-byte deterministic"
        );

        let lossy = String::from_utf8_lossy(&pdf1);
        assert!(lossy.contains("/Subtype /Link") || lossy.contains("/Subtype/Link"));
        assert!(lossy.contains("https://charta.dev"));
        assert!(lossy.contains("/Outlines"));
        assert!(
            lossy.contains("/Title (Charta Paged Media)")
                || lossy.contains("/Title(Charta Paged Media)")
        );
        assert!(lossy.contains("chapter-2"));
    }

    #[test]
    fn degenerate_clip_path_returns_empty_path_instead_of_unclipped() {
        use charta_css::{BackgroundPosition, ClipCornerRadii, LengthOrPercent};

        let box_rect = Rect {
            x: Pt(10.0),
            y: Pt(10.0),
            width: Pt(100.0),
            height: Pt(60.0),
        };
        assert!(build_clip_path(box_rect, &ClipPath::None).is_none());

        let inset_over = ClipPath::Inset {
            top: LengthOrPercent::Percent(60.0),
            right: LengthOrPercent::Percent(0.0),
            bottom: LengthOrPercent::Percent(60.0),
            left: LengthOrPercent::Percent(0.0),
            round: ClipCornerRadii::default(),
        };
        assert!(
            build_clip_path(box_rect, &inset_over).is_some(),
            "inset(60%) must clip out element"
        );

        let circle_zero = ClipPath::Circle {
            radius: ShapeRadius::Length(LengthOrPercent::Length(Pt::ZERO)),
            center: BackgroundPosition::default(),
        };
        assert!(
            build_clip_path(box_rect, &circle_zero).is_some(),
            "circle(0) must clip out element"
        );

        let poly_tiny = ClipPath::Polygon {
            fill_rule: ClipFillRule::NonZero,
            points: vec![(LengthOrPercent::Percent(0.0), LengthOrPercent::Percent(0.0))],
        };
        assert!(
            build_clip_path(box_rect, &poly_tiny).is_some(),
            "degenerate polygon must clip out element"
        );
    }
}
