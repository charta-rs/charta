//! Everyday CSS typography, list, background-image/gradient, box-shadow,
//! overflow, opacity, visibility, and 2D transform types and parsers.

use std::sync::Arc;

use cssparser::{Parser, Token};

use crate::values::{ColorValue, Length, parse_color, parse_length};
use crate::{CalcSize, Color, CssParseError, Pt};

/// Resolved length or percentage (retaining percentage for layout-time evaluation).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LengthOrPercent {
    Length(Pt),
    Percent(f32),
}

impl Default for LengthOrPercent {
    fn default() -> Self {
        Self::Length(Pt::ZERO)
    }
}

impl LengthOrPercent {
    /// Resolves against `reference` (in PDF points), preserving negative values.
    #[must_use]
    pub fn resolve(self, reference: Pt) -> Pt {
        match self {
            Self::Length(pt) => pt,
            Self::Percent(pct) => Pt((pct / 100.0) * reference.raw()),
        }
    }
}

/// Resolved CSS `text-indent` value (supports negative hanging indents and percentages).
#[derive(Debug, Clone, PartialEq)]
pub enum TextIndent {
    Length(Pt),
    Percent(f32),
    Calc(Arc<CalcSize>),
}

impl Default for TextIndent {
    fn default() -> Self {
        Self::Length(Pt::ZERO)
    }
}

impl TextIndent {
    /// Resolves the indent in PDF points against the containing block width `reference`.
    #[must_use]
    pub fn resolve(&self, reference: Pt) -> Pt {
        match self {
            Self::Length(pt) => *pt,
            Self::Percent(pct) => Pt((pct / 100.0) * reference.raw()),
            Self::Calc(expr) => expr.evaluate(reference),
        }
    }
}

/// CSS `text-decoration-line` flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct TextDecorationLine {
    pub underline: bool,
    pub overline: bool,
    pub line_through: bool,
}

impl TextDecorationLine {
    pub const NONE: Self = Self {
        underline: false,
        overline: false,
        line_through: false,
    };

    #[must_use]
    pub const fn is_none(self) -> bool {
        !self.underline && !self.overline && !self.line_through
    }
}

/// CSS `text-decoration-style` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextDecorationStyle {
    #[default]
    Solid,
    Double,
    Dotted,
    Dashed,
    Wavy,
}

/// CSS `text-decoration-thickness` value.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum TextDecorationThickness {
    #[default]
    Auto,
    FromFont,
    Length(Pt),
    Percent(f32),
}

/// Resolved CSS `text-decoration` state for an element.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TextDecoration {
    pub line: TextDecorationLine,
    pub style: TextDecorationStyle,
    /// `None` means `currentColor` (use the element's `color`).
    pub color: Option<Color>,
    pub thickness: TextDecorationThickness,
}

/// Un-resolved `text-decoration-thickness` from CSS parsing.
#[derive(Debug, Clone, PartialEq)]
pub enum RawTextDecorationThickness {
    Auto,
    FromFont,
    Length(Length),
}

/// Un-resolved `text-decoration` shorthand from CSS parsing.
#[derive(Debug, Clone, PartialEq)]
pub struct RawTextDecoration {
    pub line: Option<TextDecorationLine>,
    pub style: Option<TextDecorationStyle>,
    pub color: Option<ColorValue>,
    pub thickness: Option<RawTextDecorationThickness>,
}

/// CSS `white-space` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WhiteSpace {
    #[default]
    Normal,
    NoWrap,
    Pre,
    PreWrap,
    PreLine,
    BreakSpaces,
}

impl WhiteSpace {
    /// Returns `true` if spaces and tabs are preserved (`pre`, `pre-wrap`, `break-spaces`).
    #[must_use]
    pub const fn preserves_spaces(self) -> bool {
        matches!(self, Self::Pre | Self::PreWrap | Self::BreakSpaces)
    }

    /// Returns `true` if newline characters are preserved (`pre`, `pre-wrap`, `pre-line`, `break-spaces`).
    #[must_use]
    pub const fn preserves_newlines(self) -> bool {
        matches!(
            self,
            Self::Pre | Self::PreWrap | Self::PreLine | Self::BreakSpaces
        )
    }

    /// Returns `true` if soft line wrapping is enabled.
    #[must_use]
    pub const fn wraps(self) -> bool {
        !matches!(self, Self::NoWrap | Self::Pre)
    }
}

/// CSS `overflow-wrap` / legacy `word-wrap` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverflowWrap {
    #[default]
    Normal,
    BreakWord,
    Anywhere,
}

/// CSS `word-break` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WordBreak {
    #[default]
    Normal,
    BreakAll,
    KeepAll,
}

/// CSS `overflow` / `overflow-x` / `overflow-y` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overflow {
    #[default]
    Visible,
    Hidden,
    Clip,
    Scroll,
    Auto,
}

impl Overflow {
    /// Returns `true` when content should be clipped to the padding box (`hidden` or `clip`).
    #[must_use]
    pub const fn clips(self) -> bool {
        matches!(self, Self::Hidden | Self::Clip)
    }
}

/// CSS `visibility` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Visibility {
    #[default]
    Visible,
    Hidden,
    Collapse,
}

/// CSS `list-style-type` property.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ListStyleType {
    None,
    #[default]
    Disc,
    Circle,
    Square,
    Decimal,
    DecimalLeadingZero,
    LowerRoman,
    UpperRoman,
    LowerAlpha,
    UpperAlpha,
    Custom(String),
}

/// CSS `list-style-position` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ListStylePosition {
    #[default]
    Outside,
    Inside,
}

/// CSS `list-style-image` property.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ListStyleImage {
    #[default]
    None,
    Url(String),
}

/// Un-resolved `list-style` shorthand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListStyleShorthand {
    pub list_type: Option<ListStyleType>,
    pub position: Option<ListStylePosition>,
    pub image: Option<ListStyleImage>,
}

/// Horizontal corner keyword for `linear-gradient(to ...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HorizontalSide {
    Left,
    Right,
}

/// Vertical corner keyword for `linear-gradient(to ...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerticalSide {
    Top,
    Bottom,
}

/// Direction of a CSS `linear-gradient`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GradientDirection {
    /// CSS angle in degrees (`0` = to top, `90` = to right, `180` = to bottom, clockwise).
    Angle(f32),
    /// Corner direction (`to top right`, `to bottom left`, etc.) whose exact angle depends on box aspect ratio.
    ToCorner(HorizontalSide, VerticalSide),
}

impl Default for GradientDirection {
    fn default() -> Self {
        Self::Angle(180.0)
    }
}

/// Shape of a CSS `radial-gradient`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RadialShape {
    Circle,
    #[default]
    Ellipse,
}

/// Extent sizing of a CSS `radial-gradient`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum RadialSize {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    #[default]
    FarthestCorner,
    Explicit(LengthOrPercent, Option<LengthOrPercent>),
}

