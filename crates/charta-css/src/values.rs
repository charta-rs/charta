//! `cssparser`-based value parsers for lengths, colors, fonts, borders, and `@page` descriptors.

use cssparser::{Parser, Token, color};

use crate::{
    BorderCollapse, BorderStyle, BreakRule, CaptionSide, Color, CssParseError, Display, FontStyle,
    PageSize, Pt, TableLayout, TextAlign, TextTransform, VerticalAlign,
};

/// An un-resolved CSS length value (resolved during style cascade).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Length {
    Pt(f32),
    Px(f32),
    Mm(f32),
    Cm(f32),
    In(f32),
    Em(f32),
    Rem(f32),
    Percent(f32),
    Zero,
}

impl Length {
    /// Resolves an absolute or font-relative length to PDF points.
    ///
    /// Percentage lengths scale against `percent_base` (typically the parent's `font_size`).
    #[must_use]
    pub fn resolve(self, em_font_size: Pt, rem_font_size: Pt, percent_base: Pt) -> Pt {
        match self {
            Self::Zero => Pt::ZERO,
            Self::Pt(v) => Pt(v),
            Self::Px(v) => Pt::from_px(v),
            Self::Mm(v) => Pt::from_mm(v),
            Self::Cm(v) => Pt::from_cm(v),
            Self::In(v) => Pt::from_in(v),
            Self::Em(v) => Pt(v * em_font_size.raw()),
            Self::Rem(v) => Pt(v * rem_font_size.raw()),
            Self::Percent(v) => Pt((v / 100.0) * percent_base.raw()),
        }
    }

    /// Resolves an absolute length (useful for `@page` descriptors where font metrics don't apply).
    #[must_use]
    pub fn resolve_absolute(self) -> Option<Pt> {
        match self {
            Self::Zero => Some(Pt::ZERO),
            Self::Pt(v) => Some(Pt(v)),
            Self::Px(v) => Some(Pt::from_px(v)),
            Self::Mm(v) => Some(Pt::from_mm(v)),
            Self::Cm(v) => Some(Pt::from_cm(v)),
            Self::In(v) => Some(Pt::from_in(v)),
            Self::Em(_) | Self::Rem(_) | Self::Percent(_) => None,
        }
    }
}

/// An un-resolved CSS margin value (`auto` or [`Length`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MarginLength {
    Auto,
    Length(Length),
}

/// Four-sided un-resolved margin lengths (`auto` or [`Length`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarginBoxLengths {
    pub top: MarginLength,
    pub right: MarginLength,
    pub bottom: MarginLength,
    pub left: MarginLength,
}

impl MarginBoxLengths {
    #[must_use]
    pub const fn uniform(value: MarginLength) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }
}

/// An un-resolved CSS `width` / dimension value (`auto` or [`Length`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SizeLength {
    Auto,
    Length(Length),
}

/// Four-sided un-resolved box lengths (top, right, bottom, left).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxLengths {
    pub top: Length,
    pub right: Length,
    pub bottom: Length,
    pub left: Length,
}

impl BoxLengths {
    #[must_use]
    pub const fn uniform(value: Length) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }
}

/// Un-resolved CSS color value (supports `currentColor`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorValue {
    Color(Color),
    CurrentColor,
}

/// Un-resolved `font-size` declaration value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FontSizeValue {
    Length(Length),
    Smaller,
    Larger,
}

/// Un-resolved `line-height` declaration value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LineHeightValue {
    Normal,
    Number(f32),
    Length(Length),
}

/// Parsed partial border side from a shorthand like `border-bottom: 2px solid #111827`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderShorthand {
    pub width: Length,
    pub style: BorderStyle,
    pub color: ColorValue,
}

