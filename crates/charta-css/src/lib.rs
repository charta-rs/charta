//! CSS Paged Media values, stylesheet parsing, `@page` rules, selector matching,
//! and style cascading for Charta.
//!
//! All internal layout coordinates use **PDF points** (`1 pt = 1/72 inch`).
//! CSS pixels follow the W3C standard ratio (`96 px = 72 pt`, so `1 px = 0.75 pt`).

pub mod calc;
pub mod cascade;
mod color4;
pub mod modern;
pub mod parser;
pub mod selector;
pub mod values;
mod vars;
pub mod visual;

use std::sync::{Arc, OnceLock};

fn default_font_family() -> Arc<[String]> {
    static DEFAULT: OnceLock<Arc<[String]>> = OnceLock::new();
    Arc::clone(DEFAULT.get_or_init(|| Arc::from([String::from("sans-serif")])))
}

pub use calc::CalcExpr;
pub use cascade::{MarginBoxStyle, ResolvedPageStyle, StyleTree, resolve_styles};
pub use modern::{
    BorderCmykColors, BoxDecorationBreak, ClipCornerRadii, ClipFillRule, ClipPath, CmykColor,
    ColorSpec, ColumnCount, ColumnFill, ColumnSpan, ColumnWidth, FontFeatureSetting,
    FontVariantNumeric, FontVariationSetting, Hyphens, MixBlendMode, NumericFigure,
    NumericFraction, NumericSpacing, PageBleed, PageMarks, RawClipPath, RawColumnWidth,
    RawColumnsShorthand, RawPageBleed, RawShapeRadius, RawTextShadow, ShapeRadius, TextOverflow,
    TextShadow,
};
pub use parser::{
    Declaration, FontFaceRule, FontFaceSrc, MarginBoxRule, PagePseudo, PageRule, PageSelector,
    Property, StyleRule, Stylesheet, parse_inline_declarations, parse_stylesheet,
};
pub use selector::{
    Combinator, CompoundSelector, PseudoElement, Selector, Specificity, parse_selector_list,
};
pub use values::{
    BorderRadiusLengths, BoxLengths, ColorValue, FlexShorthand, FontSizeValue, GapLengths, Length,
    LineHeightValue, MarginBoxLengths, MarginLength, RawGridTrackBreadth, RawGridTrackEntry,
    RawGridTrackSize, SizeLength,
};
pub use visual::{
    BackgroundImage, BackgroundPosition, BackgroundRepeat, BackgroundSize, BoxShadow,
    GradientDirection, GradientStop, HorizontalSide, LengthOrPercent, ListStyleImage,
    ListStylePosition, ListStyleShorthand, ListStyleType, Overflow, OverflowWrap, RadialShape,
    RadialSize, RawBackgroundImage, RawBackgroundPosition, RawBackgroundShorthand,
    RawBackgroundSize, RawBoxShadow, RawGradientStop, RawRadialSize, RawTextDecoration,
    RawTextDecorationThickness, RawTransformOp, RawTransformOrigin, TextDecoration,
    TextDecorationLine, TextDecorationStyle, TextDecorationThickness, TextIndent, TransformOp,
    TransformOrigin, VerticalSide, Visibility, WhiteSpace, WordBreak, compute_transform_matrix,
    is_identity_affine, mul_affine,
};

/// Error returned when a CSS selector or value token stream cannot be parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CssParseError;

/// A length resolved to PDF points (`1 pt = 1/72 inch`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default)]
pub struct Pt(pub f32);

impl Pt {
    pub const ZERO: Self = Self(0.0);

    #[must_use]
    pub const fn from_px(px: f32) -> Self {
        Self(px * 0.75)
    }

    #[must_use]
    pub const fn from_mm(mm: f32) -> Self {
        Self(mm * (72.0 / 25.4))
    }

    #[must_use]
    pub const fn from_cm(cm: f32) -> Self {
        Self(cm * (72.0 / 2.54))
    }

    #[must_use]
    pub const fn from_in(inches: f32) -> Self {
        Self(inches * 72.0)
    }

    #[must_use]
    pub const fn raw(self) -> f32 {
        self.0
    }
}

/// RGBA color in sRGB space (`0..=255` per channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const BLACK: Self = Self::rgb(0, 0, 0);
    pub const WHITE: Self = Self::rgb(255, 255, 255);
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);

    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    #[must_use]
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

/// Four-sided box measurements (margins, padding, border widths).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Edges {
    pub top: Pt,
    pub right: Pt,
    pub bottom: Pt,
    pub left: Pt,
}

