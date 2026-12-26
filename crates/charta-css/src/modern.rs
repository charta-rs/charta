//! Modern v0.3.0 CSS types and parsers: multi-column layout, hyphenation,
//! pre-press `@page` descriptors (`bleed`, `marks`), `device-cmyk()` colors,
//! OpenType font features, `word-spacing`, `box-decoration-break`,
//! `text-overflow`, `outline-offset`, and `clip-path`.

use cssparser::{Parser, Token};

use crate::values::{BorderRadiusLengths, Length, parse_border_radius, parse_length};
use crate::visual::{
    BackgroundPosition, LengthOrPercent, RawBackgroundPosition, parse_position_2d,
};
use crate::{Color, CssParseError, Pt};

// ---------------------------------------------------------------------------
// CMYK & ColorSpec
// ---------------------------------------------------------------------------

/// Device CMYK color channels normalized to `0.0..=1.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CmykColor {
    pub c: f32,
    pub m: f32,
    pub y: f32,
    pub k: f32,
    pub a: f32,
}

const fn clamp01(val: f32) -> f32 {
    if val.is_nan() || val < 0.0 {
        0.0
    } else if val > 1.0 {
        1.0
    } else {
        val
    }
}

impl CmykColor {
    /// Creates an opaque `DeviceCMYK` color with channels clamped to `0.0..=1.0`.
    #[must_use]
    pub const fn new(c: f32, m: f32, y: f32, k: f32) -> Self {
        Self {
            c: clamp01(c),
            m: clamp01(m),
            y: clamp01(y),
            k: clamp01(k),
            a: 1.0,
        }
    }

    /// Creates a `DeviceCMYK` color with alpha (`0.0..=1.0`).
    #[must_use]
    pub const fn with_alpha(cyan: f32, magenta: f32, yellow: f32, black: f32, alpha: f32) -> Self {
        Self {
            c: cyan,
            m: magenta,
            y: yellow,
            k: black,
            a: alpha,
        }
    }

    /// Converts this CMYK color to an approximate sRGB [`Color`] using the
    /// standard uncalibrated CSS Color 4 fallback formula.
    #[must_use]
    pub fn to_srgb(self) -> Color {
        let cyan = self.c.clamp(0.0, 1.0);
        let magenta = self.m.clamp(0.0, 1.0);
        let yellow = self.y.clamp(0.0, 1.0);
        let black = self.k.clamp(0.0, 1.0);
        let alpha = self.a.clamp(0.0, 1.0);
        let red = (1.0 - cyan) * (1.0 - black);
        let green = (1.0 - magenta) * (1.0 - black);
        let blue = (1.0 - yellow) * (1.0 - black);
        Color::rgba(
            (red * 255.0).round() as u8,
            (green * 255.0).round() as u8,
            (blue * 255.0).round() as u8,
            (alpha * 255.0).round() as u8,
        )
    }
}

/// Color specification retaining exact `DeviceCMYK` channels when authored
/// with `device-cmyk(...)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColorSpec {
    Srgb(Color),
    Cmyk(CmykColor),
}

impl ColorSpec {
    /// Returns the sRGB representation (exact for `Srgb`, fallback for `Cmyk`).
    #[must_use]
    pub fn to_srgb(self) -> Color {
        match self {
            Self::Srgb(c) => c,
            Self::Cmyk(cmyk) => cmyk.to_srgb(),
        }
    }

    /// Returns the exact CMYK color when authored with `device-cmyk(...)`.
    #[must_use]
    pub const fn as_cmyk(self) -> Option<CmykColor> {
        match self {
            Self::Srgb(_) => None,
            Self::Cmyk(cmyk) => Some(cmyk),
        }
    }
}

/// Optional exact CMYK channels for the four physical border sides.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BorderCmykColors {
    pub top: Option<CmykColor>,
    pub right: Option<CmykColor>,
    pub bottom: Option<CmykColor>,
    pub left: Option<CmykColor>,
}

/// Parses arguments of `device-cmyk(c m y k [/ alpha])` (also accepts legacy
/// comma-separated `device-cmyk(c, m, y, k [, alpha])`).
///
/// Each channel may be a number in `0..=1` or a percentage in `0%..=100%`.
///
/// # Errors
/// Returns [`CssParseError`] if channels or alpha are missing, non-finite, or malformed.
pub fn parse_device_cmyk_args(input: &mut Parser<'_, '_>) -> Result<CmykColor, CssParseError> {
    let cyan = parse_unit_or_percent(input)?;
    let uses_commas = input.try_parse(Parser::expect_comma).is_ok();
    let magenta = parse_unit_or_percent(input)?;
    if uses_commas {
        input.expect_comma().map_err(|_| CssParseError)?;
    }
    let yellow = parse_unit_or_percent(input)?;
    if uses_commas {
        input.expect_comma().map_err(|_| CssParseError)?;
    }
    let black = parse_unit_or_percent(input)?;

    let alpha = if input.is_exhausted() {
        1.0
    } else if uses_commas {
        input.expect_comma().map_err(|_| CssParseError)?;
        parse_unit_or_percent(input)?
    } else {
        input.expect_delim('/').map_err(|_| CssParseError)?;
        parse_unit_or_percent(input)?
    };

    input.skip_whitespace();
    if !input.is_exhausted() {
        return Err(CssParseError);
    }

    Ok(CmykColor::with_alpha(cyan, magenta, yellow, black, alpha))
}

