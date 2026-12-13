//! CSS Paged Media values, stylesheet parsing, `@page` rules, selector matching,
//! and style cascading for Charta.
//!
//! All internal layout coordinates use **PDF points** (`1 pt = 1/72 inch`).
//! CSS pixels follow the W3C standard ratio (`96 px = 72 pt`, so `1 px = 0.75 pt`).

pub mod cascade;
pub mod parser;
pub mod selector;
pub mod values;

pub use cascade::{StyleTree, resolve_styles};
pub use parser::{
    Declaration, PagePseudo, PageRule, Property, StyleRule, Stylesheet, parse_inline_declarations,
    parse_stylesheet,
};
pub use selector::{Combinator, CompoundSelector, Selector, Specificity, parse_selector_list};
pub use values::{
    BoxLengths, ColorValue, FontSizeValue, Length, LineHeightValue, MarginBoxLengths, MarginLength,
    SizeLength,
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

/// CSS `vertical-align` keyword (used for table cell vertical alignment).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerticalAlign {
    Top,
    Middle,
    Bottom,
    #[default]
    Baseline,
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
}

/// Resolved CSS dimension (`auto`, absolute/em length in points, or percentage).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum SizeValue {
    #[default]
    Auto,
    Length(Pt),
    Percent(f32),
}

impl SizeValue {
    /// Resolves this dimension against `reference` width, returning `None` for `auto`.
    #[must_use]
    pub fn resolve(self, reference: Pt) -> Option<Pt> {
        match self {
            Self::Auto => None,
            Self::Length(pt) => Some(Pt(pt.raw().max(0.0))),
            Self::Percent(pct) => Some(Pt(((pct / 100.0) * reference.raw()).max(0.0))),
        }
    }
}

/// CSS `font-style` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
    Oblique,
}

/// CSS `text-align` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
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
            BorderStyle::Solid | BorderStyle::Dashed | BorderStyle::Dotted | BorderStyle::Double => {
                self.width
            }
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
pub struct ComputedStyle {
    pub display: Display,
    pub width: SizeValue,
    pub color: Color,
    pub background_color: Color,
    pub font_family: Vec<String>,
    pub font_size: Pt,
    pub font_weight: u16,
    pub font_style: FontStyle,
    pub line_height: f32,
    pub text_align: TextAlign,
    pub text_transform: TextTransform,
    pub vertical_align: VerticalAlign,
    pub margin: Edges,
    pub margin_left_auto: bool,
    pub margin_right_auto: bool,
    pub padding: Edges,
    pub borders: Borders,
    pub border_collapse: BorderCollapse,
    pub border_spacing: (Pt, Pt),
    pub table_layout: TableLayout,
    pub caption_side: CaptionSide,
    pub break_before: BreakRule,
    pub break_after: BreakRule,
    pub break_inside: BreakRule,
    pub orphans: u16,
    pub widows: u16,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: Display::Block,
            width: SizeValue::Auto,
            color: Color::BLACK,
            background_color: Color::TRANSPARENT,
            font_family: vec![String::from("sans-serif")],
            font_size: Pt(12.0),
            font_weight: 400,
            font_style: FontStyle::Normal,
            line_height: 1.4,
            text_align: TextAlign::Left,
            text_transform: TextTransform::None,
            vertical_align: VerticalAlign::Baseline,
            margin: Edges::default(),
            margin_left_auto: false,
            margin_right_auto: false,
            padding: Edges::default(),
            borders: Borders::default(),
            border_collapse: BorderCollapse::Separate,
            border_spacing: (Pt::ZERO, Pt::ZERO),
            table_layout: TableLayout::Auto,
            caption_side: CaptionSide::Top,
            break_before: BreakRule::Auto,
            break_after: BreakRule::Auto,
            break_inside: BreakRule::Auto,
            orphans: 2,
            widows: 2,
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