/// Parses a CSS length or percentage (plus unitless `0`).
///
/// # Errors
/// Returns [`CssParseError`] if the next token is not a supported length or percentage.
pub fn parse_length(input: &mut Parser<'_, '_>) -> Result<Length, CssParseError> {
    let token = input.next().map_err(|_| CssParseError)?;
    match token {
        Token::Dimension { value, unit, .. } => {
            if unit.eq_ignore_ascii_case("pt") {
                Ok(Length::Pt(*value))
            } else if unit.eq_ignore_ascii_case("px") {
                Ok(Length::Px(*value))
            } else if unit.eq_ignore_ascii_case("mm") {
                Ok(Length::Mm(*value))
            } else if unit.eq_ignore_ascii_case("cm") {
                Ok(Length::Cm(*value))
            } else if unit.eq_ignore_ascii_case("in") {
                Ok(Length::In(*value))
            } else if unit.eq_ignore_ascii_case("em") {
                Ok(Length::Em(*value))
            } else if unit.eq_ignore_ascii_case("rem") {
                Ok(Length::Rem(*value))
            } else {
                Err(CssParseError)
            }
        }
        Token::Percentage { unit_value, .. } => Ok(Length::Percent(*unit_value * 100.0)),
        Token::Number { value, .. } if *value == 0.0 => Ok(Length::Zero),
        _ => Err(CssParseError),
    }
}

/// Parses a CSS margin length (`auto` or a length/percentage).
///
/// # Errors
/// Returns [`CssParseError`] if the token is neither a length nor `auto`.
pub fn parse_margin_length(input: &mut Parser<'_, '_>) -> Result<MarginLength, CssParseError> {
    if input
        .try_parse(|p| p.expect_ident_matching("auto"))
        .is_ok()
    {
        return Ok(MarginLength::Auto);
    }
    parse_length(input).map(MarginLength::Length)
}

/// Parses a 1-, 2-, 3-, or 4-value margin shorthand (preserving `auto`).
///
/// # Errors
/// Returns [`CssParseError`] if no valid margin length is found.
pub fn parse_margin_box_shorthand(
    input: &mut Parser<'_, '_>,
) -> Result<MarginBoxLengths, CssParseError> {
    let mut vals = Vec::with_capacity(4);
    while vals.len() < 4 {
        match input.try_parse(parse_margin_length) {
            Ok(len) => vals.push(len),
            Err(CssParseError) => break,
        }
    }

    match vals.as_slice() {
        [a] => Ok(MarginBoxLengths::uniform(*a)),
        [v, h] => Ok(MarginBoxLengths {
            top: *v,
            right: *h,
            bottom: *v,
            left: *h,
        }),
        [t, h, b] => Ok(MarginBoxLengths {
            top: *t,
            right: *h,
            bottom: *b,
            left: *h,
        }),
        [t, r, b, l] => Ok(MarginBoxLengths {
            top: *t,
            right: *r,
            bottom: *b,
            left: *l,
        }),
        _ => Err(CssParseError),
    }
}

/// Parses a CSS `width` value (`auto`, length, or percentage).
///
/// # Errors
/// Returns [`CssParseError`] if the token is neither a length/percentage nor `auto`.
pub fn parse_size_length(input: &mut Parser<'_, '_>) -> Result<SizeLength, CssParseError> {
    if input
        .try_parse(|p| p.expect_ident_matching("auto"))
        .is_ok()
    {
        return Ok(SizeLength::Auto);
    }
    parse_length(input).map(SizeLength::Length)
}