fn parse_unit_or_percent(input: &mut Parser<'_, '_>) -> Result<f32, CssParseError> {
    match input.next().map_err(|_| CssParseError)? {
        Token::Number { value, .. } if value.is_finite() => Ok(value.clamp(0.0, 1.0)),
        Token::Percentage { unit_value, .. } if unit_value.is_finite() => {
            Ok(unit_value.clamp(0.0, 1.0))
        }
        _ => Err(CssParseError),
    }
}

// ---------------------------------------------------------------------------
// Pre-press @page descriptors (`bleed`, `marks`)
// ---------------------------------------------------------------------------

/// Pre-press `@page { bleed: ... }` resolved value.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum PageBleed {
    #[default]
    Auto,
    Length(Pt),
}

impl PageBleed {
    /// Returns the effective bleed extent in PDF points.
    ///
    /// Per CSS Paged Media / pre-press conventions, `auto` resolves to `6pt`
    /// when `marks` includes `crop`, and `0pt` otherwise.
    #[must_use]
    pub const fn effective(self, marks: PageMarks) -> Pt {
        match self {
            Self::Length(pt) => pt,
            Self::Auto => {
                if marks.crop {
                    Pt(6.0)
                } else {
                    Pt::ZERO
                }
            }
        }
    }
}

/// Un-resolved `@page { bleed: ... }` descriptor.
#[derive(Debug, Clone, PartialEq)]
pub enum RawPageBleed {
    Auto,
    Length(Length),
}

/// Pre-press `@page { marks: none | [crop || cross] }` flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PageMarks {
    pub crop: bool,
    pub cross: bool,
}

impl PageMarks {
    pub const NONE: Self = Self {
        crop: false,
        cross: false,
    };

    /// Returns `true` when no printer marks are requested.
    #[must_use]
    pub const fn is_none(self) -> bool {
        !self.crop && !self.cross
    }
}

/// Parses `@page { bleed: auto | <length> }`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized tokens or percentage values.
pub fn parse_page_bleed(input: &mut Parser<'_, '_>) -> Result<RawPageBleed, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(RawPageBleed::Auto);
    }
    let len = parse_length(input)?;
    if matches!(len, Length::Percent(_)) {
        return Err(CssParseError);
    }
    Ok(RawPageBleed::Length(len))
}

/// Parses `@page { marks: none | [crop || cross] }`.
///
/// # Errors
/// Returns [`CssParseError`] on invalid or duplicate keywords.
pub fn parse_page_marks(input: &mut Parser<'_, '_>) -> Result<PageMarks, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(PageMarks::NONE);
    }
    let mut marks = PageMarks::NONE;
    let mut any = false;
    while let Ok(kw) = input.try_parse(|p| -> Result<u8, CssParseError> {
        let ident = p.expect_ident().map_err(|_| CssParseError)?;
        if ident.eq_ignore_ascii_case("crop") && !marks.crop {
            Ok(1)
        } else if ident.eq_ignore_ascii_case("cross") && !marks.cross {
            Ok(2)
        } else {
            Err(CssParseError)
        }
    }) {
        any = true;
        match kw {
            1 => marks.crop = true,
            2 => marks.cross = true,
            _ => {}
        }
    }
    if any { Ok(marks) } else { Err(CssParseError) }
}

// ---------------------------------------------------------------------------
// Multi-column layout
// ---------------------------------------------------------------------------

/// CSS `column-count` property (`auto` or positive integer `>= 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnCount {
    #[default]
    Auto,
    Count(u16),
}

/// CSS `column-width` property (`auto` or non-negative length).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ColumnWidth {
    #[default]
    Auto,
    Length(Pt),
}

/// Un-resolved `column-width` value.
#[derive(Debug, Clone, PartialEq)]
pub enum RawColumnWidth {
    Auto,
    Length(Length),
}

/// Un-resolved CSS `columns` shorthand (`<column-width> || <column-count>`).
#[derive(Debug, Clone, PartialEq)]
pub struct RawColumnsShorthand {
    pub count: ColumnCount,
    pub width: RawColumnWidth,
}

/// CSS `column-span` property (`none` | `all`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnSpan {
    #[default]
    None,
    All,
}

/// CSS `column-fill` property (`auto` | `balance`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnFill {
    Auto,
    #[default]
    Balance,
}

/// Parses CSS `column-count` (`auto` | `<integer >= 1>`).
///
/// # Errors
/// Returns [`CssParseError`] if invalid or `< 1`.
pub fn parse_column_count(input: &mut Parser<'_, '_>) -> Result<ColumnCount, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(ColumnCount::Auto);
    }
    let n = input.expect_integer().map_err(|_| CssParseError)?;
    if n < 1 {
        return Err(CssParseError);
    }
    Ok(ColumnCount::Count(u16::try_from(n).unwrap_or(u16::MAX)))
}

/// Parses CSS `column-width` (`auto` | non-percentage `<length>`).
///
/// # Errors
/// Returns [`CssParseError`] if invalid, percentage, or negative absolute length.
pub fn parse_column_width(input: &mut Parser<'_, '_>) -> Result<RawColumnWidth, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(RawColumnWidth::Auto);
    }
    let len = parse_length(input)?;
    if matches!(len, Length::Percent(_)) {
        return Err(CssParseError);
    }
    if let Some(pt) = len.resolve_absolute()
        && pt.raw() < 0.0
    {
        return Err(CssParseError);
    }
    Ok(RawColumnWidth::Length(len))
}