impl Edges {
    #[must_use]
    pub const fn uniform(value: Pt) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

    #[must_use]
    pub const fn horizontal(self) -> Pt {
        Pt(self.left.0 + self.right.0)
    }

    #[must_use]
    pub const fn vertical(self) -> Pt {
        Pt(self.top.0 + self.bottom.0)
    }
}

/// CSS `display` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Display {
    #[default]
    Block,
    Inline,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Table,
    TableHeaderGroup,
    TableFooterGroup,
    TableRowGroup,
    TableRow,
    TableCell,
    TableColumn,
    TableColumnGroup,
    TableCaption,
    ListItem,
    None,
}

/// CSS `box-sizing` model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoxSizing {
    #[default]
    ContentBox,
    BorderBox,
}

/// Four-corner border radius values (top-left, top-right, bottom-right, bottom-left).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CornerRadii {
    pub top_left: Pt,
    pub top_right: Pt,
    pub bottom_right: Pt,
    pub bottom_left: Pt,
}

impl CornerRadii {
    #[must_use]
    pub const fn uniform(radius: Pt) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    #[must_use]
    pub fn is_zero(self) -> bool {
        self.top_left.raw() <= 0.0
            && self.top_right.raw() <= 0.0
            && self.bottom_right.raw() <= 0.0
            && self.bottom_left.raw() <= 0.0
    }
}

/// CSS `flex-direction` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexDirection {
    #[default]
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

/// CSS `flex-wrap` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlexWrap {
    #[default]
    NoWrap,
    Wrap,
    WrapReverse,
}

/// CSS `justify-content` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JustifyContent {
    #[default]
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
    Stretch,
}

/// CSS `align-items` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlignItems {
    #[default]
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
}

/// CSS `align-self` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlignSelf {
    #[default]
    Auto,
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
}

/// CSS `align-content` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlignContent {
    #[default]
    Stretch,
    FlexStart,
    FlexEnd,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// CSS `justify-items` property (Grid).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JustifyItems {
    #[default]
    Stretch,
    Start,
    End,
    Center,
}

/// CSS `justify-self` property (Grid).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JustifySelf {
    #[default]
    Auto,
    Start,
    End,
    Center,
    Stretch,
}

/// CSS `grid-auto-flow` property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GridAutoFlow {
    #[default]
    Row,
    Column,
    RowDense,
    ColumnDense,
}

/// Resolved breadth of a single CSS Grid track (`auto`, `min-content`, `max-content`, length, `%`, `fr`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridTrackBreadth {
    Auto,
    MinContent,
    MaxContent,
    Length(Pt),
    Percent(f32),
    Fr(f32),
}

/// Resolved CSS Grid track sizing function (single breadth or `minmax(min, max)`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridTrackSize {
    Single(GridTrackBreadth),
    MinMax(GridTrackBreadth, GridTrackBreadth),
}

/// CSS Grid `repeat(...)` repetition count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridRepeatCount {
    Count(u16),
    AutoFill,
    AutoFit,
}

/// One entry in a resolved `grid-template-columns` / `grid-template-rows` list.
#[derive(Debug, Clone, PartialEq)]
pub enum GridTrackEntry {
    Single(GridTrackSize),
    Repeat(GridRepeatCount, Vec<GridTrackSize>),
}

/// CSS `grid-column-start` / `grid-column-end` / `grid-row-start` / `grid-row-end` placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GridLinePlacement {
    #[default]
    Auto,
    Line(i16),
    Span(u16),
}

/// CSS `object-fit` property for replaced elements (`<img>`, `<svg>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ObjectFit {
    #[default]
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

/// CSS `border-collapse` model for tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BorderCollapse {
    #[default]
    Separate,
    Collapse,
}

/// CSS `table-layout` sizing algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TableLayout {
    #[default]
    Auto,
    Fixed,
}

/// CSS `vertical-align` keyword (table cells, margin boxes, and inline super/sub).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerticalAlign {
    Top,
    Middle,
    Bottom,
    #[default]
    Baseline,
    Super,
    Sub,
}

/// CSS `caption-side` placement for table `<caption>` elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptionSide {
    #[default]
    Top,
    Bottom,
}

/// CSS `text-transform` keyword.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextTransform {
    #[default]
    None,
    Uppercase,
    Lowercase,
    Capitalize,
}