/// Parses a 1-, 2-, 3-, or 4-value box shorthand (e.g. `padding: 10pt 12pt`).
///
/// # Errors
/// Returns [`CssParseError`] if no valid length is found.
pub fn parse_box_shorthand(
    input: &mut Parser<'_, '_>,
    allow_auto: bool,
) -> Result<BoxLengths, CssParseError> {
    let mut vals = Vec::with_capacity(4);
    while vals.len() < 4 {
        let parsed = input.try_parse(|p| {
            if allow_auto
                && p.try_parse(|inner| inner.expect_ident_matching("auto"))
                    .is_ok()
            {
                return Ok(Length::Zero);
            }
            parse_length(p)
        });
        match parsed {
            Ok(len) => vals.push(len),
            Err(CssParseError) => break,
        }
    }

    match vals.as_slice() {
        [a] => Ok(BoxLengths::uniform(*a)),
        [v, h] => Ok(BoxLengths {
            top: *v,
            right: *h,
            bottom: *v,
            left: *h,
        }),
        [t, h, b] => Ok(BoxLengths {
            top: *t,
            right: *h,
            bottom: *b,
            left: *h,
        }),
        [t, r, b, l] => Ok(BoxLengths {
            top: *t,
            right: *r,
            bottom: *b,
            left: *l,
        }),
        _ => Err(CssParseError),
    }
}