/// Parses CSS `columns` shorthand (`<column-width> || <column-count>`).
///
/// # Errors
/// Returns [`CssParseError`] if no valid component is parsed or too many tokens remain.
pub fn parse_columns_shorthand(
    input: &mut Parser<'_, '_>,
) -> Result<RawColumnsShorthand, CssParseError> {
    let mut count: Option<ColumnCount> = None;
    let mut width: Option<RawColumnWidth> = None;
    let mut auto_count = 0_u8;

    for _ in 0..2 {
        if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
            auto_count = auto_count.saturating_add(1);
            continue;
        }
        if count.is_none()
            && let Ok(c) = input.try_parse(|p| {
                let n = p.expect_integer().map_err(|_| CssParseError)?;
                if n < 1 {
                    return Err(CssParseError);
                }
                Ok(ColumnCount::Count(u16::try_from(n).unwrap_or(u16::MAX)))
            })
        {
            count = Some(c);
            continue;
        }
        if width.is_none()
            && let Ok(w) = input.try_parse(parse_column_width)
        {
            width = Some(w);
            continue;
        }
        break;
    }

    if count.is_none() && width.is_none() && auto_count == 0 {
        return Err(CssParseError);
    }
    if (u8::from(count.is_some()) + u8::from(width.is_some()) + auto_count) > 2 {
        return Err(CssParseError);
    }

    Ok(RawColumnsShorthand {
        count: count.unwrap_or(ColumnCount::Auto),
        width: width.unwrap_or(RawColumnWidth::Auto),
    })
}

/// Parses CSS `column-span` (`none` | `all`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_column_span(input: &mut Parser<'_, '_>) -> Result<ColumnSpan, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("none") {
        Ok(ColumnSpan::None)
    } else if ident.eq_ignore_ascii_case("all") {
        Ok(ColumnSpan::All)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `column-fill` (`auto` | `balance`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_column_fill(input: &mut Parser<'_, '_>) -> Result<ColumnFill, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("auto") {
        Ok(ColumnFill::Auto)
    } else if ident.eq_ignore_ascii_case("balance") {
        Ok(ColumnFill::Balance)
    } else {
        Err(CssParseError)
    }
}

// ---------------------------------------------------------------------------
// Hyphenation, Typography & Box Polish
// ---------------------------------------------------------------------------

/// CSS `hyphens` property (`none` | `manual` | `auto`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Hyphens {
    None,
    #[default]
    Manual,
    Auto,
}

/// Parses CSS `hyphens` (`none` | `manual` | `auto`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_hyphens(input: &mut Parser<'_, '_>) -> Result<Hyphens, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("none") {
        Ok(Hyphens::None)
    } else if ident.eq_ignore_ascii_case("manual") {
        Ok(Hyphens::Manual)
    } else if ident.eq_ignore_ascii_case("auto") {
        Ok(Hyphens::Auto)
    } else {
        Err(CssParseError)
    }
}

/// One OpenType feature tag/value entry in `font-feature-settings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FontFeatureSetting {
    pub tag: [u8; 4],
    pub value: u32,
}

/// Parses CSS `font-feature-settings` (`normal` or comma-separated `"tag" [<integer> | on | off]`).
///
/// # Errors
/// Returns [`CssParseError`] if any tag is not 4 printable ASCII characters or value is invalid.
pub fn parse_font_feature_settings(
    input: &mut Parser<'_, '_>,
) -> Result<Vec<FontFeatureSetting>, CssParseError> {
    if input
        .try_parse(|p| p.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok(Vec::new());
    }

    let mut features = Vec::new();
    loop {
        let tag_str = input.expect_string().map_err(|_| CssParseError)?;
        let bytes = tag_str.as_bytes();
        if bytes.len() != 4 || !bytes.iter().all(|b| (0x20..=0x7e).contains(b)) {
            return Err(CssParseError);
        }
        let tag = [bytes[0], bytes[1], bytes[2], bytes[3]];

        let value = input
            .try_parse(|p| -> Result<u32, CssParseError> {
                let state = p.state();
                match p.next().map_err(|_| CssParseError)? {
                    Token::Number {
                        int_value: Some(n), ..
                    } if *n >= 0 => Ok(*n as u32),
                    Token::Ident(kw) if kw.eq_ignore_ascii_case("on") => Ok(1),
                    Token::Ident(kw) if kw.eq_ignore_ascii_case("off") => Ok(0),
                    _ => {
                        p.reset(&state);
                        Err(CssParseError)
                    }
                }
            })
            .unwrap_or(1);

        features.push(FontFeatureSetting { tag, value });

        if input.try_parse(Parser::expect_comma).is_err() {
            break;
        }
    }

    if features.is_empty() {
        return Err(CssParseError);
    }
    Ok(features)
}

/// CSS `font-variant-numeric` figure style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericFigure {
    LiningNums,
    OldstyleNums,
}

/// CSS `font-variant-numeric` digit advance width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericSpacing {
    ProportionalNums,
    TabularNums,
}

/// CSS `font-variant-numeric` fraction style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumericFraction {
    DiagonalFractions,
    StackedFractions,
}