/// Resolved CSS math size expression (with `em`/`rem` already folded to points;
/// only percentage references remain for layout-time evaluation).
#[derive(Debug, Clone, PartialEq)]
pub enum CalcSize {
    Linear {
        percent: f32,
        length: Pt,
    },
    Min(Vec<Self>),
    Max(Vec<Self>),
    Clamp {
        min: Box<Self>,
        val: Box<Self>,
        max: Box<Self>,
    },
}

impl CalcSize {
    /// Evaluates this size expression against the containing `reference` dimension.
    #[must_use]
    pub fn evaluate(&self, reference: Pt) -> Pt {
        match self {
            Self::Linear { percent, length } => {
                let v = (*percent / 100.0) * reference.raw() + length.raw();
                Pt(if v.is_finite() { v } else { 0.0 })
            }
            Self::Min(items) => {
                let v = items
                    .iter()
                    .map(|i| i.evaluate(reference).raw())
                    .fold(f32::INFINITY, f32::min);
                Pt(if v.is_finite() { v } else { 0.0 })
            }
            Self::Max(items) => {
                let v = items
                    .iter()
                    .map(|i| i.evaluate(reference).raw())
                    .fold(f32::NEG_INFINITY, f32::max);
                Pt(if v.is_finite() { v } else { 0.0 })
            }
            Self::Clamp { min, val, max } => {
                let lo = min.evaluate(reference).raw();
                let v = val.evaluate(reference).raw();
                let hi = max.evaluate(reference).raw();
                let res = v.min(hi).max(lo);
                Pt(if res.is_finite() { res } else { 0.0 })
            }
        }
    }

    /// Returns `true` if this expression does not depend on percentage `reference`.
    #[must_use]
    pub fn is_percent_free(&self) -> bool {
        match self {
            Self::Linear { percent, .. } => *percent == 0.0,
            Self::Min(items) | Self::Max(items) => items.iter().all(Self::is_percent_free),
            Self::Clamp { min, val, max } => {
                min.is_percent_free() && val.is_percent_free() && max.is_percent_free()
            }
        }
    }
}

/// Resolved CSS dimension (`auto`, absolute/em length in points, percentage, or `calc()`/`min()`/`max()`/`clamp()`).
#[derive(Debug, Clone, PartialEq, Default)]
pub enum SizeValue {
    #[default]
    Auto,
    Length(Pt),
    Percent(f32),
    Calc(Arc<CalcSize>),
}

impl SizeValue {
    /// Resolves this dimension against `reference` width, returning `None` for `auto`.
    #[must_use]
    pub fn resolve(&self, reference: Pt) -> Option<Pt> {
        match self {
            Self::Auto => None,
            Self::Length(pt) => Some(Pt(pt.raw().max(0.0))),
            Self::Percent(pct) => Some(Pt(((pct / 100.0) * reference.raw()).max(0.0))),
            Self::Calc(expr) => Some(Pt(expr.evaluate(reference).raw().max(0.0))),
        }
    }
}

/// Resolved CSS positioning inset (`top`/`right`/`bottom`/`left`): preserves negative lengths and percentages.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum InsetValue {
    #[default]
    Auto,
    Length(Pt),
    Percent(f32),
    Calc(Arc<CalcSize>),
}

impl InsetValue {
    /// Resolves this inset against `reference` containing-block dimension, returning `None` for `auto`.
    #[must_use]
    pub fn resolve(&self, reference: Pt) -> Option<Pt> {
        match self {
            Self::Auto => None,
            Self::Length(pt) => Some(*pt),
            Self::Percent(pct) => Some(Pt((pct / 100.0) * reference.raw())),
            Self::Calc(expr) => Some(expr.evaluate(reference)),
        }
    }

    /// Returns `true` if this inset is `auto`.
    #[must_use]
    pub const fn is_auto(&self) -> bool {
        matches!(self, Self::Auto)
    }
}

/// CSS `z-index` property (`auto` or signed integer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ZIndex {
    #[default]
    Auto,
    Integer(i32),
}

/// CSS `float` property (including CSS GCPM `float: footnote`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FloatMode {
    #[default]
    None,
    Left,
    Right,
    Footnote,
}

/// CSS `clear` property (`none`, `left`, `right`, `both`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClearMode {
    #[default]
    None,
    Left,
    Right,
    Both,
}

/// CSS `font-style` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
    Oblique,
}

/// CSS `direction` writing/inline directionality.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
}

/// CSS `unicode-bidi` algorithm override/isolation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnicodeBidi {
    #[default]
    Normal,
    Embed,
    Isolate,
    BidiOverride,
    IsolateOverride,
    Plaintext,
}