/// Resolved gradient color stop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    pub color: Color,
    pub position: Option<LengthOrPercent>,
}

/// Un-resolved gradient color stop.
#[derive(Debug, Clone, PartialEq)]
pub struct RawGradientStop {
    pub color: ColorValue,
    pub position: Option<Length>,
}

/// Resolved CSS `background-position` (horizontal, vertical).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BackgroundPosition {
    pub x: LengthOrPercent,
    pub y: LengthOrPercent,
}

/// Un-resolved CSS `background-position`.
#[derive(Debug, Clone, PartialEq)]
pub struct RawBackgroundPosition {
    pub x: Length,
    pub y: Length,
}

/// Resolved CSS `background-size`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum BackgroundSize {
    #[default]
    Auto,
    Cover,
    Contain,
    Explicit(Option<LengthOrPercent>, Option<LengthOrPercent>),
}

/// Un-resolved CSS `background-size`.
#[derive(Debug, Clone, PartialEq)]
pub enum RawBackgroundSize {
    Auto,
    Cover,
    Contain,
    Explicit(Option<Length>, Option<Length>),
}

/// CSS `background-repeat` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundRepeat {
    #[default]
    Repeat,
    RepeatX,
    RepeatY,
    NoRepeat,
}

/// Resolved CSS `background-image` layer.
#[derive(Debug, Clone, PartialEq)]
pub enum BackgroundImage {
    None,
    Url(String),
    LinearGradient {
        direction: GradientDirection,
        stops: Vec<GradientStop>,
        repeating: bool,
    },
    RadialGradient {
        shape: RadialShape,
        size: RadialSize,
        position: BackgroundPosition,
        stops: Vec<GradientStop>,
        repeating: bool,
    },
    ConicGradient {
        from_angle: f32,
        position: BackgroundPosition,
        stops: Vec<GradientStop>,
        repeating: bool,
    },
}

/// Un-resolved `radial-gradient` size before cascade `em`/`rem` resolution.
#[derive(Debug, Clone, PartialEq)]
pub enum RawRadialSize {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
    Explicit(Length, Option<Length>),
}

/// Un-resolved CSS `background-image` layer before cascade.
#[derive(Debug, Clone, PartialEq)]
pub enum RawBackgroundImage {
    None,
    Url(String),
    LinearGradient {
        direction: GradientDirection,
        stops: Vec<RawGradientStop>,
        repeating: bool,
    },
    RadialGradient {
        shape: RadialShape,
        size: RawRadialSize,
        position: RawBackgroundPosition,
        stops: Vec<RawGradientStop>,
        repeating: bool,
    },
    ConicGradient {
        from_angle: f32,
        position: RawBackgroundPosition,
        stops: Vec<RawGradientStop>,
        repeating: bool,
    },
}

/// Un-resolved CSS `background` shorthand.
#[derive(Debug, Clone, PartialEq)]
pub struct RawBackgroundShorthand {
    pub color: Option<ColorValue>,
    pub images: Vec<RawBackgroundImage>,
    pub position: Option<RawBackgroundPosition>,
    pub size: Option<RawBackgroundSize>,
    pub repeat: Option<BackgroundRepeat>,
}

/// Resolved CSS `box-shadow` entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxShadow {
    pub inset: bool,
    pub offset_x: Pt,
    pub offset_y: Pt,
    pub blur_radius: Pt,
    pub spread_radius: Pt,
    pub color: Color,
}

/// Un-resolved CSS `box-shadow` entry before cascade.
#[derive(Debug, Clone, PartialEq)]
pub struct RawBoxShadow {
    pub inset: bool,
    pub offset_x: Length,
    pub offset_y: Length,
    pub blur_radius: Length,
    pub spread_radius: Length,
    pub color: ColorValue,
}

/// Resolved 2D CSS `transform` function.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransformOp {
    Translate(LengthOrPercent, LengthOrPercent),
    Scale(f32, f32),
    /// Rotation angle in radians (clockwise in Y-down screen/PDF-layout space).
    Rotate(f32),
    /// Skew angles `(ax, ay)` in radians.
    Skew(f32, f32),
    /// Explicit CSS `matrix(a, b, c, d, tx, ty)` (tx, ty in PDF points).
    Matrix([f32; 6]),
}

/// Un-resolved 2D CSS `transform` function before cascade.
#[derive(Debug, Clone, PartialEq)]
pub enum RawTransformOp {
    Translate(Length, Length),
    Scale(f32, f32),
    Rotate(f32),
    Skew(f32, f32),
    Matrix([f32; 6]),
}

/// Resolved CSS `transform-origin` (`50% 50%` default).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransformOrigin {
    pub x: LengthOrPercent,
    pub y: LengthOrPercent,
}

impl Default for TransformOrigin {
    fn default() -> Self {
        Self {
            x: LengthOrPercent::Percent(50.0),
            y: LengthOrPercent::Percent(50.0),
        }
    }
}

/// Un-resolved CSS `transform-origin`.
#[derive(Debug, Clone, PartialEq)]
pub struct RawTransformOrigin {
    pub x: Length,
    pub y: Length,
}

/// Multiplies two 2D affine matrices `[a, b, c, d, e, f]` (`m1 * m2`, where `m2` applies first).
#[must_use]
pub fn mul_affine(m1: [f32; 6], m2: [f32; 6]) -> [f32; 6] {
    [
        m1[0] * m2[0] + m1[2] * m2[1],
        m1[1] * m2[0] + m1[3] * m2[1],
        m1[0] * m2[2] + m1[2] * m2[3],
        m1[1] * m2[2] + m1[3] * m2[3],
        m1[0] * m2[4] + m1[2] * m2[5] + m1[4],
        m1[1] * m2[4] + m1[3] * m2[5] + m1[5],
    ]
}

/// Composes a list of CSS 2D [`TransformOp`]s around `origin` for an element's border box
/// `(box_x, box_y, box_w, box_h)` in layout coordinates (PDF points, Y-down).
///
/// Returns `[a, b, c, d, tx, ty]` suitable for `krilla::geom::Transform::from_row`.
#[must_use]
pub fn compute_transform_matrix(
    ops: &[TransformOp],
    origin: TransformOrigin,
    box_x: f32,
    box_y: f32,
    box_w: f32,
    box_h: f32,
) -> [f32; 6] {
    let ox = box_x + origin.x.resolve(Pt(box_w)).raw();
    let oy = box_y + origin.y.resolve(Pt(box_h)).raw();

    let mut m = [1.0, 0.0, 0.0, 1.0, ox, oy];
    for op in ops {
        let step = match *op {
            TransformOp::Translate(tx, ty) => [
                1.0,
                0.0,
                0.0,
                1.0,
                tx.resolve(Pt(box_w)).raw(),
                ty.resolve(Pt(box_h)).raw(),
            ],
            TransformOp::Scale(sx, sy) => [sx, 0.0, 0.0, sy, 0.0, 0.0],
            TransformOp::Rotate(rad) => {
                let (s, c) = rad.sin_cos();
                [c, s, -s, c, 0.0, 0.0]
            }
            TransformOp::Skew(ax, ay) => [1.0, ay.tan(), ax.tan(), 1.0, 0.0, 0.0],
            TransformOp::Matrix(mat) => mat,
        };
        m = mul_affine(m, step);
    }
    mul_affine(m, [1.0, 0.0, 0.0, 1.0, -ox, -oy])
}