/// CSS `font-variant-numeric` resolved flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FontVariantNumeric {
    pub figure: Option<NumericFigure>,
    pub spacing: Option<NumericSpacing>,
    pub fraction: Option<NumericFraction>,
    pub slashed_zero: bool,
}

impl FontVariantNumeric {
    pub const NORMAL: Self = Self {
        figure: None,
        spacing: None,
        fraction: None,
        slashed_zero: false,
    };

    /// Returns `true` when all numeric variant flags are at their default `normal` state.
    #[must_use]
    pub const fn is_normal(self) -> bool {
        self.figure.is_none()
            && self.spacing.is_none()
            && self.fraction.is_none()
            && !self.slashed_zero
    }
}

/// Parses CSS `font-variant-numeric` (`normal` or compatible numeric keywords).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized, duplicate, or mutually exclusive keywords.
pub fn parse_font_variant_numeric(
    input: &mut Parser<'_, '_>,
) -> Result<FontVariantNumeric, CssParseError> {
    if input
        .try_parse(|p| p.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok(FontVariantNumeric::NORMAL);
    }

    let mut out = FontVariantNumeric::NORMAL;
    let mut any = false;
    while let Ok(ident) = input.try_parse(|p| p.expect_ident().map(ToString::to_string)) {
        any = true;
        if ident.eq_ignore_ascii_case("lining-nums") && out.figure.is_none() {
            out.figure = Some(NumericFigure::LiningNums);
        } else if ident.eq_ignore_ascii_case("oldstyle-nums") && out.figure.is_none() {
            out.figure = Some(NumericFigure::OldstyleNums);
        } else if ident.eq_ignore_ascii_case("proportional-nums") && out.spacing.is_none() {
            out.spacing = Some(NumericSpacing::ProportionalNums);
        } else if ident.eq_ignore_ascii_case("tabular-nums") && out.spacing.is_none() {
            out.spacing = Some(NumericSpacing::TabularNums);
        } else if ident.eq_ignore_ascii_case("diagonal-fractions") && out.fraction.is_none() {
            out.fraction = Some(NumericFraction::DiagonalFractions);
        } else if ident.eq_ignore_ascii_case("stacked-fractions") && out.fraction.is_none() {
            out.fraction = Some(NumericFraction::StackedFractions);
        } else if ident.eq_ignore_ascii_case("slashed-zero") && !out.slashed_zero {
            out.slashed_zero = true;
        } else {
            return Err(CssParseError);
        }
    }

    if any { Ok(out) } else { Err(CssParseError) }
}

/// Parses CSS `word-spacing` (`normal` | `<length>`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized tokens.
pub fn parse_word_spacing(input: &mut Parser<'_, '_>) -> Result<Length, CssParseError> {
    if input
        .try_parse(|p| p.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok(Length::Zero);
    }
    parse_length(input)
}

/// CSS `box-decoration-break` property (`slice` | `clone`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoxDecorationBreak {
    #[default]
    Slice,
    Clone,
}

/// Parses CSS `box-decoration-break` (`slice` | `clone`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_box_decoration_break(
    input: &mut Parser<'_, '_>,
) -> Result<BoxDecorationBreak, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("slice") {
        Ok(BoxDecorationBreak::Slice)
    } else if ident.eq_ignore_ascii_case("clone") {
        Ok(BoxDecorationBreak::Clone)
    } else {
        Err(CssParseError)
    }
}

/// CSS `text-overflow` property (`clip` | `ellipsis`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextOverflow {
    #[default]
    Clip,
    Ellipsis,
}

/// Parses CSS `text-overflow` (`clip` | `ellipsis`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_text_overflow(input: &mut Parser<'_, '_>) -> Result<TextOverflow, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("clip") {
        Ok(TextOverflow::Clip)
    } else if ident.eq_ignore_ascii_case("ellipsis") {
        Ok(TextOverflow::Ellipsis)
    } else {
        Err(CssParseError)
    }
}

// ---------------------------------------------------------------------------
// `clip-path` basic shapes
// ---------------------------------------------------------------------------

/// Polygon fill rule for `clip-path: polygon(...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipFillRule {
    #[default]
    NonZero,
    EvenOdd,
}

/// Radius value for `circle()` / `ellipse()` in `clip-path`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ShapeRadius {
    Length(LengthOrPercent),
    #[default]
    ClosestSide,
    FarthestSide,
}

/// Un-resolved radius value for `circle()` / `ellipse()` before cascade.
#[derive(Debug, Clone, PartialEq)]
pub enum RawShapeRadius {
    Length(Length),
    ClosestSide,
    FarthestSide,
}

/// Corner radii for `clip-path: inset(... round ...)`, retaining percentages.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ClipCornerRadii {
    pub top_left: LengthOrPercent,
    pub top_right: LengthOrPercent,
    pub bottom_right: LengthOrPercent,
    pub bottom_left: LengthOrPercent,
}

/// Resolved CSS `clip-path` basic shape.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum ClipPath {
    #[default]
    None,
    Inset {
        top: LengthOrPercent,
        right: LengthOrPercent,
        bottom: LengthOrPercent,
        left: LengthOrPercent,
        round: ClipCornerRadii,
    },
    Circle {
        radius: ShapeRadius,
        center: BackgroundPosition,
    },
    Ellipse {
        rx: ShapeRadius,
        ry: ShapeRadius,
        center: BackgroundPosition,
    },
    Polygon {
        fill_rule: ClipFillRule,
        points: Vec<(LengthOrPercent, LengthOrPercent)>,
    },
}

