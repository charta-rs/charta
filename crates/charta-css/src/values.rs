//! `cssparser`-based value parsers for lengths, colors, fonts, borders, and `@page` descriptors.

use std::sync::Arc;

use cssparser::{Parser, Token, color};

use crate::calc::{CalcExpr, parse_math_length, parse_math_number};

use crate::{
    AlignContent, AlignItems, AlignSelf, BookmarkLevel, BookmarkState, BorderCollapse, BorderStyle,
    BoxSizing, BreakRule, CaptionSide, ClearMode, Color, ContentItem, ContentValue, CounterStyle,
    CssParseError, Display, FlexDirection, FlexWrap, FloatMode, FontStyle, GridAutoFlow,
    GridLinePlacement, GridRepeatCount, JustifyContent, JustifyItems, JustifySelf, LeaderPattern,
    ObjectFit, PageSize, Position, Pt, StringPolicy, StringSetEntry, TableLayout, TargetRef,
    TextAlign, TextTransform, VerticalAlign, ZIndex,
};

/// An un-resolved CSS length value (resolved during style cascade).
#[derive(Debug, Clone, PartialEq)]
pub enum Length {
    Pt(f32),
    Px(f32),
    Mm(f32),
    Cm(f32),
    In(f32),
    Em(f32),
    Rem(f32),
    Percent(f32),
    Calc(Arc<CalcExpr>),
    Zero,
}

impl Length {
    /// Resolves an absolute, font-relative, or `calc()` length to PDF points.
    ///
    /// Percentage lengths scale against `percent_base` (typically the parent's `font_size`).
    #[must_use]
    pub fn resolve(&self, em_font_size: Pt, rem_font_size: Pt, percent_base: Pt) -> Pt {
        match self {
            Self::Zero => Pt::ZERO,
            Self::Pt(v) => Pt(*v),
            Self::Px(v) => Pt::from_px(*v),
            Self::Mm(v) => Pt::from_mm(*v),
            Self::Cm(v) => Pt::from_cm(*v),
            Self::In(v) => Pt::from_in(*v),
            Self::Em(v) => Pt(*v * em_font_size.raw()),
            Self::Rem(v) => Pt(*v * rem_font_size.raw()),
            Self::Percent(v) => Pt((*v / 100.0) * percent_base.raw()),
            Self::Calc(expr) => expr.resolve(em_font_size, rem_font_size, percent_base),
        }
    }

    /// Resolves an absolute length (useful for `@page` descriptors where font metrics don't apply).
    #[must_use]
    pub fn resolve_absolute(&self) -> Option<Pt> {
        match self {
            Self::Zero => Some(Pt::ZERO),
            Self::Pt(v) => Some(Pt(*v)),
            Self::Px(v) => Some(Pt::from_px(*v)),
            Self::Mm(v) => Some(Pt::from_mm(*v)),
            Self::Cm(v) => Some(Pt::from_cm(*v)),
            Self::In(v) => Some(Pt::from_in(*v)),
            Self::Calc(expr) => expr.resolve_absolute(),
            Self::Em(_) | Self::Rem(_) | Self::Percent(_) => None,
        }
    }
}

/// An un-resolved CSS margin value (`auto` or [`Length`]).
#[derive(Debug, Clone, PartialEq)]
pub enum MarginLength {
    Auto,
    Length(Length),
}

/// Four-sided un-resolved margin lengths (`auto` or [`Length`]).
#[derive(Debug, Clone, PartialEq)]
pub struct MarginBoxLengths {
    pub top: MarginLength,
    pub right: MarginLength,
    pub bottom: MarginLength,
    pub left: MarginLength,
}

impl MarginBoxLengths {
    #[must_use]
    pub fn uniform(value: MarginLength) -> Self {
        Self {
            top: value.clone(),
            right: value.clone(),
            bottom: value.clone(),
            left: value,
        }
    }
}

/// An un-resolved CSS `width` / dimension value (`auto` or [`Length`]).
#[derive(Debug, Clone, PartialEq)]
pub enum SizeLength {
    Auto,
    Length(Length),
}

/// Four-sided un-resolved box lengths (top, right, bottom, left).
#[derive(Debug, Clone, PartialEq)]
pub struct BoxLengths {
    pub top: Length,
    pub right: Length,
    pub bottom: Length,
    pub left: Length,
}

impl BoxLengths {
    #[must_use]
    pub fn uniform(value: Length) -> Self {
        Self {
            top: value.clone(),
            right: value.clone(),
            bottom: value.clone(),
            left: value,
        }
    }
}

/// Un-resolved CSS color value (supports `currentColor` and `device-cmyk()`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColorValue {
    Color(Color),
    Cmyk(crate::modern::CmykColor),
    CurrentColor,
}

impl ColorValue {
    /// Resolves to `(srgb_color, optional_cmyk)`.
    #[must_use]
    pub fn resolve(
        self,
        current_color: Color,
        current_cmyk: Option<crate::modern::CmykColor>,
    ) -> (Color, Option<crate::modern::CmykColor>) {
        match self {
            Self::Color(c) => (c, None),
            Self::Cmyk(cmyk) => (cmyk.to_srgb(), Some(cmyk)),
            Self::CurrentColor => (current_color, current_cmyk),
        }
    }

    /// Resolves to an sRGB [`Color`] fallback.
    #[must_use]
    pub fn to_srgb(self, current_color: Color) -> Color {
        match self {
            Self::Color(c) => c,
            Self::Cmyk(cmyk) => cmyk.to_srgb(),
            Self::CurrentColor => current_color,
        }
    }
}

/// Un-resolved `font-size` declaration value.
#[derive(Debug, Clone, PartialEq)]
pub enum FontSizeValue {
    Length(Length),
    Smaller,
    Larger,
}

/// Un-resolved `line-height` declaration value.
#[derive(Debug, Clone, PartialEq)]
pub enum LineHeightValue {
    Normal,
    Number(f32),
    Length(Length),
}

/// Parsed partial border side from a shorthand like `border-bottom: 2px solid #111827`.
#[derive(Debug, Clone, PartialEq)]
pub struct BorderShorthand {
    pub width: Length,
    pub style: BorderStyle,
    pub color: ColorValue,
}

/// Parses a CSS length, percentage, unitless `0`, or math function (`calc()`/`min()`/`max()`/`clamp()`).
///
/// # Errors
/// Returns [`CssParseError`] if the next token is not a supported length or percentage.
pub fn parse_length(input: &mut Parser<'_, '_>) -> Result<Length, CssParseError> {
    if let Ok(expr) = input.try_parse(parse_math_length) {
        return Ok(Length::Calc(expr));
    }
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
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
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
        [a] => Ok(MarginBoxLengths::uniform(a.clone())),
        [v, h] => Ok(MarginBoxLengths {
            top: v.clone(),
            right: h.clone(),
            bottom: v.clone(),
            left: h.clone(),
        }),
        [t, h, b] => Ok(MarginBoxLengths {
            top: t.clone(),
            right: h.clone(),
            bottom: b.clone(),
            left: h.clone(),
        }),
        [t, r, b, l] => Ok(MarginBoxLengths {
            top: t.clone(),
            right: r.clone(),
            bottom: b.clone(),
            left: l.clone(),
        }),
        _ => Err(CssParseError),
    }
}

