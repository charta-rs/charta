//! CSS Paged Media values, `@page` rules, and computed styles for Charta.
//!
//! All internal layout coordinates use **PDF points** (`1 pt = 1/72 inch`).
//! CSS pixels follow the W3C standard ratio (`96 px = 72 pt`, so `1 px = 0.75 pt`).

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
    pub const TRANSPARENT: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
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

/// CSS `display` mode (Phase 1 subset; expands to Flex, Grid, Table in Phase 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Display {
    #[default]
    Block,
    Inline,
    None,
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
    /// ISO 216 A4 (`210mm x 297mm`).
    pub const A4: Self = Self {
        width: Pt::from_mm(210.0),
        height: Pt::from_mm(297.0),
    };

    /// US Letter (`8.5in x 11in`).
    pub const LETTER: Self = Self {
        width: Pt::from_in(8.5),
        height: Pt::from_in(11.0),
    };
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
    pub color: Color,
    pub background_color: Color,
    pub font_size: Pt,
    pub line_height: f32,
    pub margin: Edges,
    pub padding: Edges,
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
            color: Color::BLACK,
            background_color: Color::TRANSPARENT,
            font_size: Pt(12.0),
            line_height: 1.4,
            margin: Edges::default(),
            padding: Edges::default(),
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
    }
}