/// Un-resolved CSS `clip-path` basic shape before cascade.
#[derive(Debug, Clone, PartialEq)]
pub enum RawClipPath {
    None,
    Inset {
        top: Length,
        right: Length,
        bottom: Length,
        left: Length,
        round: Option<BorderRadiusLengths>,
    },
    Circle {
        radius: RawShapeRadius,
        center: RawBackgroundPosition,
    },
    Ellipse {
        rx: RawShapeRadius,
        ry: RawShapeRadius,
        center: RawBackgroundPosition,
    },
    Polygon {
        fill_rule: ClipFillRule,
        points: Vec<(Length, Length)>,
    },
}

/// Parses CSS `clip-path` (`none` | `inset(...)` | `circle(...)` | `ellipse(...)` | `polygon(...)`).
///
/// # Errors
/// Returns [`CssParseError`] on unsupported functions or malformed arguments.
pub fn parse_clip_path(input: &mut Parser<'_, '_>) -> Result<RawClipPath, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(RawClipPath::None);
    }

    let fn_name = input
        .expect_function()
        .map_err(|_| CssParseError)?
        .to_ascii_lowercase();

    input
        .parse_nested_block(|args| {
            let shape = match fn_name.as_str() {
                "inset" => parse_inset_args(args),
                "circle" => parse_circle_args(args),
                "ellipse" => parse_ellipse_args(args),
                "polygon" => parse_polygon_args(args),
                _ => Err(CssParseError),
            }
            .map_err(|_| args.new_custom_error(()))?;
            args.skip_whitespace();
            if !args.is_exhausted() {
                return Err(args.new_custom_error(()));
            }
            Ok(shape)
        })
        .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
}

fn parse_inset_args(input: &mut Parser<'_, '_>) -> Result<RawClipPath, CssParseError> {
    let mut vals = Vec::with_capacity(4);
    while vals.len() < 4 {
        if let Ok(len) = input.try_parse(parse_length) {
            vals.push(len);
        } else {
            break;
        }
    }
    let (top, right, bottom, left) = match vals.as_slice() {
        [a] => (a.clone(), a.clone(), a.clone(), a.clone()),
        [v, h] => (v.clone(), h.clone(), v.clone(), h.clone()),
        [t, h, b] => (t.clone(), h.clone(), b.clone(), h.clone()),
        [t, r, b, l] => (t.clone(), r.clone(), b.clone(), l.clone()),
        _ => return Err(CssParseError),
    };

    let round = if input
        .try_parse(|p| p.expect_ident_matching("round"))
        .is_ok()
    {
        Some(parse_border_radius(input)?)
    } else {
        None
    };

    Ok(RawClipPath::Inset {
        top,
        right,
        bottom,
        left,
        round,
    })
}

fn parse_shape_radius(input: &mut Parser<'_, '_>) -> Result<RawShapeRadius, CssParseError> {
    if input
        .try_parse(|p| p.expect_ident_matching("closest-side"))
        .is_ok()
    {
        return Ok(RawShapeRadius::ClosestSide);
    }
    if input
        .try_parse(|p| p.expect_ident_matching("farthest-side"))
        .is_ok()
    {
        return Ok(RawShapeRadius::FarthestSide);
    }
    parse_length(input).map(RawShapeRadius::Length)
}

fn default_center() -> RawBackgroundPosition {
    RawBackgroundPosition {
        x: Length::Percent(50.0),
        y: Length::Percent(50.0),
    }
}

fn parse_circle_args(input: &mut Parser<'_, '_>) -> Result<RawClipPath, CssParseError> {
    let radius = input
        .try_parse(parse_shape_radius)
        .unwrap_or(RawShapeRadius::ClosestSide);
    let center = if input.try_parse(|p| p.expect_ident_matching("at")).is_ok() {
        parse_position_2d(input)?
    } else {
        default_center()
    };
    Ok(RawClipPath::Circle { radius, center })
}

fn parse_ellipse_args(input: &mut Parser<'_, '_>) -> Result<RawClipPath, CssParseError> {
    let (rx, ry) = if let Ok(r1) = input.try_parse(parse_shape_radius) {
        let r2 = input.try_parse(parse_shape_radius)?;
        (r1, r2)
    } else {
        (RawShapeRadius::ClosestSide, RawShapeRadius::ClosestSide)
    };
    let center = if input.try_parse(|p| p.expect_ident_matching("at")).is_ok() {
        parse_position_2d(input)?
    } else {
        default_center()
    };
    Ok(RawClipPath::Ellipse { rx, ry, center })
}

fn parse_polygon_args(input: &mut Parser<'_, '_>) -> Result<RawClipPath, CssParseError> {
    let fill_rule = input
        .try_parse(|p| -> Result<ClipFillRule, CssParseError> {
            let ident = p.expect_ident().map_err(|_| CssParseError)?;
            let rule = if ident.eq_ignore_ascii_case("nonzero") {
                ClipFillRule::NonZero
            } else if ident.eq_ignore_ascii_case("evenodd") {
                ClipFillRule::EvenOdd
            } else {
                return Err(CssParseError);
            };
            p.expect_comma().map_err(|_| CssParseError)?;
            Ok(rule)
        })
        .unwrap_or(ClipFillRule::NonZero);

    let mut points = Vec::new();
    loop {
        let x = parse_length(input)?;
        let y = parse_length(input)?;
        points.push((x, y));
        if input.try_parse(Parser::expect_comma).is_err() {
            break;
        }
    }
    if points.is_empty() {
        return Err(CssParseError);
    }
    Ok(RawClipPath::Polygon { fill_rule, points })
}