/// CSS `text-align` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Start,
    End,
    Left,
    Right,
    Center,
    Justify,
}

/// CSS `border-*-style` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BorderStyle {
    #[default]
    None,
    Hidden,
    Solid,
    Dashed,
    Dotted,
    Double,
}

/// Resolved border properties for one box edge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BorderSide {
    pub width: Pt,
    pub style: BorderStyle,
    pub color: Color,
}

impl Default for BorderSide {
    fn default() -> Self {
        Self {
            width: Pt::ZERO,
            style: BorderStyle::None,
            color: Color::BLACK,
        }
    }
}

impl BorderSide {
    /// Returns the effective border width (`0pt` when style is [`BorderStyle::None`] or [`BorderStyle::Hidden`]).
    #[must_use]
    pub const fn effective_width(self) -> Pt {
        match self.style {
            BorderStyle::None | BorderStyle::Hidden => Pt::ZERO,
            BorderStyle::Solid
            | BorderStyle::Dashed
            | BorderStyle::Dotted
            | BorderStyle::Double => self.width,
        }
    }
}

/// Resolved four-sided border properties.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Borders {
    pub top: BorderSide,
    pub right: BorderSide,
    pub bottom: BorderSide,
    pub left: BorderSide,
}

impl Borders {
    /// Returns the effective border widths for all four sides.
    #[must_use]
    pub const fn widths(self) -> Edges {
        Edges {
            top: self.top.effective_width(),
            right: self.right.effective_width(),
            bottom: self.bottom.effective_width(),
            left: self.left.effective_width(),
        }
    }
}

/// CSS Fragmentation `break-before` / `break-after` / `break-inside` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BreakRule {
    #[default]
    Auto,
    Always,
    Avoid,
    /// Force a break to the next left (even / verso) page.
    Left,
    /// Force a break to the next right (odd / recto) page.
    Right,
}

impl BreakRule {
    /// Returns `true` if this rule forces a page break (`always`, `left`, or `right`).
    #[must_use]
    pub const fn is_forced(self) -> bool {
        matches!(self, Self::Always | Self::Left | Self::Right)
    }
}

/// All 16 W3C CSS Paged Media Level 3 `@page` margin box types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarginBoxKind {
    TopLeftCorner,
    TopLeft,
    TopCenter,
    TopRight,
    TopRightCorner,
    RightTop,
    RightMiddle,
    RightBottom,
    BottomRightCorner,
    BottomRight,
    BottomCenter,
    BottomLeft,
    BottomLeftCorner,
    LeftBottom,
    LeftMiddle,
    LeftTop,
}

impl MarginBoxKind {
    /// All 16 margin boxes in clockwise W3C spec order starting from `@top-left-corner`.
    pub const ALL: [Self; 16] = [
        Self::TopLeftCorner,
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::TopRightCorner,
        Self::RightTop,
        Self::RightMiddle,
        Self::RightBottom,
        Self::BottomRightCorner,
        Self::BottomRight,
        Self::BottomCenter,
        Self::BottomLeft,
        Self::BottomLeftCorner,
        Self::LeftBottom,
        Self::LeftMiddle,
        Self::LeftTop,
    ];

    /// Parses a CSS margin at-rule name (without leading `@`, case-insensitive).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "top-left-corner" => Some(Self::TopLeftCorner),
            "top-left" => Some(Self::TopLeft),
            "top-center" => Some(Self::TopCenter),
            "top-right" => Some(Self::TopRight),
            "top-right-corner" => Some(Self::TopRightCorner),
            "right-top" => Some(Self::RightTop),
            "right-middle" => Some(Self::RightMiddle),
            "right-bottom" => Some(Self::RightBottom),
            "bottom-right-corner" => Some(Self::BottomRightCorner),
            "bottom-right" => Some(Self::BottomRight),
            "bottom-center" => Some(Self::BottomCenter),
            "bottom-left" => Some(Self::BottomLeft),
            "bottom-left-corner" => Some(Self::BottomLeftCorner),
            "left-bottom" => Some(Self::LeftBottom),
            "left-middle" => Some(Self::LeftMiddle),
            "left-top" => Some(Self::LeftTop),
            _ => None,
        }
    }

    /// Default horizontal `text-align` per CSS Paged Media Level 3 §4.2 Table 1.
    #[must_use]
    pub const fn default_text_align(self) -> TextAlign {
        match self {
            Self::TopLeft | Self::BottomLeft | Self::TopRightCorner | Self::BottomRightCorner => {
                TextAlign::Left
            }
            Self::TopRight | Self::BottomRight | Self::TopLeftCorner | Self::BottomLeftCorner => {
                TextAlign::Right
            }
            Self::TopCenter
            | Self::BottomCenter
            | Self::LeftTop
            | Self::LeftMiddle
            | Self::LeftBottom
            | Self::RightTop
            | Self::RightMiddle
            | Self::RightBottom => TextAlign::Center,
        }
    }

    /// Default `vertical-align` per CSS Paged Media Level 3 §4.2 Table 1.
    #[must_use]
    pub const fn default_vertical_align(self) -> VerticalAlign {
        match self {
            Self::LeftTop | Self::RightTop => VerticalAlign::Top,
            Self::LeftBottom | Self::RightBottom => VerticalAlign::Bottom,
            _ => VerticalAlign::Middle,
        }
    }
}