/// Returns `true` if a 2D affine matrix is effectively the identity transform.
#[must_use]
pub fn is_identity_affine(m: [f32; 6]) -> bool {
    (m[0] - 1.0).abs() < 1e-5
        && m[1].abs() < 1e-5
        && m[2].abs() < 1e-5
        && (m[3] - 1.0).abs() < 1e-5
        && m[4].abs() < 1e-4
        && m[5].abs() < 1e-4
}

// ---------------------------------------------------------------------------
// Parsers
// ---------------------------------------------------------------------------

/// Parses a CSS angle (`deg`, `rad`, `grad`, `turn`, or unitless `0`) into **degrees**.
///
/// # Errors
/// Returns [`CssParseError`] if not a valid angle token.
pub fn parse_angle_deg(input: &mut Parser<'_, '_>) -> Result<f32, CssParseError> {
    match input.next().map_err(|_| CssParseError)? {
        Token::Dimension { value, unit, .. } => {
            if unit.eq_ignore_ascii_case("deg") {
                Ok(*value)
            } else if unit.eq_ignore_ascii_case("rad") {
                Ok(value.to_degrees())
            } else if unit.eq_ignore_ascii_case("grad") {
                Ok(*value * 0.9)
            } else if unit.eq_ignore_ascii_case("turn") {
                Ok(*value * 360.0)
            } else {
                Err(CssParseError)
            }
        }
        Token::Number { value, .. } if *value == 0.0 => Ok(0.0),
        _ => Err(CssParseError),
    }
}

/// Parses a CSS angle into **radians**.
///
/// # Errors
/// Returns [`CssParseError`] if not a valid angle token.
pub fn parse_angle_rad(input: &mut Parser<'_, '_>) -> Result<f32, CssParseError> {
    parse_angle_deg(input).map(f32::to_radians)
}

/// Parses a CSS `url(...)` token (either unquoted or quoted).
///
/// # Errors
/// Returns [`CssParseError`] if the next token is not a `url(...)`.
pub fn parse_css_url(input: &mut Parser<'_, '_>) -> Result<String, CssParseError> {
    let token = input.next().map_err(|_| CssParseError)?.clone();
    match token {
        Token::UnquotedUrl(url) => Ok(url.to_string()),
        Token::Function(ref name) if name.eq_ignore_ascii_case("url") => input
            .parse_nested_block(|args| {
                args.skip_whitespace();
                let s = args.expect_string_cloned()?;
                args.skip_whitespace();
                if !args.is_exhausted() {
                    return Err(args.new_custom_error(()));
                }
                Ok(s.to_string())
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError),
        _ => Err(CssParseError),
    }
}

/// Parses CSS `text-decoration-line` (`none` or one or more of `underline`, `overline`, `line-through`).
///
/// # Errors
/// Returns [`CssParseError`] if no valid keyword is found.
pub fn parse_text_decoration_line(
    input: &mut Parser<'_, '_>,
) -> Result<TextDecorationLine, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(TextDecorationLine::NONE);
    }
    let mut line = TextDecorationLine::NONE;
    let mut any = false;
    while let Ok(kw) = input.try_parse(|p| -> Result<u8, CssParseError> {
        let ident = p.expect_ident().map_err(|_| CssParseError)?;
        if ident.eq_ignore_ascii_case("underline") {
            Ok(1)
        } else if ident.eq_ignore_ascii_case("overline") {
            Ok(2)
        } else if ident.eq_ignore_ascii_case("line-through") {
            Ok(3)
        } else {
            Err(CssParseError)
        }
    }) {
        any = true;
        match kw {
            1 => line.underline = true,
            2 => line.overline = true,
            3 => line.line_through = true,
            _ => {}
        }
    }
    if any { Ok(line) } else { Err(CssParseError) }
}

/// Parses CSS `text-decoration-style`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_text_decoration_style(
    input: &mut Parser<'_, '_>,
) -> Result<TextDecorationStyle, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("solid") {
        Ok(TextDecorationStyle::Solid)
    } else if ident.eq_ignore_ascii_case("double") {
        Ok(TextDecorationStyle::Double)
    } else if ident.eq_ignore_ascii_case("dotted") {
        Ok(TextDecorationStyle::Dotted)
    } else if ident.eq_ignore_ascii_case("dashed") {
        Ok(TextDecorationStyle::Dashed)
    } else if ident.eq_ignore_ascii_case("wavy") {
        Ok(TextDecorationStyle::Wavy)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `text-decoration-thickness`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized values.
pub fn parse_text_decoration_thickness(
    input: &mut Parser<'_, '_>,
) -> Result<RawTextDecorationThickness, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(RawTextDecorationThickness::Auto);
    }
    if input
        .try_parse(|p| p.expect_ident_matching("from-font"))
        .is_ok()
    {
        return Ok(RawTextDecorationThickness::FromFont);
    }
    parse_length(input).map(RawTextDecorationThickness::Length)
}

/// Parses CSS `text-decoration` shorthand (`<line> || <style> || <color> || <thickness>`).
///
/// # Errors
/// Returns [`CssParseError`] if no valid component is parsed.
pub fn parse_text_decoration_shorthand(
    input: &mut Parser<'_, '_>,
) -> Result<RawTextDecoration, CssParseError> {
    let mut line: Option<TextDecorationLine> = None;
    let mut style: Option<TextDecorationStyle> = None;
    let mut color: Option<ColorValue> = None;
    let mut thickness: Option<RawTextDecorationThickness> = None;
    let mut parsed_any = false;

    loop {
        if line.is_none()
            && let Ok(l) = input.try_parse(parse_text_decoration_line)
        {
            line = Some(l);
            parsed_any = true;
            continue;
        }
        if style.is_none()
            && let Ok(s) = input.try_parse(parse_text_decoration_style)
        {
            style = Some(s);
            parsed_any = true;
            continue;
        }
        if thickness.is_none()
            && let Ok(t) = input.try_parse(parse_text_decoration_thickness)
        {
            thickness = Some(t);
            parsed_any = true;
            continue;
        }
        if color.is_none()
            && let Ok(c) = input.try_parse(parse_color)
        {
            color = Some(c);
            parsed_any = true;
            continue;
        }
        break;
    }

    if !parsed_any {
        return Err(CssParseError);
    }
    Ok(RawTextDecoration {
        line,
        style,
        color,
        thickness,
    })
}