// ---------------------------------------------------------------------------
// v0.4.0: mix-blend-mode, text-shadow, font-variation-settings
// ---------------------------------------------------------------------------

/// CSS Compositing and Blending Level 1 `mix-blend-mode` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MixBlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

/// Parses CSS `mix-blend-mode`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized blend-mode keywords.
pub fn parse_mix_blend_mode(input: &mut Parser<'_, '_>) -> Result<MixBlendMode, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("normal") {
        Ok(MixBlendMode::Normal)
    } else if ident.eq_ignore_ascii_case("multiply") {
        Ok(MixBlendMode::Multiply)
    } else if ident.eq_ignore_ascii_case("screen") {
        Ok(MixBlendMode::Screen)
    } else if ident.eq_ignore_ascii_case("overlay") {
        Ok(MixBlendMode::Overlay)
    } else if ident.eq_ignore_ascii_case("darken") {
        Ok(MixBlendMode::Darken)
    } else if ident.eq_ignore_ascii_case("lighten") {
        Ok(MixBlendMode::Lighten)
    } else if ident.eq_ignore_ascii_case("color-dodge") {
        Ok(MixBlendMode::ColorDodge)
    } else if ident.eq_ignore_ascii_case("color-burn") {
        Ok(MixBlendMode::ColorBurn)
    } else if ident.eq_ignore_ascii_case("hard-light") {
        Ok(MixBlendMode::HardLight)
    } else if ident.eq_ignore_ascii_case("soft-light") {
        Ok(MixBlendMode::SoftLight)
    } else if ident.eq_ignore_ascii_case("difference") {
        Ok(MixBlendMode::Difference)
    } else if ident.eq_ignore_ascii_case("exclusion") {
        Ok(MixBlendMode::Exclusion)
    } else if ident.eq_ignore_ascii_case("hue") {
        Ok(MixBlendMode::Hue)
    } else if ident.eq_ignore_ascii_case("saturation") {
        Ok(MixBlendMode::Saturation)
    } else if ident.eq_ignore_ascii_case("color") {
        Ok(MixBlendMode::Color)
    } else if ident.eq_ignore_ascii_case("luminosity") {
        Ok(MixBlendMode::Luminosity)
    } else {
        Err(CssParseError)
    }
}

/// Un-resolved CSS `text-shadow` layer before font-relative length resolution.
#[derive(Debug, Clone, PartialEq)]
pub struct RawTextShadow {
    pub offset_x: Length,
    pub offset_y: Length,
    pub blur_radius: Length,
    pub color: Option<crate::values::ColorValue>,
}

/// Resolved CSS `text-shadow` layer in PDF points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextShadow {
    pub offset_x: Pt,
    pub offset_y: Pt,
    pub blur_radius: Pt,
    /// `None` uses the text run's computed `color` (`currentColor`).
    pub color: Option<Color>,
}

/// Parses CSS `text-shadow` (`none` or comma-separated `[<color>? <offset-x> <offset-y> <blur-radius>? <color>?]`).
///
/// # Errors
/// Returns [`CssParseError`] if any shadow layer lacks two offsets, has a negative blur radius,
/// or specifies duplicate colors.
pub fn parse_text_shadow(input: &mut Parser<'_, '_>) -> Result<Vec<RawTextShadow>, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }

    let mut shadows = Vec::new();
    loop {
        let mut color: Option<crate::values::ColorValue> = None;
        let mut lengths: Vec<Length> = Vec::with_capacity(3);

        while !input.is_exhausted() {
            if let Ok(c) = input.try_parse(crate::values::parse_color) {
                if color.is_some() {
                    return Err(CssParseError);
                }
                color = Some(c);
                continue;
            }
            if let Ok(len) = input.try_parse(parse_length) {
                if lengths.len() >= 3 {
                    return Err(CssParseError);
                }
                lengths.push(len);
                continue;
            }
            break;
        }

        if lengths.len() < 2 {
            return Err(CssParseError);
        }
        let offset_x = lengths[0].clone();
        let offset_y = lengths[1].clone();
        let blur_radius = lengths.get(2).cloned().unwrap_or(Length::Zero);
        if blur_radius
            .resolve_absolute()
            .is_some_and(|pt| pt.raw() < 0.0)
        {
            return Err(CssParseError);
        }

        shadows.push(RawTextShadow {
            offset_x,
            offset_y,
            blur_radius,
            color,
        });

        if input.try_parse(Parser::expect_comma).is_err() {
            break;
        }
    }

    if shadows.is_empty() {
        return Err(CssParseError);
    }
    Ok(shadows)
}

/// One OpenType variable-font axis entry in `font-variation-settings`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontVariationSetting {
    pub tag: [u8; 4],
    pub value: f32,
}

