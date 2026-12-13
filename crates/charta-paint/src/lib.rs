//! Per-page Display List builder for Charta.
//!
//! Each page produces an independent [`PageDisplayList`] of low-level draw
//! commands, making page rendering trivially parallelizable in later phases.

use charta_css::{BorderSide, BorderStyle, Borders, Color, CornerRadii, PageSize, Pt};
use charta_layout::{
    FragmentKind, FragmentTag, ImageSource, LayoutDocument, LinkAnnotation, PageFragment, Rect,
    ShapedGlyphRun,
};
#[cfg(feature = "parallel")]
use rayon::prelude::*;

/// A backend-agnostic drawing primitive on a single page (top-left origin, PDF points).
#[derive(Debug, Clone, PartialEq)]
pub enum DrawCommand {
    /// Solid axis-aligned rectangle fill.
    FillRect {
        rect: Rect,
        color: Color,
        tag: FragmentTag,
    },
    /// Solid rounded rectangle fill.
    FillRoundedRect {
        rect: Rect,
        radii: CornerRadii,
        color: Color,
        tag: FragmentTag,
    },
    /// Stroked rounded rectangle border (for uniform borders with `border-radius`).
    StrokeRoundedRect {
        rect: Rect,
        radii: CornerRadii,
        width: Pt,
        style: BorderStyle,
        color: Color,
        tag: FragmentTag,
    },
    /// Stroked straight line segment (used for dashed/dotted borders and rules).
    StrokeLine {
        x1: Pt,
        y1: Pt,
        x2: Pt,
        y2: Pt,
        width: Pt,
        style: BorderStyle,
        color: Color,
        tag: FragmentTag,
    },
    /// Shaped OpenType glyph run positioned at its baseline origin `(x, y)`.
    DrawGlyphRun {
        x: Pt,
        y: Pt,
        run: ShapedGlyphRun,
        tag: FragmentTag,
    },
    /// Raster PNG/JPEG image or inline vector SVG drawn into `rect` (optionally clipped).
    DrawImage {
        rect: Rect,
        clip_rect: Option<Rect>,
        source: ImageSource,
        tag: FragmentTag,
    },
}

/// Ordered draw commands and interactive link annotations for one physical page.
#[derive(Debug, Clone, PartialEq)]
pub struct PageDisplayList {
    pub page_number: usize,
    pub size: PageSize,
    pub commands: Vec<DrawCommand>,
    pub links: Vec<LinkAnnotation>,
}

/// Converts a laid-out [`PageFragment`] into a [`PageDisplayList`].
#[must_use]
pub fn paint_page(page: &PageFragment) -> PageDisplayList {
    let mut commands = Vec::with_capacity(page.fragments.len());

    for fragment in &page.fragments {
        match &fragment.kind {
            FragmentKind::Box {
                background,
                borders,
                border_radius,
            } => {
                if background.a > 0
                    && fragment.rect.width.raw() > 0.0
                    && fragment.rect.height.raw() > 0.0
                {
                    if border_radius.is_zero() {
                        commands.push(DrawCommand::FillRect {
                            rect: fragment.rect,
                            color: *background,
                            tag: fragment.tag,
                        });
                    } else {
                        commands.push(DrawCommand::FillRoundedRect {
                            rect: fragment.rect,
                            radii: *border_radius,
                            color: *background,
                            tag: fragment.tag,
                        });
                    }
                }
                emit_box_borders(
                    fragment.rect,
                    *borders,
                    *border_radius,
                    fragment.tag,
                    &mut commands,
                );
            }
            FragmentKind::TextLine { runs, .. } => {
                for run in runs {
                    if run.color.a > 0 && !run.glyphs.is_empty() {
                        let cmd_tag = match fragment.tag {
                            FragmentTag::Artifact(kind) => FragmentTag::Artifact(kind),
                            other => run.struct_node.map_or(other, FragmentTag::Struct),
                        };
                        commands.push(DrawCommand::DrawGlyphRun {
                            x: Pt(fragment.rect.x.raw() + run.x_offset.raw()),
                            y: Pt(fragment.rect.y.raw() + run.baseline_offset.raw()),
                            run: run.clone(),
                            tag: cmd_tag,
                        });
                    }
                }
            }
            FragmentKind::Image { source, clip_rect } => {
                if fragment.rect.width.raw() > 0.0 && fragment.rect.height.raw() > 0.0 {
                    commands.push(DrawCommand::DrawImage {
                        rect: fragment.rect,
                        clip_rect: *clip_rect,
                        source: source.clone(),
                        tag: fragment.tag,
                    });
                }
            }
        }
    }

    PageDisplayList {
        page_number: page.page_number,
        size: page.style.size,
        commands,
        links: page.links.clone(),
    }
}