/// Parses CSS `white-space`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_white_space(input: &mut Parser<'_, '_>) -> Result<WhiteSpace, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("normal") {
        Ok(WhiteSpace::Normal)
    } else if ident.eq_ignore_ascii_case("nowrap") {
        Ok(WhiteSpace::NoWrap)
    } else if ident.eq_ignore_ascii_case("pre") {
        Ok(WhiteSpace::Pre)
    } else if ident.eq_ignore_ascii_case("pre-wrap") {
        Ok(WhiteSpace::PreWrap)
    } else if ident.eq_ignore_ascii_case("pre-line") {
        Ok(WhiteSpace::PreLine)
    } else if ident.eq_ignore_ascii_case("break-spaces") {
        Ok(WhiteSpace::BreakSpaces)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `overflow-wrap` / `word-wrap`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_overflow_wrap(input: &mut Parser<'_, '_>) -> Result<OverflowWrap, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("normal") {
        Ok(OverflowWrap::Normal)
    } else if ident.eq_ignore_ascii_case("break-word") {
        Ok(OverflowWrap::BreakWord)
    } else if ident.eq_ignore_ascii_case("anywhere") {
        Ok(OverflowWrap::Anywhere)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `word-break`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_word_break(input: &mut Parser<'_, '_>) -> Result<WordBreak, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("normal") {
        Ok(WordBreak::Normal)
    } else if ident.eq_ignore_ascii_case("break-all") {
        Ok(WordBreak::BreakAll)
    } else if ident.eq_ignore_ascii_case("keep-all") {
        Ok(WordBreak::KeepAll)
    } else if ident.eq_ignore_ascii_case("break-word") {
        // Deprecated CSS value treated like break-all/break-word.
        Ok(WordBreak::BreakAll)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `overflow-x` / `overflow-y` single keyword.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_overflow_single(input: &mut Parser<'_, '_>) -> Result<Overflow, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("visible") {
        Ok(Overflow::Visible)
    } else if ident.eq_ignore_ascii_case("hidden") {
        Ok(Overflow::Hidden)
    } else if ident.eq_ignore_ascii_case("clip") {
        Ok(Overflow::Clip)
    } else if ident.eq_ignore_ascii_case("scroll") {
        Ok(Overflow::Scroll)
    } else if ident.eq_ignore_ascii_case("auto") {
        Ok(Overflow::Auto)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `overflow` shorthand (`<overflow-x> [<overflow-y>]`).
///
/// # Errors
/// Returns [`CssParseError`] if no valid overflow keyword is found.
pub fn parse_overflow(input: &mut Parser<'_, '_>) -> Result<(Overflow, Overflow), CssParseError> {
    let first = parse_overflow_single(input)?;
    let second = input.try_parse(parse_overflow_single).unwrap_or(first);
    Ok((first, second))
}

/// Parses CSS `opacity` (`<number>` or `<percentage>`, clamped to `0.0..=1.0`).
///
/// # Errors
/// Returns [`CssParseError`] if not a number or percentage.
pub fn parse_opacity(input: &mut Parser<'_, '_>) -> Result<f32, CssParseError> {
    match input.next().map_err(|_| CssParseError)? {
        Token::Number { value, .. } if value.is_finite() => Ok(value.clamp(0.0, 1.0)),
        Token::Percentage { unit_value, .. } if unit_value.is_finite() => {
            Ok(unit_value.clamp(0.0, 1.0))
        }
        _ => Err(CssParseError),
    }
}

/// Parses CSS `visibility` (`visible` | `hidden` | `collapse`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_visibility(input: &mut Parser<'_, '_>) -> Result<Visibility, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("visible") {
        Ok(Visibility::Visible)
    } else if ident.eq_ignore_ascii_case("hidden") {
        Ok(Visibility::Hidden)
    } else if ident.eq_ignore_ascii_case("collapse") {
        Ok(Visibility::Collapse)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `list-style-type`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized values.
pub fn parse_list_style_type(input: &mut Parser<'_, '_>) -> Result<ListStyleType, CssParseError> {
    let token = input.next().map_err(|_| CssParseError)?.clone();
    match token {
        Token::QuotedString(s) => Ok(ListStyleType::Custom(s.to_string())),
        Token::Ident(ident) => {
            if ident.eq_ignore_ascii_case("none") {
                Ok(ListStyleType::None)
            } else if ident.eq_ignore_ascii_case("disc") {
                Ok(ListStyleType::Disc)
            } else if ident.eq_ignore_ascii_case("circle") {
                Ok(ListStyleType::Circle)
            } else if ident.eq_ignore_ascii_case("square") {
                Ok(ListStyleType::Square)
            } else if ident.eq_ignore_ascii_case("decimal") {
                Ok(ListStyleType::Decimal)
            } else if ident.eq_ignore_ascii_case("decimal-leading-zero") {
                Ok(ListStyleType::DecimalLeadingZero)
            } else if ident.eq_ignore_ascii_case("lower-roman") {
                Ok(ListStyleType::LowerRoman)
            } else if ident.eq_ignore_ascii_case("upper-roman") {
                Ok(ListStyleType::UpperRoman)
            } else if ident.eq_ignore_ascii_case("lower-alpha")
                || ident.eq_ignore_ascii_case("lower-latin")
            {
                Ok(ListStyleType::LowerAlpha)
            } else if ident.eq_ignore_ascii_case("upper-alpha")
                || ident.eq_ignore_ascii_case("upper-latin")
            {
                Ok(ListStyleType::UpperAlpha)
            } else {
                Err(CssParseError)
            }
        }
        _ => Err(CssParseError),
    }
}

/// Parses CSS `list-style-position` (`outside` | `inside`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_list_style_position(
    input: &mut Parser<'_, '_>,
) -> Result<ListStylePosition, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("outside") {
        Ok(ListStylePosition::Outside)
    } else if ident.eq_ignore_ascii_case("inside") {
        Ok(ListStylePosition::Inside)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `list-style-image` (`none` | `url(...)`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized values.
pub fn parse_list_style_image(input: &mut Parser<'_, '_>) -> Result<ListStyleImage, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(ListStyleImage::None);
    }
    parse_css_url(input).map(ListStyleImage::Url)
}

/// Parses CSS `list-style` shorthand (`<type> || <position> || <image>`).
///
/// # Errors
/// Returns [`CssParseError`] if no valid component is found.
pub fn parse_list_style_shorthand(
    input: &mut Parser<'_, '_>,
) -> Result<ListStyleShorthand, CssParseError> {
    let mut list_type: Option<ListStyleType> = None;
    let mut position: Option<ListStylePosition> = None;
    let mut image: Option<ListStyleImage> = None;
    let mut none_count = 0_u8;
    let mut parsed_any = false;

    loop {
        if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
            none_count = none_count.saturating_add(1);
            parsed_any = true;
            continue;
        }
        if position.is_none()
            && let Ok(pos) = input.try_parse(parse_list_style_position)
        {
            position = Some(pos);
            parsed_any = true;
            continue;
        }
        if image.is_none()
            && let Ok(url) = input.try_parse(parse_css_url)
        {
            image = Some(ListStyleImage::Url(url));
            parsed_any = true;
            continue;
        }
        if list_type.is_none()
            && let Ok(ty) = input.try_parse(parse_list_style_type)
        {
            list_type = Some(ty);
            parsed_any = true;
            continue;
        }
        break;
    }

    if !parsed_any {
        return Err(CssParseError);
    }

    if none_count > 0 {
        if list_type.is_none() {
            list_type = Some(ListStyleType::None);
        }
        if image.is_none() {
            image = Some(ListStyleImage::None);
        }
    }

    Ok(ListStyleShorthand {
        list_type,
        position,
        image,
    })
}

/// Parses CSS `background-repeat`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_background_repeat(
    input: &mut Parser<'_, '_>,
) -> Result<BackgroundRepeat, CssParseError> {
    let first = input.expect_ident().map_err(|_| CssParseError)?.to_string();
    if first.eq_ignore_ascii_case("repeat-x") {
        return Ok(BackgroundRepeat::RepeatX);
    }
    if first.eq_ignore_ascii_case("repeat-y") {
        return Ok(BackgroundRepeat::RepeatY);
    }
    let rx = if first.eq_ignore_ascii_case("repeat") {
        true
    } else if first.eq_ignore_ascii_case("no-repeat") {
        false
    } else {
        return Err(CssParseError);
    };
    let ry = input
        .try_parse(|p| -> Result<bool, CssParseError> {
            let s = p.expect_ident().map_err(|_| CssParseError)?;
            if s.eq_ignore_ascii_case("repeat") {
                Ok(true)
            } else if s.eq_ignore_ascii_case("no-repeat") {
                Ok(false)
            } else {
                Err(CssParseError)
            }
        })
        .unwrap_or(rx);

    Ok(match (rx, ry) {
        (true, true) => BackgroundRepeat::Repeat,
        (true, false) => BackgroundRepeat::RepeatX,
        (false, true) => BackgroundRepeat::RepeatY,
        (false, false) => BackgroundRepeat::NoRepeat,
    })
}

/// Parses CSS `background-size`.
///
/// # Errors
/// Returns [`CssParseError`] on invalid syntax.
pub fn parse_background_size(
    input: &mut Parser<'_, '_>,
) -> Result<RawBackgroundSize, CssParseError> {
    if input
        .try_parse(|p| p.expect_ident_matching("cover"))
        .is_ok()
    {
        return Ok(RawBackgroundSize::Cover);
    }
    if input
        .try_parse(|p| p.expect_ident_matching("contain"))
        .is_ok()
    {
        return Ok(RawBackgroundSize::Contain);
    }
    let first = if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        None
    } else {
        Some(parse_length(input)?)
    };
    let second = input
        .try_parse(|p| {
            if p.try_parse(|inner| inner.expect_ident_matching("auto"))
                .is_ok()
            {
                Ok(None)
            } else {
                parse_length(p).map(Some)
            }
        })
        .unwrap_or(None);
    if first.is_none() && second.is_none() {
        Ok(RawBackgroundSize::Auto)
    } else {
        Ok(RawBackgroundSize::Explicit(first, second))
    }
}