/// Parses a CSS color (`#hex`, named color, `transparent`, `currentColor`, `rgb()`, `rgba()`).
///
/// # Errors
/// Returns [`CssParseError`] if the input does not represent a supported CSS color.
pub fn parse_color(input: &mut Parser<'_, '_>) -> Result<ColorValue, CssParseError> {
    let token = input.next().map_err(|_| CssParseError)?.clone();
    match token {
        Token::Hash(hex) | Token::IDHash(hex) => {
            let (r, g, b, a) = color::parse_hash_color(hex.as_bytes()).map_err(|()| CssParseError)?;
            Ok(ColorValue::Color(Color::rgba(
                r,
                g,
                b,
                color::clamp_unit_f32(a),
            )))
        }
        Token::Ident(ident) => {
            if ident.eq_ignore_ascii_case("transparent") {
                Ok(ColorValue::Color(Color::TRANSPARENT))
            } else if ident.eq_ignore_ascii_case("currentcolor") {
                Ok(ColorValue::CurrentColor)
            } else {
                let (r, g, b) = color::parse_named_color(&ident).map_err(|()| CssParseError)?;
                Ok(ColorValue::Color(Color::rgb(r, g, b)))
            }
        }
        Token::Function(name)
            if name.eq_ignore_ascii_case("rgb") || name.eq_ignore_ascii_case("rgba") =>
        {
            input
                .parse_nested_block(|args| {
                    parse_rgb_args(args).map_err(|_| args.new_custom_error(()))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
                .map(ColorValue::Color)
        }
        _ => Err(CssParseError),
    }
}

fn parse_rgb_args(input: &mut Parser<'_, '_>) -> Result<Color, CssParseError> {
    let r = parse_rgb_channel(input)?;
    let uses_commas = input.try_parse(Parser::expect_comma).is_ok();
    let g = parse_rgb_channel(input)?;
    if uses_commas {
        input.expect_comma().map_err(|_| CssParseError)?;
    }
    let b = parse_rgb_channel(input)?;

    let a = if input.is_exhausted() {
        255
    } else if uses_commas {
        input.expect_comma().map_err(|_| CssParseError)?;
        parse_alpha(input)?
    } else {
        input.expect_delim('/').map_err(|_| CssParseError)?;
        parse_alpha(input)?
    };

    if !input.is_exhausted() {
        return Err(CssParseError);
    }
    Ok(Color::rgba(r, g, b, a))
}

fn parse_rgb_channel(input: &mut Parser<'_, '_>) -> Result<u8, CssParseError> {
    match input.next().map_err(|_| CssParseError)? {
        Token::Number { value, .. } => Ok(color::clamp_floor_256_f32(*value)),
        Token::Percentage { unit_value, .. } => Ok(color::clamp_unit_f32(*unit_value)),
        _ => Err(CssParseError),
    }
}

fn parse_alpha(input: &mut Parser<'_, '_>) -> Result<u8, CssParseError> {
    match input.next().map_err(|_| CssParseError)? {
        Token::Number { value, .. } => Ok(color::clamp_unit_f32(*value)),
        Token::Percentage { unit_value, .. } => Ok(color::clamp_unit_f32(*unit_value)),
        _ => Err(CssParseError),
    }
}

/// Parses a `font-family` comma-separated list of family names.
///
/// # Errors
/// Returns [`CssParseError`] if no valid font family name is found.
pub fn parse_font_family(input: &mut Parser<'_, '_>) -> Result<Vec<String>, CssParseError> {
    let mut families = Vec::new();
    loop {
        input.skip_whitespace();
        let state = input.state();
        match input.next().map_err(|_| CssParseError)? {
            Token::QuotedString(s) => families.push(s.to_string()),
            Token::Ident(first) => {
                let mut name = first.to_string();
                while let Ok(part) =
                    input.try_parse(|p| p.expect_ident().map(ToString::to_string))
                {
                    name.push(' ');
                    name.push_str(&part);
                }
                families.push(name);
            }
            _ => {
                input.reset(&state);
                return Err(CssParseError);
            }
        }
        if input.try_parse(Parser::expect_comma).is_err() {
            break;
        }
    }
    if families.is_empty() {
        return Err(CssParseError);
    }
    Ok(families)
}

/// Parses a CSS `font-size` value.
///
/// # Errors
/// Returns [`CssParseError`] if the input is not a recognized font size.
pub fn parse_font_size(input: &mut Parser<'_, '_>) -> Result<FontSizeValue, CssParseError> {
    if let Ok(len) = input.try_parse(parse_length) {
        return Ok(FontSizeValue::Length(len));
    }
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("xx-small") {
        Ok(FontSizeValue::Length(Length::Pt(6.75)))
    } else if ident.eq_ignore_ascii_case("x-small") {
        Ok(FontSizeValue::Length(Length::Pt(7.5)))
    } else if ident.eq_ignore_ascii_case("small") {
        Ok(FontSizeValue::Length(Length::Pt(10.0)))
    } else if ident.eq_ignore_ascii_case("medium") {
        Ok(FontSizeValue::Length(Length::Pt(12.0)))
    } else if ident.eq_ignore_ascii_case("large") {
        Ok(FontSizeValue::Length(Length::Pt(13.5)))
    } else if ident.eq_ignore_ascii_case("x-large") {
        Ok(FontSizeValue::Length(Length::Pt(18.0)))
    } else if ident.eq_ignore_ascii_case("xx-large") {
        Ok(FontSizeValue::Length(Length::Pt(24.0)))
    } else if ident.eq_ignore_ascii_case("smaller") {
        Ok(FontSizeValue::Smaller)
    } else if ident.eq_ignore_ascii_case("larger") {
        Ok(FontSizeValue::Larger)
    } else {
        Err(CssParseError)
    }
}

/// Parses a CSS `font-weight` value into a numeric weight `100..=900`.
///
/// # Errors
/// Returns [`CssParseError`] if the value is not a valid weight keyword or number.
pub fn parse_font_weight(input: &mut Parser<'_, '_>) -> Result<u16, CssParseError> {
    match input.next().map_err(|_| CssParseError)? {
        Token::Number { value, .. } if *value >= 1.0 && *value <= 1000.0 => {
            Ok(value.round().clamp(100.0, 900.0) as u16)
        }
        Token::Ident(ident) => {
            if ident.eq_ignore_ascii_case("normal") {
                Ok(400)
            } else if ident.eq_ignore_ascii_case("bold") || ident.eq_ignore_ascii_case("bolder") {
                Ok(700)
            } else if ident.eq_ignore_ascii_case("lighter") {
                Ok(300)
            } else {
                Err(CssParseError)
            }
        }
        _ => Err(CssParseError),
    }
}

/// Parses a CSS `font-style` value.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_font_style(input: &mut Parser<'_, '_>) -> Result<FontStyle, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("normal") {
        Ok(FontStyle::Normal)
    } else if ident.eq_ignore_ascii_case("italic") {
        Ok(FontStyle::Italic)
    } else if ident.eq_ignore_ascii_case("oblique") {
        Ok(FontStyle::Oblique)
    } else {
        Err(CssParseError)
    }
}