/// CSS counter formatting style used in `counter(name, style)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CounterStyle {
    #[default]
    Decimal,
    DecimalLeadingZero,
    LowerRoman,
    UpperRoman,
    LowerAlpha,
    UpperAlpha,
}

impl CounterStyle {
    /// Formats a counter integer according to this CSS Counter Styles Level 3 style.
    #[must_use]
    pub fn format(self, value: i32) -> String {
        match self {
            Self::Decimal => value.to_string(),
            Self::DecimalLeadingZero => {
                if (0..10).contains(&value) {
                    format!("0{value}")
                } else {
                    value.to_string()
                }
            }
            Self::LowerRoman => format_roman(value, false),
            Self::UpperRoman => format_roman(value, true),
            Self::LowerAlpha => format_alpha(value, false),
            Self::UpperAlpha => format_alpha(value, true),
        }
    }
}

fn format_roman(value: i32, upper: bool) -> String {
    const TABLE: &[(i32, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    if !(1..=3999).contains(&value) {
        return value.to_string();
    }
    let mut rem = value;
    let mut out = String::new();
    for &(n, sym) in TABLE {
        while rem >= n {
            out.push_str(sym);
            rem -= n;
        }
    }
    if upper { out } else { out.to_ascii_lowercase() }
}

fn format_alpha(value: i32, upper: bool) -> String {
    if value <= 0 {
        return value.to_string();
    }
    let mut n = value as u32;
    let mut chars = Vec::new();
    let base = if upper { b'A' } else { b'a' };
    while n > 0 {
        n -= 1;
        chars.push((base + (n % 26) as u8) as char);
        n /= 26;
    }
    chars.into_iter().rev().collect()
}

/// CSS GCPM page-resolution policy for `string(name, policy)` and `element(name, policy)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StringPolicy {
    #[default]
    First,
    Start,
    Last,
    FirstExcept,
}

/// Target reference argument for CSS GCPM `target-counter()` / `target-text()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetRef {
    /// `attr(<name>)` reading the target URL/fragment from an HTML attribute (typically `href`).
    Attr(String),
    /// Literal URL or fragment string (e.g. `"#section-1"` or `url(#section-1)`).
    Url(String),
}

/// CSS GCPM `leader(<leader-type>)` fill pattern for Tables of Contents and indices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaderPattern {
    Dotted,
    Solid,
    Space,
    String(String),
}

/// One component inside a CSS `content`, `string-set`, or `bookmark-label` expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentItem {
    /// Literal quoted string.
    Literal(String),
    /// `counter(<name> [, <style>])` (e.g. `counter(page)`, `counter(pages)`, `counter(footnote)`).
    Counter { name: String, style: CounterStyle },
    /// `string(<name> [, <policy>])` reading a value assigned via `string-set`.
    StringRef { name: String, policy: StringPolicy },
    /// `element(<name> [, <policy>])` placing a `position: running(<name>)` element.
    ElementRef { name: String, policy: StringPolicy },
    /// `attr(<name>)` reading an HTML attribute from the owning element.
    Attr(String),
    /// `content()` or `content(text)` extracting the element's text content.
    ContentText,
    /// `content(first-letter)` extracting the first Unicode scalar of the element's text.
    ContentFirstLetter,
    /// `target-counter(<target>, <counter> [, <style>])` resolving a cross-reference counter (e.g. page number).
    TargetCounter {
        target: TargetRef,
        counter: String,
        style: CounterStyle,
    },
    /// `target-text(<target>)` extracting the text content of the targeted `#id` element.
    TargetText { target: TargetRef },
    /// `leader(<pattern>)` expanding across remaining line width to right-align trailing content.
    Leader(LeaderPattern),
}