/// Parses a 1- or 2-value CSS position (`background-position` or `transform-origin`).
///
/// # Errors
/// Returns [`CssParseError`] if no valid position token is parsed.
pub fn parse_position_2d(
    input: &mut Parser<'_, '_>,
) -> Result<RawBackgroundPosition, CssParseError> {
    #[derive(Clone)]
    enum PosToken {
        Left,
        Right,
        Top,
        Bottom,
        Center,
        Len(Length),
    }

    let parse_one = |p: &mut Parser<'_, '_>| -> Result<PosToken, CssParseError> {
        if let Ok(len) = p.try_parse(parse_length) {
            return Ok(PosToken::Len(len));
        }
        let ident = p.expect_ident().map_err(|_| CssParseError)?;
        if ident.eq_ignore_ascii_case("left") {
            Ok(PosToken::Left)
        } else if ident.eq_ignore_ascii_case("right") {
            Ok(PosToken::Right)
        } else if ident.eq_ignore_ascii_case("top") {
            Ok(PosToken::Top)
        } else if ident.eq_ignore_ascii_case("bottom") {
            Ok(PosToken::Bottom)
        } else if ident.eq_ignore_ascii_case("center") {
            Ok(PosToken::Center)
        } else {
            Err(CssParseError)
        }
    };

    let first = parse_one(input)?;
    let second = input.try_parse(parse_one).ok();

    let to_x = |tok: &PosToken| -> Option<Length> {
        match tok {
            PosToken::Left => Some(Length::Percent(0.0)),
            PosToken::Center => Some(Length::Percent(50.0)),
            PosToken::Right => Some(Length::Percent(100.0)),
            PosToken::Len(l) => Some(l.clone()),
            PosToken::Top | PosToken::Bottom => None,
        }
    };
    let to_y = |tok: &PosToken| -> Option<Length> {
        match tok {
            PosToken::Top => Some(Length::Percent(0.0)),
            PosToken::Center => Some(Length::Percent(50.0)),
            PosToken::Bottom => Some(Length::Percent(100.0)),
            PosToken::Len(l) => Some(l.clone()),
            PosToken::Left | PosToken::Right => None,
        }
    };

    match (first, second) {
        (t1, None) => match t1 {
            PosToken::Top => Ok(RawBackgroundPosition {
                x: Length::Percent(50.0),
                y: Length::Percent(0.0),
            }),
            PosToken::Bottom => Ok(RawBackgroundPosition {
                x: Length::Percent(50.0),
                y: Length::Percent(100.0),
            }),
            other => Ok(RawBackgroundPosition {
                x: to_x(&other).unwrap_or(Length::Percent(50.0)),
                y: Length::Percent(50.0),
            }),
        },
        (t1, Some(t2)) => {
            if let (Some(x), Some(y)) = (to_x(&t1), to_y(&t2)) {
                Ok(RawBackgroundPosition { x, y })
            } else if let (Some(y), Some(x)) = (to_y(&t1), to_x(&t2)) {
                Ok(RawBackgroundPosition { x, y })
            } else {
                Err(CssParseError)
            }
        }
    }
}

