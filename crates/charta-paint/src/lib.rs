//! Per-page Display List builder for Charta.
//!
//! Each page produces an independent [`PageDisplayList`] of low-level draw
//! commands, making page rendering trivially parallelizable in later phases.

use charta_css::{Color, PageSize, Pt};
use charta_layout::{FragmentKind, LayoutDocument, PageFragment, Rect};

/// A backend-agnostic drawing primitive on a single page.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawCommand {
    FillRect {
        rect: Rect,
        color: Color,
    },
    DrawText {
        x: Pt,
        y: Pt,
        font_size: Pt,
        color: Color,
        text: String,
    },
}

/// Ordered draw commands for one physical page.
#[derive(Debug, Clone, PartialEq)]
pub struct PageDisplayList {
    pub page_number: usize,
    pub size: PageSize,
    pub commands: Vec<DrawCommand>,
}

/// Converts a laid-out [`PageFragment`] into a [`PageDisplayList`].
#[must_use]
pub fn paint_page(page: &PageFragment) -> PageDisplayList {
    let mut commands = Vec::with_capacity(page.fragments.len());

    for fragment in &page.fragments {
        match &fragment.kind {
            FragmentKind::Box { background } => {
                if background.a > 0 {
                    commands.push(DrawCommand::FillRect {
                        rect: fragment.rect,
                        color: *background,
                    });
                }
            }
            FragmentKind::TextLine {
                text,
                font_size,
                color,
            } => {
                if color.a > 0 && !text.is_empty() {
                    commands.push(DrawCommand::DrawText {
                        x: fragment.rect.x,
                        y: Pt(fragment.rect.y.raw() + font_size.raw()),
                        font_size: *font_size,
                        color: *color,
                        text: text.clone(),
                    });
                }
            }
        }
    }

    PageDisplayList {
        page_number: page.page_number,
        size: page.style.size,
        commands,
    }
}

/// Converts every page in a [`LayoutDocument`] into a [`PageDisplayList`].
#[must_use]
pub fn paint_document(layout: &LayoutDocument) -> Vec<PageDisplayList> {
    layout.pages.iter().map(paint_page).collect()
}