/// CSS `content` property value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ContentValue {
    #[default]
    Normal,
    None,
    Items(Vec<ContentItem>),
}

/// One `<ident> <content-list>` assignment in `string-set`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringSetEntry {
    pub name: String,
    pub items: Vec<ContentItem>,
}

/// CSS `position` property (including CSS GCPM `running(<ident>)`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Position {
    #[default]
    Static,
    Relative,
    Absolute,
    Fixed,
    Running(String),
}

/// CSS GCPM `bookmark-level` property for PDF document outlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BookmarkLevel {
    #[default]
    None,
    Level(u8),
}

/// CSS GCPM `bookmark-state` property for PDF document outlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BookmarkState {
    #[default]
    Open,
    Closed,
}

/// Physical page dimensions from `@page { size: ... }`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageSize {
    pub width: Pt,
    pub height: Pt,
}

impl PageSize {
    /// ISO 216 A3 (`297mm x 420mm`).
    pub const A3: Self = Self {
        width: Pt::from_mm(297.0),
        height: Pt::from_mm(420.0),
    };

    /// ISO 216 A4 (`210mm x 297mm`).
    pub const A4: Self = Self {
        width: Pt::from_mm(210.0),
        height: Pt::from_mm(297.0),
    };

    /// ISO 216 A5 (`148mm x 210mm`).
    pub const A5: Self = Self {
        width: Pt::from_mm(148.0),
        height: Pt::from_mm(210.0),
    };

    /// US Letter (`8.5in x 11in`).
    pub const LETTER: Self = Self {
        width: Pt::from_in(8.5),
        height: Pt::from_in(11.0),
    };

    /// US Legal (`8.5in x 14in`).
    pub const LEGAL: Self = Self {
        width: Pt::from_in(8.5),
        height: Pt::from_in(14.0),
    };

    /// Returns a landscape orientation (width >= height) of this page size.
    #[must_use]
    pub const fn landscape(self) -> Self {
        if self.width.0 >= self.height.0 {
            self
        } else {
            Self {
                width: self.height,
                height: self.width,
            }
        }
    }

    /// Returns a portrait orientation (height >= width) of this page size.
    #[must_use]
    pub const fn portrait(self) -> Self {
        if self.height.0 >= self.width.0 {
            self
        } else {
            Self {
                width: self.height,
                height: self.width,
            }
        }
    }
}

/// Resolved `@page` rule properties.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageStyle {
    pub size: PageSize,
    pub margin: Edges,
}

impl Default for PageStyle {
    fn default() -> Self {
        Self {
            size: PageSize::A4,
            margin: Edges::uniform(Pt::from_mm(20.0)),
        }
    }
}

impl PageStyle {
    /// Printable content box width after subtracting left and right page margins.
    #[must_use]
    pub const fn content_width(self) -> Pt {
        Pt(self.size.width.0 - self.margin.horizontal().0)
    }

    /// Printable content box height after subtracting top and bottom page margins.
    #[must_use]
    pub const fn content_height(self) -> Pt {
        Pt(self.size.height.0 - self.margin.vertical().0)
    }
}