/// Parses CSS `font-variation-settings` (`normal` or comma-separated `"axis" <number>`).
///
/// # Errors
/// Returns [`CssParseError`] if any tag is not 4 printable ASCII characters or the axis value is non-finite.
pub fn parse_font_variation_settings(
    input: &mut Parser<'_, '_>,
) -> Result<Vec<FontVariationSetting>, CssParseError> {
    if input
        .try_parse(|p| p.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok(Vec::new());
    }

    let mut variations = Vec::new();
    loop {
        let tag_str = input.expect_string().map_err(|_| CssParseError)?;
        let bytes = tag_str.as_bytes();
        if bytes.len() != 4 || !bytes.iter().all(|b| (0x20..=0x7e).contains(b)) {
            return Err(CssParseError);
        }
        let tag = [bytes[0], bytes[1], bytes[2], bytes[3]];

        let value = match input.next().map_err(|_| CssParseError)? {
            Token::Number { value, .. } if value.is_finite() => *value,
            _ => return Err(CssParseError),
        };
        variations.push(FontVariationSetting { tag, value });

        if input.try_parse(Parser::expect_comma).is_err() {
            break;
        }
    }

    if variations.is_empty() {
        return Err(CssParseError);
    }
    Ok(variations)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cssparser::ParserInput;

    fn parse_with<T>(
        s: &str,
        f: impl FnOnce(&mut Parser<'_, '_>) -> Result<T, CssParseError>,
    ) -> Result<T, CssParseError> {
        let mut input = ParserInput::new(s);
        let mut parser = Parser::new(&mut input);
        let val = f(&mut parser)?;
        parser.skip_whitespace();
        if !parser.is_exhausted() {
            return Err(CssParseError);
        }
        Ok(val)
    }

    #[test]
    fn parses_device_cmyk_and_converts_to_srgb() {
        let cyan = parse_with("0 0 0 1", parse_device_cmyk_args).unwrap();
        assert_eq!(cyan.to_srgb(), Color::BLACK);

        let red = parse_with("0% 100% 100% 0% / 50%", parse_device_cmyk_args).unwrap();
        assert_eq!(red.c, 0.0);
        assert_eq!(red.m, 1.0);
        assert_eq!(red.y, 1.0);
        assert_eq!(red.k, 0.0);
        assert_eq!(red.a, 0.5);
        assert_eq!(red.to_srgb(), Color::rgba(255, 0, 0, 128));

        let legacy = parse_with("1, 0, 0, 0, 0.25", parse_device_cmyk_args).unwrap();
        assert_eq!(legacy.to_srgb(), Color::rgba(0, 255, 255, 64));
        assert!(parse_with("0 1 2", parse_device_cmyk_args).is_err());

        let clamped = CmykColor::new(-0.5, 1.8, f32::NAN, 0.4);
        assert_eq!(clamped, CmykColor::new(0.0, 1.0, 0.0, 0.4));
    }

    #[test]
    fn parses_bleed_and_marks() {
        assert_eq!(parse_with("auto", parse_page_bleed), Ok(RawPageBleed::Auto));
        assert_eq!(
            parse_with("3mm", parse_page_bleed),
            Ok(RawPageBleed::Length(Length::Mm(3.0)))
        );
        assert!(parse_with("10%", parse_page_bleed).is_err());

        assert_eq!(parse_with("none", parse_page_marks), Ok(PageMarks::NONE));
        assert_eq!(
            parse_with("crop cross", parse_page_marks),
            Ok(PageMarks {
                crop: true,
                cross: true
            })
        );
        assert_eq!(
            parse_with("cross", parse_page_marks),
            Ok(PageMarks {
                crop: false,
                cross: true
            })
        );
        assert!(parse_with("crop crop", parse_page_marks).is_err());
        assert_eq!(
            PageBleed::Auto.effective(PageMarks {
                crop: true,
                cross: false
            }),
            Pt(6.0)
        );
        assert_eq!(PageBleed::Auto.effective(PageMarks::NONE), Pt::ZERO);
    }

    #[test]
    fn parses_multicol_properties() {
        assert_eq!(
            parse_with("auto", parse_column_count),
            Ok(ColumnCount::Auto)
        );
        assert_eq!(
            parse_with("3", parse_column_count),
            Ok(ColumnCount::Count(3))
        );
        assert!(parse_with("0", parse_column_count).is_err());
        assert!(parse_with("-2", parse_column_count).is_err());

        assert_eq!(
            parse_with("12em", parse_column_width),
            Ok(RawColumnWidth::Length(Length::Em(12.0)))
        );
        assert!(parse_with("-10pt", parse_column_width).is_err());
        assert!(parse_with("50%", parse_column_width).is_err());

        assert_eq!(
            parse_with("2 120pt", parse_columns_shorthand),
            Ok(RawColumnsShorthand {
                count: ColumnCount::Count(2),
                width: RawColumnWidth::Length(Length::Pt(120.0)),
            })
        );
        assert_eq!(
            parse_with("auto 3", parse_columns_shorthand),
            Ok(RawColumnsShorthand {
                count: ColumnCount::Count(3),
                width: RawColumnWidth::Auto,
            })
        );
        assert_eq!(
            parse_with("auto", parse_columns_shorthand),
            Ok(RawColumnsShorthand {
                count: ColumnCount::Auto,
                width: RawColumnWidth::Auto,
            })
        );
        assert_eq!(parse_with("all", parse_column_span), Ok(ColumnSpan::All));
        assert_eq!(parse_with("auto", parse_column_fill), Ok(ColumnFill::Auto));
    }

    #[test]
    fn parses_typography_and_box_polish() {
        assert_eq!(parse_with("auto", parse_hyphens), Ok(Hyphens::Auto));
        assert_eq!(
            parse_with(
                "\"tnum\" 1, \"liga\" off, \"kern\"",
                parse_font_feature_settings
            ),
            Ok(vec![
                FontFeatureSetting {
                    tag: *b"tnum",
                    value: 1
                },
                FontFeatureSetting {
                    tag: *b"liga",
                    value: 0
                },
                FontFeatureSetting {
                    tag: *b"kern",
                    value: 1
                },
            ])
        );
        assert!(parse_with("\"bad\" 1", parse_font_feature_settings).is_err());
        assert!(parse_with("\"liga\" -1", parse_font_feature_settings).is_err());

        let fvn = parse_with(
            "tabular-nums oldstyle-nums diagonal-fractions slashed-zero",
            parse_font_variant_numeric,
        )
        .unwrap();
        assert_eq!(fvn.spacing, Some(NumericSpacing::TabularNums));
        assert_eq!(fvn.figure, Some(NumericFigure::OldstyleNums));
        assert_eq!(fvn.fraction, Some(NumericFraction::DiagonalFractions));
        assert!(fvn.slashed_zero);
        assert!(parse_with("tabular-nums proportional-nums", parse_font_variant_numeric).is_err());

        assert_eq!(parse_with("normal", parse_word_spacing), Ok(Length::Zero));
        assert_eq!(parse_with("-1pt", parse_word_spacing), Ok(Length::Pt(-1.0)));
        assert_eq!(
            parse_with("clone", parse_box_decoration_break),
            Ok(BoxDecorationBreak::Clone)
        );
        assert_eq!(
            parse_with("ellipsis", parse_text_overflow),
            Ok(TextOverflow::Ellipsis)
        );
    }

    #[test]
    fn parses_clip_path_shapes() {
        assert!(matches!(
            parse_with("inset(10pt 20% round 4pt)", parse_clip_path).unwrap(),
            RawClipPath::Inset { round: Some(_), .. }
        ));
        assert!(matches!(
            parse_with("circle(50% at left top)", parse_clip_path).unwrap(),
            RawClipPath::Circle {
                radius: RawShapeRadius::Length(Length::Percent(50.0)),
                ..
            }
        ));
        assert!(matches!(
            parse_with(
                "ellipse(closest-side farthest-side at 25% 75%)",
                parse_clip_path
            )
            .unwrap(),
            RawClipPath::Ellipse {
                rx: RawShapeRadius::ClosestSide,
                ry: RawShapeRadius::FarthestSide,
                ..
            }
        ));
        let poly = parse_with(
            "polygon(evenodd, 0% 0%, 100% 0%, 50% 100%)",
            parse_clip_path,
        )
        .unwrap();
        assert!(matches!(
            poly,
            RawClipPath::Polygon {
                fill_rule: ClipFillRule::EvenOdd,
                points,
            } if points.len() == 3
        ));
        assert!(parse_with("polygon()", parse_clip_path).is_err());
    }

    #[test]
    fn parses_blend_shadow_and_font_variations() {
        assert_eq!(
            parse_with("multiply", parse_mix_blend_mode),
            Ok(MixBlendMode::Multiply)
        );
        assert_eq!(
            parse_with("luminosity", parse_mix_blend_mode),
            Ok(MixBlendMode::Luminosity)
        );
        assert!(parse_with("invalid-mode", parse_mix_blend_mode).is_err());

        assert_eq!(parse_with("none", parse_text_shadow), Ok(Vec::new()));
        let shadows = parse_with(
            "1pt 2pt 3pt rgba(0, 0, 0, 0.5), #ff0000 -1pt 0",
            parse_text_shadow,
        )
        .unwrap();
        assert_eq!(shadows.len(), 2);
        assert_eq!(shadows[0].offset_x, Length::Pt(1.0));
        assert_eq!(shadows[0].offset_y, Length::Pt(2.0));
        assert_eq!(shadows[0].blur_radius, Length::Pt(3.0));
        assert!(shadows[0].color.is_some());
        assert_eq!(shadows[1].offset_x, Length::Pt(-1.0));
        assert_eq!(shadows[1].offset_y, Length::Zero);
        assert_eq!(shadows[1].blur_radius, Length::Zero);
        assert_eq!(
            shadows[1].color,
            Some(crate::ColorValue::Color(Color::rgb(255, 0, 0)))
        );
        assert!(parse_with("1pt 2pt -1pt", parse_text_shadow).is_err());

        assert_eq!(
            parse_with("normal", parse_font_variation_settings),
            Ok(Vec::new())
        );
        let vars =
            parse_with("\"wght\" 650, \"wdth\" 87.5", parse_font_variation_settings).unwrap();
        assert_eq!(
            vars,
            vec![
                FontVariationSetting {
                    tag: *b"wght",
                    value: 650.0,
                },
                FontVariationSetting {
                    tag: *b"wdth",
                    value: 87.5,
                },
            ]
        );
        assert!(parse_with("\"bad\" 400", parse_font_variation_settings).is_err());
    }
}
