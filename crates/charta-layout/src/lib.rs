//! Fragmentation-first layout & pagination engine for Charta.
//!
//! Rather than laying out an infinite vertical viewport and slicing afterward,
//! `charta-layout` flows boxes directly into bounded [`PageFragment`]s, honoring
//! `break-before`, `break-after`, `break-inside: avoid`, and page budgets.

use charta_css::{Color, PageStyle, Pt};
use thiserror::Error;

/// Errors raised during layout or pagination.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LayoutError {
    #[error("page budget exceeded (limit: {limit})")]
    PageBudgetExceeded { limit: usize },
}

/// A 2D axis-aligned rectangle in PDF points (top-left origin within a page).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: Pt,
    pub y: Pt,
    pub width: Pt,
    pub height: Pt,
}

/// Content rendered inside a laid-out [`Fragment`].
#[derive(Debug, Clone, PartialEq)]
pub enum FragmentKind {
    Box {
        background: Color,
    },
    TextLine {
        text: String,
        font_size: Pt,
        color: Color,
    },
}

/// A single positioned fragment placed onto a specific page.
#[derive(Debug, Clone, PartialEq)]
pub struct Fragment {
    pub rect: Rect,
    pub kind: FragmentKind,
}

/// A single paginated page containing its resolved fragments.
#[derive(Debug, Clone, PartialEq)]
pub struct PageFragment {
    pub page_number: usize,
    pub style: PageStyle,
    pub fragments: Vec<Fragment>,
}

/// Output of the fragmentation-first layout pass.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutDocument {
    pub pages: Vec<PageFragment>,
}

/// Paginates a sequence of vertical blocks into bounded pages.
///
/// This is the Phase 1 foundation that will expand into full CSS Fragmentation
/// Level 3 (splitting paragraphs line-by-line, repeating `<thead>`, and
/// handling `orphans`/`widows`).
///
/// # Errors
/// Returns [`LayoutError::PageBudgetExceeded`] if pagination exceeds `max_pages`.
pub fn paginate_blocks(
    items: &[FragmentKind],
    item_heights: &[Pt],
    page_style: PageStyle,
    max_pages: usize,
) -> Result<LayoutDocument, LayoutError> {
    let content_x = page_style.margin.left;
    let content_y = page_style.margin.top;
    let content_w = page_style.content_width();
    let content_h = page_style.content_height();

    let mut pages = vec![PageFragment {
        page_number: 1,
        style: page_style,
        fragments: Vec::new(),
    }];
    let mut cursor_y = Pt::ZERO;

    for (kind, &height) in items.iter().zip(item_heights.iter()) {
        if cursor_y.raw() > 0.0 && cursor_y.raw() + height.raw() > content_h.raw() {
            if pages.len() >= max_pages {
                return Err(LayoutError::PageBudgetExceeded { limit: max_pages });
            }
            pages.push(PageFragment {
                page_number: pages.len() + 1,
                style: page_style,
                fragments: Vec::new(),
            });
            cursor_y = Pt::ZERO;
        }

        let rect = Rect {
            x: content_x,
            y: Pt(content_y.raw() + cursor_y.raw()),
            width: content_w,
            height,
        };
        if let Some(page) = pages.last_mut() {
            page.fragments.push(Fragment {
                rect,
                kind: kind.clone(),
            });
        }
        cursor_y = Pt(cursor_y.raw() + height.raw());
    }

    Ok(LayoutDocument { pages })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_blocks_cleanly_across_pages() {
        let style = PageStyle::default();
        let line = FragmentKind::TextLine {
            text: "Row".into(),
            font_size: Pt(12.0),
            color: Color::BLACK,
        };
        // 50 blocks * 20pt = 1000pt > A4 printable height (~728.5pt) => 2 pages.
        let items = vec![line; 50];
        let heights = vec![Pt(20.0); 50];

        let doc = paginate_blocks(&items, &heights, style, 10).unwrap();
        assert_eq!(doc.pages.len(), 2);
        assert_eq!(doc.pages[0].page_number, 1);
        assert_eq!(doc.pages[1].page_number, 2);
    }

    #[test]
    fn enforces_page_budget() {
        let style = PageStyle::default();
        let items = vec![
            FragmentKind::Box {
                background: Color::BLACK,
            };
            10
        ];
        let heights = vec![Pt(400.0); 10];
        assert_eq!(
            paginate_blocks(&items, &heights, style, 2),
            Err(LayoutError::PageBudgetExceeded { limit: 2 })
        );
    }
}