/// Minimum page count before `paint_document` fans out across Rayon worker threads.
#[cfg(feature = "parallel")]
const PARALLEL_PAINT_THRESHOLD: usize = 4;

/// Converts every page in a [`LayoutDocument`] into a [`PageDisplayList`].
///
/// Uses Rayon parallelism for multi-page documents while preserving exact page order.
#[must_use]
pub fn paint_document(layout: &LayoutDocument) -> Vec<PageDisplayList> {
    #[cfg(feature = "parallel")]
    if layout.pages.len() >= PARALLEL_PAINT_THRESHOLD {
        return layout.pages.par_iter().map(paint_page).collect();
    }
    layout.pages.iter().map(paint_page).collect()
}

fn emit_box_borders(
    rect: Rect,
    borders: Borders,
    radii: CornerRadii,
    tag: FragmentTag,
    out: &mut Vec<DrawCommand>,
) {
    if !radii.is_zero()
        && borders.top == borders.right
        && borders.right == borders.bottom
        && borders.bottom == borders.left
    {
        let side = borders.top;
        let bw = side.effective_width().raw();
        if bw > 0.0
            && side.color.a > 0
            && rect.width.raw() > bw
            && rect.height.raw() > bw
        {
            let half = bw * 0.5;
            let inset_rect = Rect {
                x: Pt(rect.x.raw() + half),
                y: Pt(rect.y.raw() + half),
                width: Pt((rect.width.raw() - bw).max(0.0)),
                height: Pt((rect.height.raw() - bw).max(0.0)),
            };
            let inset_radii = CornerRadii {
                top_left: Pt((radii.top_left.raw() - half).max(0.0)),
                top_right: Pt((radii.top_right.raw() - half).max(0.0)),
                bottom_right: Pt((radii.bottom_right.raw() - half).max(0.0)),
                bottom_left: Pt((radii.bottom_left.raw() - half).max(0.0)),
            };
            out.push(DrawCommand::StrokeRoundedRect {
                rect: inset_rect,
                radii: inset_radii,
                width: Pt(bw),
                style: side.style,
                color: side.color,
                tag,
            });
            return;
        }
    }
    emit_borders(rect, borders, tag, out);
}

fn emit_borders(rect: Rect, borders: Borders, tag: FragmentTag, out: &mut Vec<DrawCommand>) {
    let x = rect.x.raw();
    let y = rect.y.raw();
    let w = rect.width.raw();
    let h = rect.height.raw();

    if w <= 0.0 || h <= 0.0 {
        return;
    }

    emit_horizontal_border(x, y, w, borders.top, true, tag, out);
    emit_horizontal_border(x, y + h, w, borders.bottom, false, tag, out);
    emit_vertical_border(x, y, h, borders.left, true, tag, out);
    emit_vertical_border(x + w, y, h, borders.right, false, tag, out);
}

fn emit_horizontal_border(
    x: f32,
    edge_y: f32,
    length: f32,
    side: BorderSide,
    inward_down: bool,
    tag: FragmentTag,
    out: &mut Vec<DrawCommand>,
) {
    let bw = side.effective_width().raw();
    if bw <= 0.0 || side.color.a == 0 {
        return;
    }

    let top_y = if inward_down { edge_y } else { edge_y - bw };

    match side.style {
        BorderStyle::None | BorderStyle::Hidden => {}
        BorderStyle::Solid => {
            out.push(DrawCommand::FillRect {
                rect: Rect {
                    x: Pt(x),
                    y: Pt(top_y),
                    width: Pt(length),
                    height: Pt(bw),
                },
                color: side.color,
                tag,
            });
        }
        BorderStyle::Double => {
            if bw >= 2.25 {
                let stripe = bw / 3.0;
                out.push(DrawCommand::FillRect {
                    rect: Rect {
                        x: Pt(x),
                        y: Pt(top_y),
                        width: Pt(length),
                        height: Pt(stripe),
                    },
                    color: side.color,
                    tag,
                });
                out.push(DrawCommand::FillRect {
                    rect: Rect {
                        x: Pt(x),
                        y: Pt(top_y + bw - stripe),
                        width: Pt(length),
                        height: Pt(stripe),
                    },
                    color: side.color,
                    tag,
                });
            } else {
                out.push(DrawCommand::FillRect {
                    rect: Rect {
                        x: Pt(x),
                        y: Pt(top_y),
                        width: Pt(length),
                        height: Pt(bw),
                    },
                    color: side.color,
                    tag,
                });
            }
        }
        BorderStyle::Dashed | BorderStyle::Dotted => {
            let cy = top_y + bw * 0.5;
            out.push(DrawCommand::StrokeLine {
                x1: Pt(x),
                y1: Pt(cy),
                x2: Pt(x + length),
                y2: Pt(cy),
                width: Pt(bw),
                style: side.style,
                color: side.color,
                tag,
            });
        }
    }
}