/// Resolved CSS properties for a single DOM node.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
pub struct ComputedStyle {
    pub display: Display,
    pub box_sizing: BoxSizing,
    pub width: SizeValue,
    pub height: SizeValue,
    pub min_width: SizeValue,
    pub max_width: SizeValue,
    pub min_height: SizeValue,
    pub max_height: SizeValue,
    pub aspect_ratio: Option<f32>,
    pub color: Color,
    pub background_color: Color,
    pub background_images: Vec<BackgroundImage>,
    pub background_size: BackgroundSize,
    pub background_position: BackgroundPosition,
    pub background_repeat: BackgroundRepeat,
    pub box_shadows: Vec<BoxShadow>,
    pub opacity: f32,
    pub visibility: Visibility,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub transform: Vec<TransformOp>,
    pub transform_origin: TransformOrigin,
    pub font_family: Arc<[String]>,
    pub font_size: Pt,
    pub font_weight: u16,
    pub font_style: FontStyle,
    pub line_height: f32,
    pub letter_spacing: Pt,
    pub direction: Direction,
    pub unicode_bidi: UnicodeBidi,
    pub dir_auto: bool,
    pub lang: Option<Arc<str>>,
    pub text_align: TextAlign,
    pub text_transform: TextTransform,
    pub text_decoration: TextDecoration,
    pub white_space: WhiteSpace,
    pub overflow_wrap: OverflowWrap,
    pub word_break: WordBreak,
    pub text_indent: TextIndent,
    pub list_style_type: ListStyleType,
    pub list_style_position: ListStylePosition,
    pub list_style_image: ListStyleImage,
    pub vertical_align: VerticalAlign,
    pub margin: Edges,
    pub margin_top_auto: bool,
    pub margin_right_auto: bool,
    pub margin_bottom_auto: bool,
    pub margin_left_auto: bool,
    pub padding: Edges,
    pub borders: Borders,
    pub border_radius: CornerRadii,
    pub border_collapse: BorderCollapse,
    pub border_spacing: (Pt, Pt),
    pub table_layout: TableLayout,
    pub caption_side: CaptionSide,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: SizeValue,
    pub justify_content: JustifyContent,
    pub align_items: AlignItems,
    pub align_self: AlignSelf,
    pub align_content: AlignContent,
    pub justify_items: JustifyItems,
    pub justify_self: JustifySelf,
    pub row_gap: SizeValue,
    pub column_gap: SizeValue,
    pub order: i32,
    pub grid_template_columns: Vec<GridTrackEntry>,
    pub grid_template_rows: Vec<GridTrackEntry>,
    pub grid_auto_columns: Vec<GridTrackSize>,
    pub grid_auto_rows: Vec<GridTrackSize>,
    pub grid_auto_flow: GridAutoFlow,
    pub grid_column_start: GridLinePlacement,
    pub grid_column_end: GridLinePlacement,
    pub grid_row_start: GridLinePlacement,
    pub grid_row_end: GridLinePlacement,
    pub object_fit: ObjectFit,
    pub page: Option<String>,
    pub position: Position,
    pub top: InsetValue,
    pub right: InsetValue,
    pub bottom: InsetValue,
    pub left: InsetValue,
    pub z_index: ZIndex,
    pub float_mode: FloatMode,
    pub clear: ClearMode,
    pub string_set: Vec<StringSetEntry>,
    pub content: ContentValue,
    pub bookmark_level: BookmarkLevel,
    pub bookmark_label: Option<Vec<ContentItem>>,
    pub bookmark_state: BookmarkState,
    pub counter_reset: Vec<(String, i32)>,
    pub counter_increment: Vec<(String, i32)>,
    pub break_before: BreakRule,
    pub break_after: BreakRule,
    pub break_inside: BreakRule,
    pub orphans: u16,
    pub widows: u16,
    // v0.3.0 additive fields (all default-initialized for backwards compatibility):
    pub column_count: ColumnCount,
    pub column_width: ColumnWidth,
    pub column_rule: BorderSide,
    pub cmyk_column_rule_color: Option<CmykColor>,
    pub column_span: ColumnSpan,
    pub column_fill: ColumnFill,
    pub hyphens: Hyphens,
    pub cmyk_color: Option<CmykColor>,
    pub cmyk_background_color: Option<CmykColor>,
    pub cmyk_border_colors: BorderCmykColors,
    pub font_feature_settings: Vec<FontFeatureSetting>,
    pub font_variant_numeric: FontVariantNumeric,
    pub word_spacing: Pt,
    pub box_decoration_break: BoxDecorationBreak,
    pub text_overflow: TextOverflow,
    pub outline: BorderSide,
    pub outline_offset: Pt,
    pub cmyk_outline_color: Option<CmykColor>,
    pub clip_path: ClipPath,
    // v0.4.0 additive fields:
    pub mix_blend_mode: MixBlendMode,
    pub text_shadows: Vec<TextShadow>,
    pub font_variation_settings: Vec<FontVariationSetting>,
}