/// Parses a single `background-image` item (`none`, `url(...)`, or gradient function).
///
/// # Errors
/// Returns [`CssParseError`] if the item is invalid.
pub fn parse_single_background_image(
    input: &mut Parser<'_, '_>,
) -> Result<RawBackgroundImage, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(RawBackgroundImage::None);
    }
    if let Ok(url) = input.try_parse(parse_css_url) {
        return Ok(RawBackgroundImage::Url(url));
    }
    let fn_name = input
        .expect_function()
        .map_err(|_| CssParseError)?
        .to_ascii_lowercase();
    match fn_name.as_str() {
        "linear-gradient" => input
            .parse_nested_block(|args| {
                parse_linear_gradient_args(args, false).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError),
        "repeating-linear-gradient" => input
            .parse_nested_block(|args| {
                parse_linear_gradient_args(args, true).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError),
        "radial-gradient" => input
            .parse_nested_block(|args| {
                parse_radial_gradient_args(args, false).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError),
        "repeating-radial-gradient" => input
            .parse_nested_block(|args| {
                parse_radial_gradient_args(args, true).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError),
        "conic-gradient" => input
            .parse_nested_block(|args| {
                parse_conic_gradient_args(args, false).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError),
        "repeating-conic-gradient" => input
            .parse_nested_block(|args| {
                parse_conic_gradient_args(args, true).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError),
        _ => Err(CssParseError),
    }
}

/// Parses a comma-separated CSS `background-image` list.
///
/// # Errors
/// Returns [`CssParseError`] if any layer is malformed.
pub fn parse_background_image_list(
    input: &mut Parser<'_, '_>,
) -> Result<Vec<RawBackgroundImage>, CssParseError> {
    let mut images = Vec::new();
    loop {
        let img = parse_single_background_image(input)?;
        if img != RawBackgroundImage::None {
            images.push(img);
        }
        if input.try_parse(Parser::expect_comma).is_err() {
            break;
        }
    }
    Ok(images)
}

fn parse_linear_gradient_args(
    input: &mut Parser<'_, '_>,
    repeating: bool,
) -> Result<RawBackgroundImage, CssParseError> {
    let direction = input
        .try_parse(|p| {
            let dir = parse_linear_direction(p)?;
            p.expect_comma().map_err(|_| CssParseError)?;
            Ok::<_, CssParseError>(dir)
        })
        .unwrap_or_default();

    let stops = parse_color_stop_list(input, false)?;
    if stops.len() < 2 {
        return Err(CssParseError);
    }
    Ok(RawBackgroundImage::LinearGradient {
        direction,
        stops,
        repeating,
    })
}

fn parse_linear_direction(input: &mut Parser<'_, '_>) -> Result<GradientDirection, CssParseError> {
    if let Ok(deg) = input.try_parse(parse_angle_deg) {
        return Ok(GradientDirection::Angle(deg));
    }
    input
        .expect_ident_matching("to")
        .map_err(|_| CssParseError)?;
    let mut h: Option<HorizontalSide> = None;
    let mut v: Option<VerticalSide> = None;
    for _ in 0..2 {
        let parsed = input.try_parse(|p| -> Result<(), CssParseError> {
            let kw = p.expect_ident().map_err(|_| CssParseError)?;
            if kw.eq_ignore_ascii_case("left") && h.is_none() {
                h = Some(HorizontalSide::Left);
                Ok(())
            } else if kw.eq_ignore_ascii_case("right") && h.is_none() {
                h = Some(HorizontalSide::Right);
                Ok(())
            } else if kw.eq_ignore_ascii_case("top") && v.is_none() {
                v = Some(VerticalSide::Top);
                Ok(())
            } else if kw.eq_ignore_ascii_case("bottom") && v.is_none() {
                v = Some(VerticalSide::Bottom);
                Ok(())
            } else {
                Err(CssParseError)
            }
        });
        if parsed.is_err() {
            break;
        }
    }
    match (h, v) {
        (Some(HorizontalSide::Left), None) => Ok(GradientDirection::Angle(270.0)),
        (Some(HorizontalSide::Right), None) => Ok(GradientDirection::Angle(90.0)),
        (None, Some(VerticalSide::Top)) => Ok(GradientDirection::Angle(0.0)),
        (None, Some(VerticalSide::Bottom)) => Ok(GradientDirection::Angle(180.0)),
        (Some(hs), Some(vs)) => Ok(GradientDirection::ToCorner(hs, vs)),
        (None, None) => Err(CssParseError),
    }
}

fn parse_radial_gradient_args(
    input: &mut Parser<'_, '_>,
    repeating: bool,
) -> Result<RawBackgroundImage, CssParseError> {
    let mut shape: Option<RadialShape> = None;
    let mut size: Option<RawRadialSize> = None;
    let mut position = RawBackgroundPosition {
        x: Length::Percent(50.0),
        y: Length::Percent(50.0),
    };

    let has_prelude = input
        .try_parse(|p| -> Result<(), CssParseError> {
            let mut any = false;
            loop {
                if shape.is_none()
                    && let Ok(s) = p.try_parse(|inner| -> Result<RadialShape, CssParseError> {
                        let kw = inner.expect_ident().map_err(|_| CssParseError)?;
                        if kw.eq_ignore_ascii_case("circle") {
                            Ok(RadialShape::Circle)
                        } else if kw.eq_ignore_ascii_case("ellipse") {
                            Ok(RadialShape::Ellipse)
                        } else {
                            Err(CssParseError)
                        }
                    })
                {
                    shape = Some(s);
                    any = true;
                    continue;
                }
                if size.is_none()
                    && let Ok(sz) = p.try_parse(parse_radial_size)
                {
                    size = Some(sz);
                    any = true;
                    continue;
                }
                if p.try_parse(|inner| inner.expect_ident_matching("at"))
                    .is_ok()
                {
                    position = parse_position_2d(p)?;
                    any = true;
                    break;
                }
                break;
            }
            if !any {
                return Err(CssParseError);
            }
            p.expect_comma().map_err(|_| CssParseError)?;
            Ok(())
        })
        .is_ok();

    let final_shape = shape.unwrap_or(
        if has_prelude && matches!(size, Some(RawRadialSize::Explicit(_, None))) {
            RadialShape::Circle
        } else {
            RadialShape::Ellipse
        },
    );
    let final_size = size.unwrap_or(RawRadialSize::FarthestCorner);

    let stops = parse_color_stop_list(input, false)?;
    if stops.len() < 2 {
        return Err(CssParseError);
    }
    Ok(RawBackgroundImage::RadialGradient {
        shape: final_shape,
        size: final_size,
        position,
        stops,
        repeating,
    })
}

fn parse_radial_size(input: &mut Parser<'_, '_>) -> Result<RawRadialSize, CssParseError> {
    if let Ok(kw) = input.try_parse(|p| -> Result<RawRadialSize, CssParseError> {
        let ident = p.expect_ident().map_err(|_| CssParseError)?;
        if ident.eq_ignore_ascii_case("closest-side") {
            Ok(RawRadialSize::ClosestSide)
        } else if ident.eq_ignore_ascii_case("farthest-side") {
            Ok(RawRadialSize::FarthestSide)
        } else if ident.eq_ignore_ascii_case("closest-corner") {
            Ok(RawRadialSize::ClosestCorner)
        } else if ident.eq_ignore_ascii_case("farthest-corner") {
            Ok(RawRadialSize::FarthestCorner)
        } else {
            Err(CssParseError)
        }
    }) {
        return Ok(kw);
    }
    let first = parse_length(input)?;
    let second = input.try_parse(parse_length).ok();
    Ok(RawRadialSize::Explicit(first, second))
}

fn parse_conic_gradient_args(
    input: &mut Parser<'_, '_>,
    repeating: bool,
) -> Result<RawBackgroundImage, CssParseError> {
    let mut from_angle = 0.0_f32;
    let mut position = RawBackgroundPosition {
        x: Length::Percent(50.0),
        y: Length::Percent(50.0),
    };

    let _ = input.try_parse(|p| -> Result<(), CssParseError> {
        let mut any = false;
        if p.try_parse(|inner| inner.expect_ident_matching("from"))
            .is_ok()
        {
            from_angle = parse_angle_deg(p)?;
            any = true;
        }
        if p.try_parse(|inner| inner.expect_ident_matching("at"))
            .is_ok()
        {
            position = parse_position_2d(p)?;
            any = true;
        }
        if !any {
            return Err(CssParseError);
        }
        p.expect_comma().map_err(|_| CssParseError)?;
        Ok(())
    });

    let stops = parse_color_stop_list(input, true)?;
    if stops.len() < 2 {
        return Err(CssParseError);
    }
    Ok(RawBackgroundImage::ConicGradient {
        from_angle,
        position,
        stops,
        repeating,
    })
}

fn parse_color_stop_list(
    input: &mut Parser<'_, '_>,
    allow_angle_pos: bool,
) -> Result<Vec<RawGradientStop>, CssParseError> {
    let mut stops = Vec::new();
    loop {
        let color = parse_color(input)?;
        let pos1 = parse_stop_position(input, allow_angle_pos);
        let pos2 = if pos1.is_some() {
            parse_stop_position(input, allow_angle_pos)
        } else {
            None
        };
        stops.push(RawGradientStop {
            color,
            position: pos1,
        });
        if let Some(p2) = pos2 {
            stops.push(RawGradientStop {
                color,
                position: Some(p2),
            });
        }
        if input.try_parse(Parser::expect_comma).is_err() {
            break;
        }
    }
    Ok(stops)
}

fn parse_stop_position(input: &mut Parser<'_, '_>, allow_angle_pos: bool) -> Option<Length> {
    if allow_angle_pos && let Ok(deg) = input.try_parse(parse_angle_deg) {
        return Some(Length::Percent((deg / 360.0) * 100.0));
    }
    input.try_parse(parse_length).ok()
}

/// Parses CSS `background` shorthand (supports color, images/gradients, position `/ size`, repeat).
///
/// # Errors
/// Returns [`CssParseError`] if no valid background component is found.
pub fn parse_background_shorthand(
    input: &mut Parser<'_, '_>,
) -> Result<RawBackgroundShorthand, CssParseError> {
    let mut color: Option<ColorValue> = None;
    let mut images: Vec<RawBackgroundImage> = Vec::new();
    let mut position: Option<RawBackgroundPosition> = None;
    let mut size: Option<RawBackgroundSize> = None;
    let mut repeat: Option<BackgroundRepeat> = None;
    let mut parsed_any = false;

    loop {
        let mut layer_any = false;
        loop {
            if let Ok(img) = input.try_parse(parse_single_background_image) {
                if img != RawBackgroundImage::None {
                    images.push(img);
                }
                layer_any = true;
                parsed_any = true;
                continue;
            }
            if repeat.is_none()
                && let Ok(r) = input.try_parse(parse_background_repeat)
            {
                repeat = Some(r);
                layer_any = true;
                parsed_any = true;
                continue;
            }
            if color.is_none()
                && let Ok(c) = input.try_parse(parse_color)
            {
                color = Some(c);
                layer_any = true;
                parsed_any = true;
                continue;
            }
            if position.is_none()
                && let Ok(pos) = input.try_parse(parse_position_2d)
            {
                position = Some(pos);
                if input.try_parse(|p| p.expect_delim('/')).is_ok() {
                    size = Some(parse_background_size(input)?);
                }
                layer_any = true;
                parsed_any = true;
                continue;
            }
            // Gracefully accept & ignore background-attachment / box keywords in shorthand.
            if input
                .try_parse(|p| -> Result<(), CssParseError> {
                    let kw = p.expect_ident().map_err(|_| CssParseError)?;
                    if kw.eq_ignore_ascii_case("scroll")
                        || kw.eq_ignore_ascii_case("fixed")
                        || kw.eq_ignore_ascii_case("local")
                        || kw.eq_ignore_ascii_case("border-box")
                        || kw.eq_ignore_ascii_case("padding-box")
                        || kw.eq_ignore_ascii_case("content-box")
                    {
                        Ok(())
                    } else {
                        Err(CssParseError)
                    }
                })
                .is_ok()
            {
                layer_any = true;
                parsed_any = true;
                continue;
            }
            break;
        }
        if !layer_any {
            return Err(CssParseError);
        }
        if input.try_parse(Parser::expect_comma).is_err() {
            break;
        }
    }

    if !parsed_any {
        return Err(CssParseError);
    }

    Ok(RawBackgroundShorthand {
        color,
        images,
        position,
        size,
        repeat,
    })
}

/// Parses CSS `box-shadow` (`none` or comma-separated shadows).
///
/// # Errors
/// Returns [`CssParseError`] on malformed shadow syntax.
pub fn parse_box_shadow(input: &mut Parser<'_, '_>) -> Result<Vec<RawBoxShadow>, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }

    let mut shadows = Vec::new();
    loop {
        let mut inset = false;
        let mut color: Option<ColorValue> = None;
        let mut lengths: Vec<Length> = Vec::with_capacity(4);

        loop {
            if !inset
                && input
                    .try_parse(|p| p.expect_ident_matching("inset"))
                    .is_ok()
            {
                inset = true;
                continue;
            }
            if lengths.is_empty()
                && let Ok(first_len) = input.try_parse(parse_length)
            {
                lengths.push(first_len);
                while lengths.len() < 4 {
                    if let Ok(len) = input.try_parse(parse_length) {
                        lengths.push(len);
                    } else {
                        break;
                    }
                }
                continue;
            }
            if color.is_none()
                && let Ok(c) = input.try_parse(parse_color)
            {
                color = Some(c);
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
        let spread_radius = lengths.get(3).cloned().unwrap_or(Length::Zero);
        shadows.push(RawBoxShadow {
            inset,
            offset_x,
            offset_y,
            blur_radius,
            spread_radius,
            color: color.unwrap_or(ColorValue::CurrentColor),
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

/// Parses CSS 2D `transform` (`none` or one or more transform functions).
///
/// # Errors
/// Returns [`CssParseError`] if an unsupported or malformed function is encountered.
#[allow(clippy::too_many_lines)]
pub fn parse_transform(input: &mut Parser<'_, '_>) -> Result<Vec<RawTransformOp>, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }

    let mut ops = Vec::new();
    while !input.is_exhausted() {
        let fn_name = input
            .expect_function()
            .map_err(|_| CssParseError)?
            .to_ascii_lowercase();
        let op = match fn_name.as_str() {
            "translate" => input
                .parse_nested_block(|args| {
                    let tx = parse_length(args).map_err(|_| args.new_custom_error(()))?;
                    let ty = if args.try_parse(Parser::expect_comma).is_ok() {
                        parse_length(args).map_err(|_| args.new_custom_error(()))?
                    } else {
                        Length::Zero
                    };
                    args.skip_whitespace();
                    if !args.is_exhausted() {
                        return Err(args.new_custom_error(()));
                    }
                    Ok(RawTransformOp::Translate(tx, ty))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?,
            "translatex" => input
                .parse_nested_block(|args| {
                    let tx = parse_length(args).map_err(|_| args.new_custom_error(()))?;
                    args.skip_whitespace();
                    if !args.is_exhausted() {
                        return Err(args.new_custom_error(()));
                    }
                    Ok(RawTransformOp::Translate(tx, Length::Zero))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?,
            "translatey" => input
                .parse_nested_block(|args| {
                    let ty = parse_length(args).map_err(|_| args.new_custom_error(()))?;
                    args.skip_whitespace();
                    if !args.is_exhausted() {
                        return Err(args.new_custom_error(()));
                    }
                    Ok(RawTransformOp::Translate(Length::Zero, ty))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?,
            "scale" => input
                .parse_nested_block(|args| {
                    let sx = parse_scale_factor(args).map_err(|_| args.new_custom_error(()))?;
                    let sy = if args.try_parse(Parser::expect_comma).is_ok() {
                        parse_scale_factor(args).map_err(|_| args.new_custom_error(()))?
                    } else {
                        sx
                    };
                    args.skip_whitespace();
                    if !args.is_exhausted() {
                        return Err(args.new_custom_error(()));
                    }
                    Ok(RawTransformOp::Scale(sx, sy))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?,
            "scalex" => input
                .parse_nested_block(|args| {
                    let sx = parse_scale_factor(args).map_err(|_| args.new_custom_error(()))?;
                    args.skip_whitespace();
                    if !args.is_exhausted() {
                        return Err(args.new_custom_error(()));
                    }
                    Ok(RawTransformOp::Scale(sx, 1.0))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?,
            "scaley" => input
                .parse_nested_block(|args| {
                    let sy = parse_scale_factor(args).map_err(|_| args.new_custom_error(()))?;
                    args.skip_whitespace();
                    if !args.is_exhausted() {
                        return Err(args.new_custom_error(()));
                    }
                    Ok(RawTransformOp::Scale(1.0, sy))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?,
            "rotate" => input
                .parse_nested_block(|args| {
                    let rad = parse_angle_rad(args).map_err(|_| args.new_custom_error(()))?;
                    args.skip_whitespace();
                    if !args.is_exhausted() {
                        return Err(args.new_custom_error(()));
                    }
                    Ok(RawTransformOp::Rotate(rad))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?,
            "skew" => input
                .parse_nested_block(|args| {
                    let ax = parse_angle_rad(args).map_err(|_| args.new_custom_error(()))?;
                    let ay = if args.try_parse(Parser::expect_comma).is_ok() {
                        parse_angle_rad(args).map_err(|_| args.new_custom_error(()))?
                    } else {
                        0.0
                    };
                    args.skip_whitespace();
                    if !args.is_exhausted() {
                        return Err(args.new_custom_error(()));
                    }
                    Ok(RawTransformOp::Skew(ax, ay))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?,
            "skewx" => input
                .parse_nested_block(|args| {
                    let ax = parse_angle_rad(args).map_err(|_| args.new_custom_error(()))?;
                    args.skip_whitespace();
                    if !args.is_exhausted() {
                        return Err(args.new_custom_error(()));
                    }
                    Ok(RawTransformOp::Skew(ax, 0.0))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?,
            "skewy" => input
                .parse_nested_block(|args| {
                    let ay = parse_angle_rad(args).map_err(|_| args.new_custom_error(()))?;
                    args.skip_whitespace();
                    if !args.is_exhausted() {
                        return Err(args.new_custom_error(()));
                    }
                    Ok(RawTransformOp::Skew(0.0, ay))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?,
            "matrix" => input
                .parse_nested_block(|args| {
                    let mut vals = [0.0_f32; 6];
                    for (idx, slot) in vals.iter_mut().enumerate() {
                        if idx > 0 {
                            args.expect_comma()?;
                        }
                        let v = args.expect_number()?;
                        if !v.is_finite() {
                            return Err(args.new_custom_error(()));
                        }
                        *slot = v;
                    }
                    args.skip_whitespace();
                    if !args.is_exhausted() {
                        return Err(args.new_custom_error(()));
                    }
                    // CSS `matrix(a, b, c, d, tx, ty)` specifies `tx, ty` in CSS px (1 px = 0.75 pt).
                    vals[4] = Pt::from_px(vals[4]).raw();
                    vals[5] = Pt::from_px(vals[5]).raw();
                    Ok(RawTransformOp::Matrix(vals))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?,
            _ => return Err(CssParseError),
        };
        ops.push(op);
        input.skip_whitespace();
    }

    if ops.is_empty() {
        return Err(CssParseError);
    }
    Ok(ops)
}

fn parse_scale_factor(input: &mut Parser<'_, '_>) -> Result<f32, CssParseError> {
    match input.next().map_err(|_| CssParseError)? {
        Token::Number { value, .. } if value.is_finite() => Ok(*value),
        Token::Percentage { unit_value, .. } if unit_value.is_finite() => Ok(*unit_value),
        _ => Err(CssParseError),
    }
}

/// Parses CSS `transform-origin` (`<x> [<y>]`).
///
/// # Errors
/// Returns [`CssParseError`] if invalid.
pub fn parse_transform_origin(
    input: &mut Parser<'_, '_>,
) -> Result<RawTransformOrigin, CssParseError> {
    let pos = parse_position_2d(input)?;
    Ok(RawTransformOrigin { x: pos.x, y: pos.y })
}