fn emit_vertical_border(
    edge_x: f32,
    y: f32,
    length: f32,
    side: BorderSide,
    inward_right: bool,
    tag: FragmentTag,
    out: &mut Vec<DrawCommand>,
) {
    let bw = side.effective_width().raw();
    if bw <= 0.0 || side.color.a == 0 {
        return;
    }

    let left_x = if inward_right { edge_x } else { edge_x - bw };

    match side.style {
        BorderStyle::None | BorderStyle::Hidden => {}
        BorderStyle::Solid => {
            out.push(DrawCommand::FillRect {
                rect: Rect {
                    x: Pt(left_x),
                    y: Pt(y),
                    width: Pt(bw),
                    height: Pt(length),
                },
                color: side.color,
                tag,
            });
        }
        BorderStyle::Double => {
            if bw >= 2.25 {
                let stripe = bw / 3.0;
                out.push(DrawCommand::FillRect {
                    rect: Rect {
                        x: Pt(left_x),
                        y: Pt(y),
                        width: Pt(stripe),
                        height: Pt(length),
                    },
                    color: side.color,
                    tag,
                });
                out.push(DrawCommand::FillRect {
                    rect: Rect {
                        x: Pt(left_x + bw - stripe),
                        y: Pt(y),
                        width: Pt(stripe),
                        height: Pt(length),
                    },
                    color: side.color,
                    tag,
                });
            } else {
                out.push(DrawCommand::FillRect {
                    rect: Rect {
                        x: Pt(left_x),
                        y: Pt(y),
                        width: Pt(bw),
                        height: Pt(length),
                    },
                    color: side.color,
                    tag,
                });
            }
        }
        BorderStyle::Dashed | BorderStyle::Dotted => {
            let cx = left_x + bw * 0.5;
            out.push(DrawCommand::StrokeLine {
                x1: Pt(cx),
                y1: Pt(y),
                x2: Pt(cx),
                y2: Pt(y + length),
                width: Pt(bw),
                style: side.style,
                color: side.color,
                tag,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use charta_css::PageStyle;
    use charta_layout::Fragment;

    #[test]
    fn paints_box_fill_and_mixed_border_styles() {
        let page = PageFragment {
            page_number: 1,
            page_name: None,
            is_blank: false,
            style: PageStyle::default(),
            links: Vec::new(),
            fragments: vec![Fragment {
                rect: Rect {
                    x: Pt(20.0),
                    y: Pt(30.0),
                    width: Pt(100.0),
                    height: Pt(50.0),
                },
                kind: FragmentKind::Box {
                    background: Color::rgb(240, 240, 240),
                    borders: Borders {
                        top: BorderSide {
                            width: Pt(2.0),
                            style: BorderStyle::Solid,
                            color: Color::BLACK,
                        },
                        bottom: BorderSide {
                            width: Pt(1.0),
                            style: BorderStyle::Dashed,
                            color: Color::rgb(100, 100, 100),
                        },
                        left: BorderSide {
                            width: Pt(3.0),
                            style: BorderStyle::Double,
                            color: Color::rgb(37, 99, 235),
                        },
                        right: BorderSide::default(),
                    },
                    border_radius: CornerRadii::default(),
                },
                tag: FragmentTag::None,
            }],
        };

        let dl = paint_page(&page);
        // 1 fill + 1 solid top + 1 dashed bottom + 2 double-left stripes = 5 commands.
        assert_eq!(dl.commands.len(), 5);
        assert!(matches!(dl.commands[0], DrawCommand::FillRect { .. }));
        assert!(matches!(
            dl.commands[2],
            DrawCommand::StrokeLine {
                style: BorderStyle::Dashed,
                ..
            }
        ));
    }
}