impl Default for ComputedStyle {
    #[allow(clippy::too_many_lines)]
    fn default() -> Self {
        Self {
            display: Display::Block,
            box_sizing: BoxSizing::ContentBox,
            width: SizeValue::Auto,
            height: SizeValue::Auto,
            min_width: SizeValue::Auto,
            max_width: SizeValue::Auto,
            min_height: SizeValue::Auto,
            max_height: SizeValue::Auto,
            aspect_ratio: None,
            color: Color::BLACK,
            background_color: Color::TRANSPARENT,
            background_images: Vec::new(),
            background_size: BackgroundSize::Auto,
            background_position: BackgroundPosition::default(),
            background_repeat: BackgroundRepeat::Repeat,
            box_shadows: Vec::new(),
            opacity: 1.0,
            visibility: Visibility::Visible,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            transform: Vec::new(),
            transform_origin: TransformOrigin::default(),
            font_family: default_font_family(),
            font_size: Pt(12.0),
            font_weight: 400,
            font_style: FontStyle::Normal,
            line_height: 1.4,
            letter_spacing: Pt::ZERO,
            direction: Direction::Ltr,
            unicode_bidi: UnicodeBidi::Normal,
            dir_auto: false,
            lang: None,
            text_align: TextAlign::Start,
            text_transform: TextTransform::None,
            text_decoration: TextDecoration::default(),
            white_space: WhiteSpace::Normal,
            overflow_wrap: OverflowWrap::Normal,
            word_break: WordBreak::Normal,
            text_indent: TextIndent::default(),
            list_style_type: ListStyleType::Disc,
            list_style_position: ListStylePosition::Outside,
            list_style_image: ListStyleImage::None,
            vertical_align: VerticalAlign::Baseline,
            margin: Edges::default(),
            margin_top_auto: false,
            margin_right_auto: false,
            margin_bottom_auto: false,
            margin_left_auto: false,
            padding: Edges::default(),
            borders: Borders::default(),
            border_radius: CornerRadii::default(),
            border_collapse: BorderCollapse::Separate,
            border_spacing: (Pt::ZERO, Pt::ZERO),
            table_layout: TableLayout::Auto,
            caption_side: CaptionSide::Top,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::NoWrap,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: SizeValue::Auto,
            justify_content: JustifyContent::FlexStart,
            align_items: AlignItems::Stretch,
            align_self: AlignSelf::Auto,
            align_content: AlignContent::Stretch,
            justify_items: JustifyItems::Stretch,
            justify_self: JustifySelf::Auto,
            row_gap: SizeValue::Length(Pt::ZERO),
            column_gap: SizeValue::Length(Pt::ZERO),
            order: 0,
            grid_template_columns: Vec::new(),
            grid_template_rows: Vec::new(),
            grid_auto_columns: Vec::new(),
            grid_auto_rows: Vec::new(),
            grid_auto_flow: GridAutoFlow::Row,
            grid_column_start: GridLinePlacement::Auto,
            grid_column_end: GridLinePlacement::Auto,
            grid_row_start: GridLinePlacement::Auto,
            grid_row_end: GridLinePlacement::Auto,
            object_fit: ObjectFit::Fill,
            page: None,
            position: Position::Static,
            top: InsetValue::Auto,
            right: InsetValue::Auto,
            bottom: InsetValue::Auto,
            left: InsetValue::Auto,
            z_index: ZIndex::Auto,
            float_mode: FloatMode::None,
            clear: ClearMode::None,
            string_set: Vec::new(),
            content: ContentValue::Normal,
            bookmark_level: BookmarkLevel::None,
            bookmark_label: None,
            bookmark_state: BookmarkState::Open,
            counter_reset: Vec::new(),
            counter_increment: Vec::new(),
            break_before: BreakRule::Auto,
            break_after: BreakRule::Auto,
            break_inside: BreakRule::Auto,
            orphans: 2,
            widows: 2,
            column_count: ColumnCount::Auto,
            column_width: ColumnWidth::Auto,
            column_rule: BorderSide::default(),
            cmyk_column_rule_color: None,
            column_span: ColumnSpan::None,
            column_fill: ColumnFill::Balance,
            hyphens: Hyphens::Manual,
            cmyk_color: None,
            cmyk_background_color: None,
            cmyk_border_colors: BorderCmykColors::default(),
            font_feature_settings: Vec::new(),
            font_variant_numeric: FontVariantNumeric::NORMAL,
            word_spacing: Pt::ZERO,
            box_decoration_break: BoxDecorationBreak::Slice,
            text_overflow: TextOverflow::Clip,
            outline: BorderSide::default(),
            outline_offset: Pt::ZERO,
            cmyk_outline_color: None,
            clip_path: ClipPath::None,
            mix_blend_mode: MixBlendMode::Normal,
            text_shadows: Vec::new(),
            font_variation_settings: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_conversions_match_css_spec() {
        assert!((Pt::from_px(96.0).raw() - 72.0).abs() < 1e-4);
        assert!((Pt::from_in(1.0).raw() - 72.0).abs() < 1e-4);
        assert!((PageSize::A4.width.raw() - 595.2756).abs() < 0.01);
        assert!((PageSize::A4.height.raw() - 841.8898).abs() < 0.01);
        assert_eq!(PageSize::A4.landscape().width, PageSize::A4.height);
        assert_eq!(PageSize::A4.landscape().height, PageSize::A4.width);
    }
}