/// Parses a CSS `width` value (`auto`, length, or percentage).
///
/// # Errors
/// Returns [`CssParseError`] if the token is neither a length/percentage nor `auto`.
pub fn parse_size_length(input: &mut Parser<'_, '_>) -> Result<SizeLength, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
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
        [a] => Ok(BoxLengths::uniform(a.clone())),
        [v, h] => Ok(BoxLengths {
            top: v.clone(),
            right: h.clone(),
            bottom: v.clone(),
            left: h.clone(),
        }),
        [t, h, b] => Ok(BoxLengths {
            top: t.clone(),
            right: h.clone(),
            bottom: b.clone(),
            left: h.clone(),
        }),
        [t, r, b, l] => Ok(BoxLengths {
            top: t.clone(),
            right: r.clone(),
            bottom: b.clone(),
            left: l.clone(),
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
            let (r, g, b, a) =
                color::parse_hash_color(hex.as_bytes()).map_err(|()| CssParseError)?;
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
        Token::Function(name)
            if name.eq_ignore_ascii_case("hsl") || name.eq_ignore_ascii_case("hsla") =>
        {
            input
                .parse_nested_block(|args| {
                    crate::color4::parse_hsl_args(args).map_err(|_| args.new_custom_error(()))
                })
                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
                .map(ColorValue::Color)
        }
        Token::Function(name) if name.eq_ignore_ascii_case("hwb") => input
            .parse_nested_block(|args| {
                crate::color4::parse_hwb_args(args).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            .map(ColorValue::Color),
        Token::Function(name) if name.eq_ignore_ascii_case("oklab") => input
            .parse_nested_block(|args| {
                crate::color4::parse_oklab_args(args).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            .map(ColorValue::Color),
        Token::Function(name) if name.eq_ignore_ascii_case("oklch") => input
            .parse_nested_block(|args| {
                crate::color4::parse_oklch_args(args).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            .map(ColorValue::Color),
        Token::Function(name) if name.eq_ignore_ascii_case("lab") => input
            .parse_nested_block(|args| {
                crate::color4::parse_lab_args(args).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            .map(ColorValue::Color),
        Token::Function(name) if name.eq_ignore_ascii_case("lch") => input
            .parse_nested_block(|args| {
                crate::color4::parse_lch_args(args).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            .map(ColorValue::Color),
        Token::Function(name) if name.eq_ignore_ascii_case("color-mix") => input
            .parse_nested_block(|args| {
                crate::color4::parse_color_mix_args(args).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            .map(ColorValue::Color),
        Token::Function(name) if name.eq_ignore_ascii_case("device-cmyk") => input
            .parse_nested_block(|args| {
                crate::modern::parse_device_cmyk_args(args).map_err(|_| args.new_custom_error(()))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            .map(ColorValue::Cmyk),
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
                while let Ok(part) = input.try_parse(|p| p.expect_ident().map(ToString::to_string))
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
    if let Ok(n) = input.try_parse(parse_math_number)
        && n >= 0.0
    {
        return Ok(LineHeightValue::Number(n));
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
    } else if ident.eq_ignore_ascii_case("inline-flex") {
        Ok(Display::InlineFlex)
    } else if ident.eq_ignore_ascii_case("grid") {
        Ok(Display::Grid)
    } else if ident.eq_ignore_ascii_case("inline-grid") {
        Ok(Display::InlineGrid)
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
    if ident.eq_ignore_ascii_case("start") {
        Ok(TextAlign::Start)
    } else if ident.eq_ignore_ascii_case("end") {
        Ok(TextAlign::End)
    } else if ident.eq_ignore_ascii_case("left") {
        Ok(TextAlign::Left)
    } else if ident.eq_ignore_ascii_case("right") {
        Ok(TextAlign::Right)
    } else if ident.eq_ignore_ascii_case("center") {
        Ok(TextAlign::Center)
    } else if ident.eq_ignore_ascii_case("justify") {
        Ok(TextAlign::Justify)
    } else {
        Err(CssParseError)
    }
}

/// Parses a CSS `direction` value (`ltr` or `rtl`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_direction(input: &mut Parser<'_, '_>) -> Result<crate::Direction, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("ltr") {
        Ok(crate::Direction::Ltr)
    } else if ident.eq_ignore_ascii_case("rtl") {
        Ok(crate::Direction::Rtl)
    } else {
        Err(CssParseError)
    }
}

/// Parses a CSS `unicode-bidi` value.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_unicode_bidi(input: &mut Parser<'_, '_>) -> Result<crate::UnicodeBidi, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("normal") {
        Ok(crate::UnicodeBidi::Normal)
    } else if ident.eq_ignore_ascii_case("embed") {
        Ok(crate::UnicodeBidi::Embed)
    } else if ident.eq_ignore_ascii_case("isolate") {
        Ok(crate::UnicodeBidi::Isolate)
    } else if ident.eq_ignore_ascii_case("bidi-override") {
        Ok(crate::UnicodeBidi::BidiOverride)
    } else if ident.eq_ignore_ascii_case("isolate-override") {
        Ok(crate::UnicodeBidi::IsolateOverride)
    } else if ident.eq_ignore_ascii_case("plaintext") {
        Ok(crate::UnicodeBidi::Plaintext)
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
    } else if ident.eq_ignore_ascii_case("always") || ident.eq_ignore_ascii_case("page") {
        Ok(BreakRule::Always)
    } else if ident.eq_ignore_ascii_case("left") || ident.eq_ignore_ascii_case("verso") {
        Ok(BreakRule::Left)
    } else if ident.eq_ignore_ascii_case("right") || ident.eq_ignore_ascii_case("recto") {
        Ok(BreakRule::Right)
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
    let second = input
        .try_parse(parse_length)
        .unwrap_or_else(|_| first.clone());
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

/// Parses CSS `vertical-align` (`top`, `middle`, `bottom`, `baseline`, `super`, `sub`).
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
    } else if ident.eq_ignore_ascii_case("super") {
        Ok(VerticalAlign::Super)
    } else if ident.eq_ignore_ascii_case("sub") {
        Ok(VerticalAlign::Sub)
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

/// Parses CSS `text-transform` (`none`, `uppercase`, `lowercase`, `capitalize`).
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
    } else if ident.eq_ignore_ascii_case("capitalize") {
        Ok(TextTransform::Capitalize)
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

/// Un-resolved four-corner `border-radius` lengths.
#[derive(Debug, Clone, PartialEq)]
pub struct BorderRadiusLengths {
    pub top_left: Length,
    pub top_right: Length,
    pub bottom_right: Length,
    pub bottom_left: Length,
}

/// Un-resolved `flex` shorthand (`flex-grow`, `flex-shrink`, `flex-basis`).
#[derive(Debug, Clone, PartialEq)]
pub struct FlexShorthand {
    pub grow: f32,
    pub shrink: f32,
    pub basis: SizeLength,
}

/// Un-resolved `gap` shorthand (`row-gap`, `column-gap`).
#[derive(Debug, Clone, PartialEq)]
pub struct GapLengths {
    pub row: Length,
    pub column: Length,
}

/// Un-resolved breadth of a CSS Grid track.
#[derive(Debug, Clone, PartialEq)]
pub enum RawGridTrackBreadth {
    Auto,
    MinContent,
    MaxContent,
    Length(Length),
    Fr(f32),
}

/// Un-resolved CSS Grid track sizing function.
#[derive(Debug, Clone, PartialEq)]
pub enum RawGridTrackSize {
    Single(RawGridTrackBreadth),
    MinMax(RawGridTrackBreadth, RawGridTrackBreadth),
}

/// Un-resolved entry in `grid-template-columns` / `grid-template-rows`.
#[derive(Debug, Clone, PartialEq)]
pub enum RawGridTrackEntry {
    Single(RawGridTrackSize),
    Repeat(GridRepeatCount, Vec<RawGridTrackSize>),
}

/// Parses `max-width` / `max-height` (`none`, `auto`, length, or percentage).
///
/// # Errors
/// Returns [`CssParseError`] if the token is invalid.
pub fn parse_size_length_or_none(input: &mut Parser<'_, '_>) -> Result<SizeLength, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(SizeLength::Auto);
    }
    parse_size_length(input)
}

/// Parses CSS `box-sizing` (`content-box` or `border-box`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_box_sizing(input: &mut Parser<'_, '_>) -> Result<BoxSizing, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("content-box") {
        Ok(BoxSizing::ContentBox)
    } else if ident.eq_ignore_ascii_case("border-box") {
        Ok(BoxSizing::BorderBox)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `aspect-ratio` (`auto`, `<number>`, or `<number> / <number>`).
///
/// # Errors
/// Returns [`CssParseError`] on invalid ratios.
pub fn parse_aspect_ratio(input: &mut Parser<'_, '_>) -> Result<Option<f32>, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(None);
    }
    let num = input.expect_number().map_err(|_| CssParseError)?;
    if num <= 0.0 || !num.is_finite() {
        return Err(CssParseError);
    }
    if input.try_parse(|p| p.expect_delim('/')).is_ok() {
        let den = input.expect_number().map_err(|_| CssParseError)?;
        if den <= 0.0 || !den.is_finite() {
            return Err(CssParseError);
        }
        Ok(Some(num / den))
    } else {
        Ok(Some(num))
    }
}

/// Parses CSS `letter-spacing` (`normal` or a length).
///
/// # Errors
/// Returns [`CssParseError`] on invalid values.
pub fn parse_letter_spacing(input: &mut Parser<'_, '_>) -> Result<Length, CssParseError> {
    if input
        .try_parse(|p| p.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok(Length::Zero);
    }
    parse_length(input)
}

/// Parses CSS `border-radius` (1 to 4 lengths; optional `/` vertical radii ignored gracefully).
///
/// # Errors
/// Returns [`CssParseError`] if no valid length is found.
pub fn parse_border_radius(
    input: &mut Parser<'_, '_>,
) -> Result<BorderRadiusLengths, CssParseError> {
    let mut vals = Vec::with_capacity(4);
    while vals.len() < 4 {
        match input.try_parse(parse_length) {
            Ok(len) => vals.push(len),
            Err(CssParseError) => break,
        }
    }
    // Consume optional `/ <vertical-radii>` syntax if present.
    if input.try_parse(|p| p.expect_delim('/')).is_ok() {
        let mut count = 0;
        while count < 4 && input.try_parse(parse_length).is_ok() {
            count += 1;
        }
        if count == 0 {
            return Err(CssParseError);
        }
    }

    match vals.as_slice() {
        [a] => Ok(BorderRadiusLengths {
            top_left: a.clone(),
            top_right: a.clone(),
            bottom_right: a.clone(),
            bottom_left: a.clone(),
        }),
        [tl_br, tr_bl] => Ok(BorderRadiusLengths {
            top_left: tl_br.clone(),
            top_right: tr_bl.clone(),
            bottom_right: tl_br.clone(),
            bottom_left: tr_bl.clone(),
        }),
        [tl, tr_bl, br] => Ok(BorderRadiusLengths {
            top_left: tl.clone(),
            top_right: tr_bl.clone(),
            bottom_right: br.clone(),
            bottom_left: tr_bl.clone(),
        }),
        [tl, tr, br, bl] => Ok(BorderRadiusLengths {
            top_left: tl.clone(),
            top_right: tr.clone(),
            bottom_right: br.clone(),
            bottom_left: bl.clone(),
        }),
        _ => Err(CssParseError),
    }
}

/// Parses CSS `flex-direction`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_flex_direction(input: &mut Parser<'_, '_>) -> Result<FlexDirection, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("row") {
        Ok(FlexDirection::Row)
    } else if ident.eq_ignore_ascii_case("row-reverse") {
        Ok(FlexDirection::RowReverse)
    } else if ident.eq_ignore_ascii_case("column") {
        Ok(FlexDirection::Column)
    } else if ident.eq_ignore_ascii_case("column-reverse") {
        Ok(FlexDirection::ColumnReverse)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `flex-wrap`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_flex_wrap(input: &mut Parser<'_, '_>) -> Result<FlexWrap, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("nowrap") {
        Ok(FlexWrap::NoWrap)
    } else if ident.eq_ignore_ascii_case("wrap") {
        Ok(FlexWrap::Wrap)
    } else if ident.eq_ignore_ascii_case("wrap-reverse") {
        Ok(FlexWrap::WrapReverse)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `flex-flow` shorthand (`<flex-direction> || <flex-wrap>`).
///
/// # Errors
/// Returns [`CssParseError`] if neither direction nor wrap is found.
pub fn parse_flex_flow(
    input: &mut Parser<'_, '_>,
) -> Result<(Option<FlexDirection>, Option<FlexWrap>), CssParseError> {
    let mut dir = None;
    let mut wrap = None;
    for _ in 0..2 {
        if dir.is_none()
            && let Ok(d) = input.try_parse(parse_flex_direction)
        {
            dir = Some(d);
            continue;
        }
        if wrap.is_none()
            && let Ok(w) = input.try_parse(parse_flex_wrap)
        {
            wrap = Some(w);
            continue;
        }
        break;
    }
    if dir.is_none() && wrap.is_none() {
        return Err(CssParseError);
    }
    Ok((dir, wrap))
}

/// Parses a non-negative floating-point number (for `flex-grow`, `flex-shrink`).
///
/// # Errors
/// Returns [`CssParseError`] if not a finite non-negative number.
pub fn parse_non_negative_f32(input: &mut Parser<'_, '_>) -> Result<f32, CssParseError> {
    let n = if let Ok(v) = input.try_parse(parse_math_number) {
        v
    } else {
        input.expect_number().map_err(|_| CssParseError)?
    };
    if n < 0.0 || !n.is_finite() {
        return Err(CssParseError);
    }
    Ok(n)
}

/// Parses a signed integer (for `order`).
///
/// # Errors
/// Returns [`CssParseError`] if not an integer.
pub fn parse_i32(input: &mut Parser<'_, '_>) -> Result<i32, CssParseError> {
    input.expect_integer().map_err(|_| CssParseError)
}

/// Parses CSS `flex` shorthand (`none`, `auto`, `initial`, or grow/shrink/basis combinations).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized syntax.
pub fn parse_flex_shorthand(input: &mut Parser<'_, '_>) -> Result<FlexShorthand, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(FlexShorthand {
            grow: 0.0,
            shrink: 0.0,
            basis: SizeLength::Auto,
        });
    }
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(FlexShorthand {
            grow: 1.0,
            shrink: 1.0,
            basis: SizeLength::Auto,
        });
    }
    if input
        .try_parse(|p| p.expect_ident_matching("initial"))
        .is_ok()
    {
        return Ok(FlexShorthand {
            grow: 0.0,
            shrink: 1.0,
            basis: SizeLength::Auto,
        });
    }

    let mut grow: Option<f32> = None;
    let mut shrink: Option<f32> = None;
    let mut basis: Option<SizeLength> = None;

    // CSS `flex` grammar: `[ <flex-grow> <flex-shrink>? || <flex-basis> ]`.
    for _ in 0..2 {
        if grow.is_none()
            && let Ok(g) = input.try_parse(parse_non_negative_f32)
        {
            grow = Some(g);
            if let Ok(s) = input.try_parse(parse_non_negative_f32) {
                shrink = Some(s);
            }
            continue;
        }
        if basis.is_none()
            && let Ok(b) = input.try_parse(parse_size_length)
        {
            basis = Some(b);
            continue;
        }
        break;
    }

    match (grow, shrink, basis) {
        (Some(g), s, b) => Ok(FlexShorthand {
            grow: g,
            shrink: s.unwrap_or(1.0),
            basis: b.unwrap_or(SizeLength::Length(Length::Zero)),
        }),
        (None, None, Some(b)) => Ok(FlexShorthand {
            grow: 1.0,
            shrink: 1.0,
            basis: b,
        }),
        _ => Err(CssParseError),
    }
}

/// Parses CSS `justify-content`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_justify_content(input: &mut Parser<'_, '_>) -> Result<JustifyContent, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("flex-start")
        || ident.eq_ignore_ascii_case("start")
        || ident.eq_ignore_ascii_case("left")
        || ident.eq_ignore_ascii_case("normal")
    {
        Ok(JustifyContent::FlexStart)
    } else if ident.eq_ignore_ascii_case("flex-end")
        || ident.eq_ignore_ascii_case("end")
        || ident.eq_ignore_ascii_case("right")
    {
        Ok(JustifyContent::FlexEnd)
    } else if ident.eq_ignore_ascii_case("center") {
        Ok(JustifyContent::Center)
    } else if ident.eq_ignore_ascii_case("space-between") {
        Ok(JustifyContent::SpaceBetween)
    } else if ident.eq_ignore_ascii_case("space-around") {
        Ok(JustifyContent::SpaceAround)
    } else if ident.eq_ignore_ascii_case("space-evenly") {
        Ok(JustifyContent::SpaceEvenly)
    } else if ident.eq_ignore_ascii_case("stretch") {
        Ok(JustifyContent::Stretch)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `align-items`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_align_items(input: &mut Parser<'_, '_>) -> Result<AlignItems, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("stretch") || ident.eq_ignore_ascii_case("normal") {
        Ok(AlignItems::Stretch)
    } else if ident.eq_ignore_ascii_case("flex-start")
        || ident.eq_ignore_ascii_case("start")
        || ident.eq_ignore_ascii_case("self-start")
    {
        Ok(AlignItems::FlexStart)
    } else if ident.eq_ignore_ascii_case("flex-end")
        || ident.eq_ignore_ascii_case("end")
        || ident.eq_ignore_ascii_case("self-end")
    {
        Ok(AlignItems::FlexEnd)
    } else if ident.eq_ignore_ascii_case("center") {
        Ok(AlignItems::Center)
    } else if ident.eq_ignore_ascii_case("baseline") {
        Ok(AlignItems::Baseline)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `align-self`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_align_self(input: &mut Parser<'_, '_>) -> Result<AlignSelf, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("auto") {
        Ok(AlignSelf::Auto)
    } else if ident.eq_ignore_ascii_case("stretch") || ident.eq_ignore_ascii_case("normal") {
        Ok(AlignSelf::Stretch)
    } else if ident.eq_ignore_ascii_case("flex-start")
        || ident.eq_ignore_ascii_case("start")
        || ident.eq_ignore_ascii_case("self-start")
    {
        Ok(AlignSelf::FlexStart)
    } else if ident.eq_ignore_ascii_case("flex-end")
        || ident.eq_ignore_ascii_case("end")
        || ident.eq_ignore_ascii_case("self-end")
    {
        Ok(AlignSelf::FlexEnd)
    } else if ident.eq_ignore_ascii_case("center") {
        Ok(AlignSelf::Center)
    } else if ident.eq_ignore_ascii_case("baseline") {
        Ok(AlignSelf::Baseline)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `align-content`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_align_content(input: &mut Parser<'_, '_>) -> Result<AlignContent, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("stretch") || ident.eq_ignore_ascii_case("normal") {
        Ok(AlignContent::Stretch)
    } else if ident.eq_ignore_ascii_case("flex-start") || ident.eq_ignore_ascii_case("start") {
        Ok(AlignContent::FlexStart)
    } else if ident.eq_ignore_ascii_case("flex-end") || ident.eq_ignore_ascii_case("end") {
        Ok(AlignContent::FlexEnd)
    } else if ident.eq_ignore_ascii_case("center") {
        Ok(AlignContent::Center)
    } else if ident.eq_ignore_ascii_case("space-between") {
        Ok(AlignContent::SpaceBetween)
    } else if ident.eq_ignore_ascii_case("space-around") {
        Ok(AlignContent::SpaceAround)
    } else if ident.eq_ignore_ascii_case("space-evenly") {
        Ok(AlignContent::SpaceEvenly)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `justify-items`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_justify_items(input: &mut Parser<'_, '_>) -> Result<JustifyItems, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("stretch") || ident.eq_ignore_ascii_case("normal") {
        Ok(JustifyItems::Stretch)
    } else if ident.eq_ignore_ascii_case("start")
        || ident.eq_ignore_ascii_case("flex-start")
        || ident.eq_ignore_ascii_case("left")
    {
        Ok(JustifyItems::Start)
    } else if ident.eq_ignore_ascii_case("end")
        || ident.eq_ignore_ascii_case("flex-end")
        || ident.eq_ignore_ascii_case("right")
    {
        Ok(JustifyItems::End)
    } else if ident.eq_ignore_ascii_case("center") {
        Ok(JustifyItems::Center)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `justify-self`.
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_justify_self(input: &mut Parser<'_, '_>) -> Result<JustifySelf, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("auto") {
        Ok(JustifySelf::Auto)
    } else if ident.eq_ignore_ascii_case("stretch") || ident.eq_ignore_ascii_case("normal") {
        Ok(JustifySelf::Stretch)
    } else if ident.eq_ignore_ascii_case("start")
        || ident.eq_ignore_ascii_case("flex-start")
        || ident.eq_ignore_ascii_case("left")
    {
        Ok(JustifySelf::Start)
    } else if ident.eq_ignore_ascii_case("end")
        || ident.eq_ignore_ascii_case("flex-end")
        || ident.eq_ignore_ascii_case("right")
    {
        Ok(JustifySelf::End)
    } else if ident.eq_ignore_ascii_case("center") {
        Ok(JustifySelf::Center)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `gap` shorthand (`<row-gap> <column-gap>?`).
///
/// # Errors
/// Returns [`CssParseError`] if no valid gap length is found.
pub fn parse_gap(input: &mut Parser<'_, '_>) -> Result<GapLengths, CssParseError> {
    let row = parse_gap_single(input)?;
    let column = input
        .try_parse(parse_gap_single)
        .unwrap_or_else(|_| row.clone());
    Ok(GapLengths { row, column })
}

/// Parses a single `row-gap` / `column-gap` value (`normal` or length/percentage).
///
/// # Errors
/// Returns [`CssParseError`] on invalid values.
pub fn parse_gap_single(input: &mut Parser<'_, '_>) -> Result<Length, CssParseError> {
    if input
        .try_parse(|p| p.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok(Length::Zero);
    }
    parse_length(input)
}

/// Parses CSS `grid-auto-flow` (`row`, `column`, `dense`, `row dense`, `column dense`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized tokens.
pub fn parse_grid_auto_flow(input: &mut Parser<'_, '_>) -> Result<GridAutoFlow, CssParseError> {
    let mut is_col = false;
    let mut saw_dir = false;
    let mut dense = false;
    let mut parsed_any = false;

    while let Ok(ident) = input.try_parse(|p| p.expect_ident().map(ToString::to_string)) {
        if ident.eq_ignore_ascii_case("row") && !saw_dir {
            is_col = false;
            saw_dir = true;
            parsed_any = true;
        } else if ident.eq_ignore_ascii_case("column") && !saw_dir {
            is_col = true;
            saw_dir = true;
            parsed_any = true;
        } else if ident.eq_ignore_ascii_case("dense") && !dense {
            dense = true;
            parsed_any = true;
        } else {
            return Err(CssParseError);
        }
    }

    if !parsed_any {
        return Err(CssParseError);
    }

    Ok(match (is_col, dense) {
        (false, false) => GridAutoFlow::Row,
        (false, true) => GridAutoFlow::RowDense,
        (true, false) => GridAutoFlow::Column,
        (true, true) => GridAutoFlow::ColumnDense,
    })
}

fn parse_grid_track_breadth(
    input: &mut Parser<'_, '_>,
) -> Result<RawGridTrackBreadth, CssParseError> {
    let state = input.state();
    match input.next().map_err(|_| CssParseError)? {
        Token::Ident(ident) => {
            if ident.eq_ignore_ascii_case("auto") {
                Ok(RawGridTrackBreadth::Auto)
            } else if ident.eq_ignore_ascii_case("min-content") {
                Ok(RawGridTrackBreadth::MinContent)
            } else if ident.eq_ignore_ascii_case("max-content") {
                Ok(RawGridTrackBreadth::MaxContent)
            } else {
                input.reset(&state);
                Err(CssParseError)
            }
        }
        Token::Dimension { value, unit, .. } if unit.eq_ignore_ascii_case("fr") => {
            if *value < 0.0 || !value.is_finite() {
                return Err(CssParseError);
            }
            Ok(RawGridTrackBreadth::Fr(*value))
        }
        _ => {
            input.reset(&state);
            parse_length(input).map(RawGridTrackBreadth::Length)
        }
    }
}

fn parse_grid_track_size(input: &mut Parser<'_, '_>) -> Result<RawGridTrackSize, CssParseError> {
    if let Ok((min_b, max_b)) = input.try_parse(|p| {
        p.expect_function_matching("minmax")
            .map_err(|_| CssParseError)?;
        p.parse_nested_block(|args| {
            let min_b = parse_grid_track_breadth(args).map_err(|_| args.new_custom_error(()))?;
            args.expect_comma().map_err(|_| args.new_custom_error(()))?;
            let max_b = parse_grid_track_breadth(args).map_err(|_| args.new_custom_error(()))?;
            Ok((min_b, max_b))
        })
        .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
    }) {
        return Ok(RawGridTrackSize::MinMax(min_b, max_b));
    }

    parse_grid_track_breadth(input).map(RawGridTrackSize::Single)
}

/// Parses CSS `grid-template-columns` / `grid-template-rows`.
///
/// # Errors
/// Returns [`CssParseError`] if no valid track list is parsed.
pub fn parse_grid_template_tracks(
    input: &mut Parser<'_, '_>,
) -> Result<Vec<RawGridTrackEntry>, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }

    let mut entries = Vec::new();
    loop {
        input.skip_whitespace();
        if input.is_exhausted() {
            break;
        }
        // Optional line names `[name1 name2]` are skipped gracefully.
        let _ = input.try_parse(|p| {
            p.expect_square_bracket_block().map_err(|_| CssParseError)?;
            Ok::<_, CssParseError>(())
        });
        input.skip_whitespace();
        if input.is_exhausted() {
            break;
        }

        if let Ok((count, tracks)) = input.try_parse(|p| {
            p.expect_function_matching("repeat")
                .map_err(|_| CssParseError)?;
            p.parse_nested_block(|args| {
                let count = if args
                    .try_parse(|a| a.expect_ident_matching("auto-fill"))
                    .is_ok()
                {
                    GridRepeatCount::AutoFill
                } else if args
                    .try_parse(|a| a.expect_ident_matching("auto-fit"))
                    .is_ok()
                {
                    GridRepeatCount::AutoFit
                } else {
                    let n = args
                        .expect_integer()
                        .map_err(|_| args.new_custom_error(()))?;
                    if n < 1 {
                        return Err(args.new_custom_error(()));
                    }
                    GridRepeatCount::Count(u16::try_from(n).unwrap_or(1_000).clamp(1, 1_000))
                };
                args.expect_comma().map_err(|_| args.new_custom_error(()))?;
                let mut repeated = Vec::new();
                while let Ok(sz) = args.try_parse(parse_grid_track_size) {
                    repeated.push(sz);
                }
                if repeated.is_empty() {
                    return Err(args.new_custom_error(()));
                }
                Ok((count, repeated))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
        }) {
            entries.push(RawGridTrackEntry::Repeat(count, tracks));
            continue;
        }

        if let Ok(sz) = input.try_parse(parse_grid_track_size) {
            entries.push(RawGridTrackEntry::Single(sz));
            continue;
        }

        break;
    }

    if entries.is_empty() {
        return Err(CssParseError);
    }
    Ok(entries)
}

/// Parses CSS `grid-auto-columns` / `grid-auto-rows`.
///
/// # Errors
/// Returns [`CssParseError`] if no valid track sizing function is parsed.
pub fn parse_grid_auto_tracks(
    input: &mut Parser<'_, '_>,
) -> Result<Vec<RawGridTrackSize>, CssParseError> {
    let mut tracks = Vec::new();
    while let Ok(sz) = input.try_parse(parse_grid_track_size) {
        tracks.push(sz);
    }
    if tracks.is_empty() {
        return Err(CssParseError);
    }
    Ok(tracks)
}

/// Parses a single grid line placement (`auto`, `<integer>`, or `span <integer>`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized syntax.
pub fn parse_grid_line_placement(
    input: &mut Parser<'_, '_>,
) -> Result<GridLinePlacement, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(GridLinePlacement::Auto);
    }
    if input.try_parse(|p| p.expect_ident_matching("span")).is_ok() {
        let n = input.try_parse(Parser::expect_integer).unwrap_or(1);
        if n < 1 {
            return Err(CssParseError);
        }
        return Ok(GridLinePlacement::Span(
            u16::try_from(n).unwrap_or(1_000).clamp(1, 1_000),
        ));
    }
    let line = input.expect_integer().map_err(|_| CssParseError)?;
    if line == 0 {
        return Err(CssParseError);
    }
    let clamped = i16::try_from(line)
        .unwrap_or(if line > 0 { 1_000 } else { -1_000 })
        .clamp(-1_000, 1_000);
    Ok(GridLinePlacement::Line(clamped))
}

/// Parses CSS `grid-column` / `grid-row` shorthand (`<start>` or `<start> / <end>`).
///
/// # Errors
/// Returns [`CssParseError`] on invalid placements.
pub fn parse_grid_line_shorthand(
    input: &mut Parser<'_, '_>,
) -> Result<(GridLinePlacement, GridLinePlacement), CssParseError> {
    let start = parse_grid_line_placement(input)?;
    let end = if input.try_parse(|p| p.expect_delim('/')).is_ok() {
        parse_grid_line_placement(input)?
    } else {
        GridLinePlacement::Auto
    };
    Ok((start, end))
}

/// Parses CSS `object-fit` (`fill`, `contain`, `cover`, `none`, `scale-down`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_object_fit(input: &mut Parser<'_, '_>) -> Result<ObjectFit, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("fill") {
        Ok(ObjectFit::Fill)
    } else if ident.eq_ignore_ascii_case("contain") {
        Ok(ObjectFit::Contain)
    } else if ident.eq_ignore_ascii_case("cover") {
        Ok(ObjectFit::Cover)
    } else if ident.eq_ignore_ascii_case("none") {
        Ok(ObjectFit::None)
    } else if ident.eq_ignore_ascii_case("scale-down") {
        Ok(ObjectFit::ScaleDown)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `page` property (`auto` or a named page `<custom-ident>`).
///
/// # Errors
/// Returns [`CssParseError`] if not an identifier.
pub fn parse_page_property(input: &mut Parser<'_, '_>) -> Result<Option<String>, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("auto") {
        Ok(None)
    } else {
        Ok(Some(ident.to_string()))
    }
}

/// Parses CSS `position` property (`static`, `relative`, `absolute`, `fixed`, `sticky`, or GCPM `running(<ident>)`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized syntax.
pub fn parse_position(input: &mut Parser<'_, '_>) -> Result<Position, CssParseError> {
    if let Ok(name) = input.try_parse(|p| {
        p.expect_function_matching("running")
            .map_err(|_| CssParseError)?;
        p.parse_nested_block(|args| {
            let ident = args.expect_ident_cloned()?;
            let owned = ident.to_string();
            args.skip_whitespace();
            if !args.is_exhausted() {
                return Err(args.new_custom_error(()));
            }
            Ok(owned)
        })
        .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
    }) {
        return Ok(Position::Running(name));
    }

    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("static") {
        Ok(Position::Static)
    } else if ident.eq_ignore_ascii_case("relative") || ident.eq_ignore_ascii_case("sticky") {
        Ok(Position::Relative)
    } else if ident.eq_ignore_ascii_case("absolute") {
        Ok(Position::Absolute)
    } else if ident.eq_ignore_ascii_case("fixed") {
        Ok(Position::Fixed)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `z-index` (`auto` or signed integer).
///
/// # Errors
/// Returns [`CssParseError`] on invalid values.
pub fn parse_z_index(input: &mut Parser<'_, '_>) -> Result<ZIndex, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
        return Ok(ZIndex::Auto);
    }
    input
        .expect_integer()
        .map(ZIndex::Integer)
        .map_err(|_| CssParseError)
}

/// Parses CSS `float` (`none`, `left`, `right`, `footnote`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_float_mode(input: &mut Parser<'_, '_>) -> Result<FloatMode, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("none") {
        Ok(FloatMode::None)
    } else if ident.eq_ignore_ascii_case("left") || ident.eq_ignore_ascii_case("inline-start") {
        Ok(FloatMode::Left)
    } else if ident.eq_ignore_ascii_case("right") || ident.eq_ignore_ascii_case("inline-end") {
        Ok(FloatMode::Right)
    } else if ident.eq_ignore_ascii_case("footnote") {
        Ok(FloatMode::Footnote)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `clear` (`none`, `left`, `right`, `both`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_clear_mode(input: &mut Parser<'_, '_>) -> Result<ClearMode, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("none") {
        Ok(ClearMode::None)
    } else if ident.eq_ignore_ascii_case("left") || ident.eq_ignore_ascii_case("inline-start") {
        Ok(ClearMode::Left)
    } else if ident.eq_ignore_ascii_case("right") || ident.eq_ignore_ascii_case("inline-end") {
        Ok(ClearMode::Right)
    } else if ident.eq_ignore_ascii_case("both") {
        Ok(ClearMode::Both)
    } else {
        Err(CssParseError)
    }
}

fn parse_target_ref(input: &mut Parser<'_, '_>) -> Result<TargetRef, CssParseError> {
    input.skip_whitespace();
    let token = input.next().map_err(|_| CssParseError)?.clone();
    match token {
        Token::QuotedString(s) | Token::UnquotedUrl(s) => Ok(TargetRef::Url(s.to_string())),
        Token::Function(name) if name.eq_ignore_ascii_case("attr") => input
            .parse_nested_block(|args| {
                let attr_name = args.expect_ident_cloned()?.to_string();
                // Optional CSS Values 4 type (`attr(href url)`): skip trailing ident if present.
                let _ = args.try_parse(Parser::expect_ident_cloned);
                args.skip_whitespace();
                if !args.is_exhausted() {
                    return Err(args.new_custom_error(()));
                }
                Ok(TargetRef::Attr(attr_name))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError),
        Token::Function(name) if name.eq_ignore_ascii_case("url") => input
            .parse_nested_block(|args| {
                args.skip_whitespace();
                let s = args.expect_string_cloned()?.to_string();
                args.skip_whitespace();
                if !args.is_exhausted() {
                    return Err(args.new_custom_error(()));
                }
                Ok(TargetRef::Url(s))
            })
            .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError),
        _ => Err(CssParseError),
    }
}

fn parse_counter_style(ident: &str) -> Option<CounterStyle> {
    if ident.eq_ignore_ascii_case("decimal") {
        Some(CounterStyle::Decimal)
    } else if ident.eq_ignore_ascii_case("decimal-leading-zero") {
        Some(CounterStyle::DecimalLeadingZero)
    } else if ident.eq_ignore_ascii_case("lower-roman") {
        Some(CounterStyle::LowerRoman)
    } else if ident.eq_ignore_ascii_case("upper-roman") {
        Some(CounterStyle::UpperRoman)
    } else if ident.eq_ignore_ascii_case("lower-alpha") || ident.eq_ignore_ascii_case("lower-latin")
    {
        Some(CounterStyle::LowerAlpha)
    } else if ident.eq_ignore_ascii_case("upper-alpha") || ident.eq_ignore_ascii_case("upper-latin")
    {
        Some(CounterStyle::UpperAlpha)
    } else {
        None
    }
}

fn parse_string_policy(ident: &str) -> Option<StringPolicy> {
    if ident.eq_ignore_ascii_case("first") {
        Some(StringPolicy::First)
    } else if ident.eq_ignore_ascii_case("start") {
        Some(StringPolicy::Start)
    } else if ident.eq_ignore_ascii_case("last") {
        Some(StringPolicy::Last)
    } else if ident.eq_ignore_ascii_case("first-except") {
        Some(StringPolicy::FirstExcept)
    } else {
        None
    }
}

#[allow(clippy::too_many_lines)]
fn parse_single_content_item(input: &mut Parser<'_, '_>) -> Result<ContentItem, CssParseError> {
    input.skip_whitespace();
    let token = input.next().map_err(|_| CssParseError)?.clone();
    match token {
        Token::QuotedString(s) => Ok(ContentItem::Literal(s.to_string())),
        Token::Function(fn_name) => {
            if fn_name.eq_ignore_ascii_case("counter") {
                input
                    .parse_nested_block(|args| {
                        let name = args.expect_ident_cloned()?.to_string();
                        let style = if args.try_parse(Parser::expect_comma).is_ok() {
                            let s = args.expect_ident_cloned()?;
                            parse_counter_style(&s).ok_or_else(|| args.new_custom_error(()))?
                        } else {
                            CounterStyle::Decimal
                        };
                        args.skip_whitespace();
                        if !args.is_exhausted() {
                            return Err(args.new_custom_error(()));
                        }
                        Ok(ContentItem::Counter { name, style })
                    })
                    .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            } else if fn_name.eq_ignore_ascii_case("string") {
                input
                    .parse_nested_block(|args| {
                        let name = args.expect_ident_cloned()?.to_string();
                        let policy = if args.try_parse(Parser::expect_comma).is_ok() {
                            let p = args.expect_ident_cloned()?;
                            parse_string_policy(&p).ok_or_else(|| args.new_custom_error(()))?
                        } else {
                            StringPolicy::First
                        };
                        args.skip_whitespace();
                        if !args.is_exhausted() {
                            return Err(args.new_custom_error(()));
                        }
                        Ok(ContentItem::StringRef { name, policy })
                    })
                    .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            } else if fn_name.eq_ignore_ascii_case("element") {
                input
                    .parse_nested_block(|args| {
                        let name = args.expect_ident_cloned()?.to_string();
                        let policy = if args.try_parse(Parser::expect_comma).is_ok() {
                            let p = args.expect_ident_cloned()?;
                            parse_string_policy(&p).ok_or_else(|| args.new_custom_error(()))?
                        } else {
                            StringPolicy::First
                        };
                        args.skip_whitespace();
                        if !args.is_exhausted() {
                            return Err(args.new_custom_error(()));
                        }
                        Ok(ContentItem::ElementRef { name, policy })
                    })
                    .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            } else if fn_name.eq_ignore_ascii_case("attr") {
                input
                    .parse_nested_block(|args| {
                        let attr_name = args.expect_ident_cloned()?.to_string();
                        args.skip_whitespace();
                        if !args.is_exhausted() {
                            return Err(args.new_custom_error(()));
                        }
                        Ok(ContentItem::Attr(attr_name))
                    })
                    .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            } else if fn_name.eq_ignore_ascii_case("content") {
                input
                    .parse_nested_block(|args| {
                        args.skip_whitespace();
                        if args.is_exhausted() {
                            return Ok(ContentItem::ContentText);
                        }
                        let kw = args.expect_ident_cloned()?;
                        let item = if kw.eq_ignore_ascii_case("text") {
                            ContentItem::ContentText
                        } else if kw.eq_ignore_ascii_case("first-letter") {
                            ContentItem::ContentFirstLetter
                        } else {
                            return Err(args.new_custom_error(()));
                        };
                        args.skip_whitespace();
                        if !args.is_exhausted() {
                            return Err(args.new_custom_error(()));
                        }
                        Ok(item)
                    })
                    .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            } else if fn_name.eq_ignore_ascii_case("target-counter") {
                input
                    .parse_nested_block(|args| {
                        let target =
                            parse_target_ref(args).map_err(|_| args.new_custom_error(()))?;
                        args.expect_comma()?;
                        let counter = args.expect_ident_cloned()?.to_string();
                        let style = if args.try_parse(Parser::expect_comma).is_ok() {
                            let s = args.expect_ident_cloned()?;
                            parse_counter_style(&s).ok_or_else(|| args.new_custom_error(()))?
                        } else {
                            CounterStyle::Decimal
                        };
                        args.skip_whitespace();
                        if !args.is_exhausted() {
                            return Err(args.new_custom_error(()));
                        }
                        Ok(ContentItem::TargetCounter {
                            target,
                            counter,
                            style,
                        })
                    })
                    .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            } else if fn_name.eq_ignore_ascii_case("target-counters") {
                input
                    .parse_nested_block(|args| {
                        let target =
                            parse_target_ref(args).map_err(|_| args.new_custom_error(()))?;
                        args.expect_comma()?;
                        let counter = args.expect_ident_cloned()?.to_string();
                        args.expect_comma()?;
                        let _sep = args.expect_string_cloned()?;
                        let style = if args.try_parse(Parser::expect_comma).is_ok() {
                            let s = args.expect_ident_cloned()?;
                            parse_counter_style(&s).ok_or_else(|| args.new_custom_error(()))?
                        } else {
                            CounterStyle::Decimal
                        };
                        args.skip_whitespace();
                        if !args.is_exhausted() {
                            return Err(args.new_custom_error(()));
                        }
                        Ok(ContentItem::TargetCounter {
                            target,
                            counter,
                            style,
                        })
                    })
                    .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            } else if fn_name.eq_ignore_ascii_case("target-text") {
                input
                    .parse_nested_block(|args| {
                        let target =
                            parse_target_ref(args).map_err(|_| args.new_custom_error(()))?;
                        // Optional content keyword (`content`, `before`, `after`, `first-letter`) ignored gracefully.
                        if args.try_parse(Parser::expect_comma).is_ok() {
                            let _ = args.expect_ident_cloned()?;
                        }
                        args.skip_whitespace();
                        if !args.is_exhausted() {
                            return Err(args.new_custom_error(()));
                        }
                        Ok(ContentItem::TargetText { target })
                    })
                    .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            } else if fn_name.eq_ignore_ascii_case("leader") {
                input
                    .parse_nested_block(|args| {
                        args.skip_whitespace();
                        let pattern = match args.next()? {
                            Token::QuotedString(s) => LeaderPattern::String(s.to_string()),
                            Token::Ident(kw) if kw.eq_ignore_ascii_case("dotted") => {
                                LeaderPattern::Dotted
                            }
                            Token::Ident(kw) if kw.eq_ignore_ascii_case("solid") => {
                                LeaderPattern::Solid
                            }
                            Token::Ident(kw) if kw.eq_ignore_ascii_case("space") => {
                                LeaderPattern::Space
                            }
                            _ => return Err(args.new_custom_error(())),
                        };
                        args.skip_whitespace();
                        if !args.is_exhausted() {
                            return Err(args.new_custom_error(()));
                        }
                        Ok(ContentItem::Leader(pattern))
                    })
                    .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)
            } else {
                Err(CssParseError)
            }
        }
        _ => Err(CssParseError),
    }
}

/// Parses a non-empty sequence of CSS content items (strings, `counter()`, `string()`, `element()`, `attr()`, `content()`).
///
/// # Errors
/// Returns [`CssParseError`] if no valid content items are parsed.
pub fn parse_content_items(input: &mut Parser<'_, '_>) -> Result<Vec<ContentItem>, CssParseError> {
    let mut items = Vec::new();
    while let Ok(item) = input.try_parse(parse_single_content_item) {
        items.push(item);
    }
    if items.is_empty() {
        return Err(CssParseError);
    }
    Ok(items)
}

/// Parses CSS `content` property (`normal`, `none`, or `<content-item>+`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized syntax.
pub fn parse_content_value(input: &mut Parser<'_, '_>) -> Result<ContentValue, CssParseError> {
    if input
        .try_parse(|p| p.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok(ContentValue::Normal);
    }
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(ContentValue::None);
    }
    parse_content_items(input).map(ContentValue::Items)
}

/// Parses CSS GCPM `string-set` property (`none` or comma-separated `<ident> <content-item>+`).
///
/// # Errors
/// Returns [`CssParseError`] on invalid syntax.
pub fn parse_string_set(input: &mut Parser<'_, '_>) -> Result<Vec<StringSetEntry>, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    loop {
        let name = input.expect_ident().map_err(|_| CssParseError)?.to_string();
        let items = parse_content_items(input)?;
        entries.push(StringSetEntry { name, items });
        if input.try_parse(Parser::expect_comma).is_err() {
            break;
        }
    }
    if entries.is_empty() {
        return Err(CssParseError);
    }
    Ok(entries)
}

/// Parses CSS GCPM `bookmark-level` (`none` or positive integer `1..=255`).
///
/// # Errors
/// Returns [`CssParseError`] on invalid syntax.
pub fn parse_bookmark_level(input: &mut Parser<'_, '_>) -> Result<BookmarkLevel, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(BookmarkLevel::None);
    }
    let level = input.expect_integer().map_err(|_| CssParseError)?;
    if level < 1 {
        return Err(CssParseError);
    }
    Ok(BookmarkLevel::Level(u8::try_from(level).unwrap_or(u8::MAX)))
}

/// Parses CSS GCPM `bookmark-label` (`none` or `<content-item>+`).
///
/// # Errors
/// Returns [`CssParseError`] on invalid syntax.
pub fn parse_bookmark_label(
    input: &mut Parser<'_, '_>,
) -> Result<Option<Vec<ContentItem>>, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(Some(Vec::new()));
    }
    parse_content_items(input).map(Some)
}

/// Parses CSS GCPM `bookmark-state` (`open` or `closed`).
///
/// # Errors
/// Returns [`CssParseError`] on unrecognized keywords.
pub fn parse_bookmark_state(input: &mut Parser<'_, '_>) -> Result<BookmarkState, CssParseError> {
    let ident = input.expect_ident().map_err(|_| CssParseError)?;
    if ident.eq_ignore_ascii_case("open") {
        Ok(BookmarkState::Open)
    } else if ident.eq_ignore_ascii_case("closed") {
        Ok(BookmarkState::Closed)
    } else {
        Err(CssParseError)
    }
}

/// Parses CSS `counter-reset` / `counter-increment` (`none` or `(<ident> [<integer>])+`).
///
/// # Errors
/// Returns [`CssParseError`] on invalid syntax.
pub fn parse_counter_ops(
    input: &mut Parser<'_, '_>,
    default_value: i32,
) -> Result<Vec<(String, i32)>, CssParseError> {
    if input.try_parse(|p| p.expect_ident_matching("none")).is_ok() {
        return Ok(Vec::new());
    }
    let mut ops = Vec::new();
    while let Ok(name) = input.try_parse(|p| p.expect_ident().map(ToString::to_string)) {
        let val = input
            .try_parse(Parser::expect_integer)
            .unwrap_or(default_value);
        ops.push((name, val));
    }
    if ops.is_empty() {
        return Err(CssParseError);
    }
    Ok(ops)
}