/// Parses a CSS `line-height` value.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized tokens.
pub fn parse_line_height(input: &mut Parser<'_, '_>) -> Result<LineHeightValue, CssParseError> {
    if input
        .try_parse(|p| p.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok(LineHeightValue::Normal);
    }
    if let Ok(n) = input.try_parse(|p| match p.next().map_err(|_| CssParseError)? {
        Token::Number { value, .. } if *value >= 0.0 => Ok(*value),
        _ => Err(CssParseError),
    }) {
        return Ok(LineHeightValue::Number(n));
    }
    parse_length(input).map(LineHeightValue::Length)
}

/// Parses a CSS `display` value.
///
/// # Errors
/// Returns [`CssParseError`] on unsupported display keywords.
pub fn parse_display(input: &mut Parser<'_, '_>) -> Result<Display, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("block") {
        Ok(Display::Block)
    } else if ident.eq_ignore_ascii_case("inline") {
        Ok(Display::Inline)
    } else if ident.eq_ignore_ascii_case("inline-block") {
        Ok(Display::InlineBlock)
    } else if ident.eq_ignore_ascii_case("flex") {
        Ok(Display::Flex)
    } else if ident.eq_ignore_ascii_case("table") {
        Ok(Display::Table)
    } else if ident.eq_ignore_ascii_case("table-header-group") {
        Ok(Display::TableHeaderGroup)
    } else if ident.eq_ignore_ascii_case("table-footer-group") {
        Ok(Display::TableFooterGroup)
    } else if ident.eq_ignore_ascii_case("table-row-group") {
        Ok(Display::TableRowGroup)
    } else if ident.eq_ignore_ascii_case("table-row") {
        Ok(Display::TableRow)
    } else if ident.eq_ignore_ascii_case("table-cell") {
        Ok(Display::TableCell)
    } else if ident.eq_ignore_ascii_case("table-column") {
        Ok(Display::TableColumn)
    } else if ident.eq_ignore_ascii_case("table-column-group") {
        Ok(Display::TableColumnGroup)
    } else if ident.eq_ignore_ascii_case("table-caption") {
        Ok(Display::TableCaption)
    } else if ident.eq_ignore_ascii_case("list-item") {
        Ok(Display::ListItem)
    } else if ident.eq_ignore_ascii_case("none") {
        Ok(Display::None)
    } else {
        Err(CssParseError)
    }
}

/// Parses a CSS `text-align` value.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_text_align(input: &mut Parser<'_, '_>) -> Result<TextAlign, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("left") || ident.eq_ignore_ascii_case("start") {
        Ok(TextAlign::Left)
    } else if ident.eq_ignore_ascii_case("right") || ident.eq_ignore_ascii_case("end") {
        Ok(TextAlign::Right)
    } else if ident.eq_ignore_ascii_case("center") {
        Ok(TextAlign::Center)
    } else if ident.eq_ignore_ascii_case("justify") {
        Ok(TextAlign::Justify)
    } else {
        Err(CssParseError)
    }
}

/// Parses `break-before`, `break-after`, `break-inside`, and legacy `page-break-*` values.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_break_rule(input: &mut Parser<'_, '_>) -> Result<BreakRule, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("auto") {
        Ok(BreakRule::Auto)
    } else if ident.eq_ignore_ascii_case("always")
        || ident.eq_ignore_ascii_case("page")
        || ident.eq_ignore_ascii_case("left")
        || ident.eq_ignore_ascii_case("right")
    {
        Ok(BreakRule::Always)
    } else if ident.eq_ignore_ascii_case("avoid") || ident.eq_ignore_ascii_case("avoid-page") {
        Ok(BreakRule::Avoid)
    } else {
        Err(CssParseError)
    }
}

/// Parses a CSS `border-*-width` value (`thin`, `medium`, `thick`, or length).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized tokens.
pub fn parse_border_width(input: &mut Parser<'_, '_>) -> Result<Length, CssParseError> {
    if let Ok(len) = input.try_parse(parse_length) {
        return Ok(len);
    }
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("thin") {
        Ok(Length::Px(1.0))
    } else if ident.eq_ignore_ascii_case("medium") {
        Ok(Length::Px(3.0))
    } else if ident.eq_ignore_ascii_case("thick") {
        Ok(Length::Px(5.0))
    } else {
        Err(CssParseError)
    }
}

/// Parses a CSS `border-*-style` keyword.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_border_style(input: &mut Parser<'_, '_>) -> Result<BorderStyle, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("none") {
        Ok(BorderStyle::None)
    } else if ident.eq_ignore_ascii_case("hidden") {
        Ok(BorderStyle::Hidden)
    } else if ident.eq_ignore_ascii_case("solid") {
        Ok(BorderStyle::Solid)
    } else if ident.eq_ignore_ascii_case("dashed") {
        Ok(BorderStyle::Dashed)
    } else if ident.eq_ignore_ascii_case("dotted") {
        Ok(BorderStyle::Dotted)
    } else if ident.eq_ignore_ascii_case("double") {
        Ok(BorderStyle::Double)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `border-collapse` (`separate` or `collapse`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_border_collapse(input: &mut Parser<'_, '_>) -> Result<BorderCollapse, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("separate") {
        Ok(BorderCollapse::Separate)
    } else if ident.eq_ignore_ascii_case("collapse") {
        Ok(BorderCollapse::Collapse)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `border-spacing` (1 or 2 lengths: `h` or `h v`).
///
/// # Errors
/// Returns [`CssParseError`] if no valid length is found.
pub fn parse_border_spacing(input: &mut Parser<'_, '_>) -> Result<(Length, Length), CssParseError> {
    let first = parse_length(input)?;
    let second = input.try_parse(parse_length).unwrap_or(first);
    Ok((first, second))
}

/// Parses CSS `table-layout` (`auto` or `fixed`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_table_layout(input: &mut Parser<'_, '_>) -> Result<TableLayout, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("auto") {
        Ok(TableLayout::Auto)
    } else if ident.eq_ignore_ascii_case("fixed") {
        Ok(TableLayout::Fixed)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `vertical-align` (`top`, `middle`, `bottom`, `baseline`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_vertical_align(input: &mut Parser<'_, '_>) -> Result<VerticalAlign, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("top") || ident.eq_ignore_ascii_case("text-top") {
        Ok(VerticalAlign::Top)
    } else if ident.eq_ignore_ascii_case("middle") {
        Ok(VerticalAlign::Middle)
    } else if ident.eq_ignore_ascii_case("bottom") || ident.eq_ignore_ascii_case("text-bottom") {
        Ok(VerticalAlign::Bottom)
    } else if ident.eq_ignore_ascii_case("baseline") {
        Ok(VerticalAlign::Baseline)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `caption-side` (`top` or `bottom`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_caption_side(input: &mut Parser<'_, '_>) -> Result<CaptionSide, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("top") {
        Ok(CaptionSide::Top)
    } else if ident.eq_ignore_ascii_case("bottom") {
        Ok(CaptionSide::Bottom)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `text-transform` (`none`, `uppercase`, `lowercase`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_text_transform(input: &mut Parser<'_, '_>) -> Result<TextTransform, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("none") {
        Ok(TextTransform::None)
    } else if ident.eq_ignore_ascii_case("uppercase") {
        Ok(TextTransform::Uppercase)
    } else if ident.eq_ignore_ascii_case("lowercase") {
        Ok(TextTransform::Lowercase)
    } else {
        Err(CssParseError)
    }
}

/// Parses a `border` / `border-top|right|bottom|left` shorthand (width, style, color in any order).
///
/// # Errors
/// Returns [`CssParseError`] if no valid border component is found.
pub fn parse_border_shorthand(
    input: &mut Parser<'_, '_>,
) -> Result<BorderShorthand, CssParseError> {
    let mut width: Option<Length> = None;
    let mut style: Option<BorderStyle> = None;
    let mut color_val: Option<ColorValue> = None;
    let mut parsed_any = false;

    loop {
        if width.is_none()
            && let Ok(w) = input.try_parse(parse_border_width)
        {
            width = Some(w);
            parsed_any = true;
            continue;
        }
        if style.is_none()
            && let Ok(s) = input.try_parse(parse_border_style)
        {
            style = Some(s);
            parsed_any = true;
            continue;
        }
        if color_val.is_none()
            && let Ok(c) = input.try_parse(parse_color)
        {
            color_val = Some(c);
            parsed_any = true;
            continue;
        }
        break;
    }

    if !parsed_any {
        return Err(CssParseError);
    }

    Ok(BorderShorthand {
        width: width.unwrap_or(Length::Px(3.0)),
        style: style.unwrap_or(BorderStyle::None),
        color: color_val.unwrap_or(ColorValue::CurrentColor),
    })
}

/// Parses a positive integer (`orphans`, `widows`).
///
/// # Errors
/// Returns [`CssParseError`] if not a positive integer.
pub fn parse_positive_u16(input: &mut Parser<'_, '_>) -> Result<u16, CssParseError> {
    let n = input.expect_integer().map_err(|_| CssParseError)?;
    if n < 1 {
        return Err(CssParseError);
    }
    Ok(u16::try_from(n).unwrap_or(u16::MAX))
}

/// Parses `@page { size: ... }` (named sizes + orientation, or explicit 1-2 lengths).
///
/// # Errors
/// Returns [`CssParseError`] if the page size descriptor is invalid.
pub fn parse_page_size(input: &mut Parser<'_, '_>) -> Result<PageSize, CssParseError> {
    if let Ok(first) = input.try_parse(parse_length) {
        let w = first.resolve_absolute().ok_or(CssParseError)?;
        let h = if let Ok(second) = input.try_parse(parse_length) {
            second.resolve_absolute().ok_or(CssParseError)?
        } else {
            w
        };
        if w.raw() <= 0.0 || h.raw() <= 0.0 {
            return Err(CssParseError);
        }
        return Ok(PageSize {
            width: w,
            height: h,
        });
    }

    let mut named: Option<PageSize> = None;
    let mut orientation: Option<bool> = None; // Some(true) = landscape, Some(false) = portrait

    while let Ok(ident) = input.try_parse(|p| p.expect_ident().map(ToString::to_string)) {
        if ident.eq_ignore_ascii_case("a3") {
            named = Some(PageSize::A3);
        } else if ident.eq_ignore_ascii_case("a4") {
            named = Some(PageSize::A4);
        } else if ident.eq_ignore_ascii_case("a5") {
            named = Some(PageSize::A5);
        } else if ident.eq_ignore_ascii_case("letter") {
            named = Some(PageSize::LETTER);
        } else if ident.eq_ignore_ascii_case("legal") {
            named = Some(PageSize::LEGAL);
        } else if ident.eq_ignore_ascii_case("landscape") {
            orientation = Some(true);
        } else if ident.eq_ignore_ascii_case("portrait") {
            orientation = Some(false);
        } else {
            return Err(CssParseError);
        }
    }

    let base = match (named, orientation) {
        (Some(sz), _) => sz,
        (None, Some(_)) => PageSize::A4,
        (None, None) => return Err(CssParseError),
    };

    Ok(match orientation {
        Some(true) => base.landscape(),
        Some(false) => base.portrait(),
        None => base,
    })
}
