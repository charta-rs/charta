//! Per-page Display List builder for Charta.
//!
//! Each page produces an independent [`PageDisplayList`] of low-level draw
//! commands, making page rendering trivially parallelizable in later phases.

use charta_css::{
    BackgroundPosition, BackgroundRepeat, BackgroundSize, BorderCmykColors, BorderSide,
    BorderStyle, Borders, BoxShadow, ClipPath, CmykColor, Color, CornerRadii, GradientDirection,
    GradientStop, HorizontalSide, MixBlendMode, PageMarks, PageSize, Pt, RadialShape, RadialSize,
    TextDecorationStyle, VerticalSide,
};
use charta_layout::{
    ArtifactKind, FragmentKind, FragmentTag, ImageSource, LayoutDocument, LinkAnnotation,
    PageFragment, Rect, ResolvedBackgroundLayer, RunDecorationLine, RunDecorations, ShapedGlyphRun,
};
#[cfg(feature = "parallel")]
use rayon::prelude::*;

/// Maximum background image tiles emitted along a single axis (defends against tiny-image abuse).
const MAX_BG_TILES_PER_AXIS: usize = 256;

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
    /// Linear gradient fill clipped to a rectangle or rounded rectangle.
    FillLinearGradient {
        rect: Rect,
        radii: CornerRadii,
        x1: Pt,
        y1: Pt,
        x2: Pt,
        y2: Pt,
        stops: Vec<(f32, Color)>,
        repeating: bool,
        tag: FragmentTag,
    },
    /// Radial (circular or elliptical) gradient fill clipped to a rectangle or rounded rectangle.
    FillRadialGradient {
        rect: Rect,
        radii: CornerRadii,
        cx: Pt,
        cy: Pt,
        rx: Pt,
        ry: Pt,
        stops: Vec<(f32, Color)>,
        repeating: bool,
        tag: FragmentTag,
    },
    /// Conic (sweep) gradient fill clipped to a rectangle or rounded rectangle.
    FillConicGradient {
        rect: Rect,
        radii: CornerRadii,
        cx: Pt,
        cy: Pt,
        start_angle_deg: f32,
        stops: Vec<(f32, Color)>,
        repeating: bool,
        tag: FragmentTag,
    },
    /// Even-odd ring between an outer rounded rect and an inner rounded rect (used for inset shadows).
    FillRoundedRing {
        outer_rect: Rect,
        outer_radii: CornerRadii,
        inner_rect: Rect,
        inner_radii: CornerRadii,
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
    /// Stroked straight line segment (used for dashed/dotted borders, rules, and text decorations).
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
    /// Stroked wavy horizontal line segment (used for `text-decoration-style: wavy`).
    StrokeWavyLine {
        x1: Pt,
        y1: Pt,
        x2: Pt,
        width: Pt,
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
    /// Pushes a rectangular or rounded-rectangle clipping region.
    PushClip { rect: Rect, radii: CornerRadii },
    /// Pushes a CSS `clip-path` basic shape clipped against `rect` (popped by [`Self::PopClip`]).
    PushClipPath { rect: Rect, shape: ClipPath },
    /// Pushes an even-odd inverse clip (`bounds` minus `hole_rect`, used for outset `box-shadow`).
    PushClipOut {
        bounds: Rect,
        hole_rect: Rect,
        hole_radii: CornerRadii,
    },
    /// Pops the most recently pushed clipping region.
    PopClip,
    /// Sets (or clears with `None`) the active `DeviceCMYK` override for the next solid fill/stroke/text command.
    SetActiveCmyk(Option<CmykColor>),
    /// Pushes an isolated opacity transparency group (`0.0..=1.0`).
    PushOpacity(f32),
    /// Pops the most recently pushed opacity group.
    PopOpacity,
    /// Pushes a PDF blend mode (`mix-blend-mode`).
    PushBlendMode(MixBlendMode),
    /// Pops the most recently pushed blend mode.
    PopBlendMode,
    /// Pushes a 2D affine transformation matrix `[a, b, c, d, tx, ty]` in PDF points.
    PushTransform([f32; 6]),
    /// Pops the most recently pushed transformation matrix.
    PopTransform,
}

/// Ordered draw commands and interactive link annotations for one physical page.
#[derive(Debug, Clone, PartialEq)]
pub struct PageDisplayList {
    pub page_number: usize,
    pub size: PageSize,
    /// Finished PDF `/TrimBox` when pre-press `bleed` or `marks` expand the `MediaBox`.
    pub trim_box: Option<Rect>,
    /// Production PDF `/BleedBox` when pre-press `bleed` or `marks` expand the `MediaBox`.
    pub bleed_box: Option<Rect>,
    pub commands: Vec<DrawCommand>,
    pub links: Vec<LinkAnnotation>,
}

fn push_with_cmyk(out: &mut Vec<DrawCommand>, cmyk: Option<CmykColor>, cmd: DrawCommand) {
    if let Some(c) = cmyk {
        out.push(DrawCommand::SetActiveCmyk(Some(c)));
        out.push(cmd);
        out.push(DrawCommand::SetActiveCmyk(None));
    } else {
        out.push(cmd);
    }
}

/// Converts a laid-out [`PageFragment`] into a [`PageDisplayList`].
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn paint_page(page: &PageFragment) -> PageDisplayList {
    let mut commands = Vec::with_capacity(page.fragments.len());
    let mut cmyk_stack: Vec<(Option<CmykColor>, BorderCmykColors)> = Vec::new();

    let prepress = page.prepress;
    let has_prepress = !prepress.is_empty();
    let (offset_x, offset_y, media_w, media_h) = prepress.page_geometry(page.style.size);
    let (trim_box, bleed_box, page_size, links) = if has_prepress {
        let tw = page.style.size.width.raw();
        let th = page.style.size.height.raw();
        let bleed = prepress.bleed.raw().max(0.0);
        let trim = Rect {
            x: Pt(offset_x),
            y: Pt(offset_y),
            width: Pt(tw),
            height: Pt(th),
        };
        let bleed_rect = Rect {
            x: Pt((offset_x - bleed).max(0.0)),
            y: Pt((offset_y - bleed).max(0.0)),
            width: Pt((tw + 2.0 * bleed).min(media_w)),
            height: Pt((th + 2.0 * bleed).min(media_h)),
        };
        let shifted_links = page
            .links
            .iter()
            .map(|l| {
                let mut cloned = l.clone();
                cloned.rect.x = Pt(cloned.rect.x.raw() + offset_x);
                cloned.rect.y = Pt(cloned.rect.y.raw() + offset_y);
                cloned
            })
            .collect();
        commands.push(DrawCommand::PushTransform([
            1.0, 0.0, 0.0, 1.0, offset_x, offset_y,
        ]));
        (
            Some(trim),
            Some(bleed_rect),
            PageSize {
                width: Pt(media_w),
                height: Pt(media_h),
            },
            shifted_links,
        )
    } else {
        (None, None, page.style.size, page.links.clone())
    };

    for fragment in &page.fragments {
        match &fragment.kind {
            FragmentKind::Box {
                background,
                background_layers,
                borders,
                border_radius,
                box_shadows,
            } => {
                let (bg_cmyk, border_cmyk) = cmyk_stack.last().copied().unwrap_or_default();
                if fragment.rect.width.raw() > 0.0 && fragment.rect.height.raw() > 0.0 {
                    // 1. Outset box-shadows (painted behind background, in reverse CSS order).
                    emit_outset_shadows(
                        fragment.rect,
                        *border_radius,
                        box_shadows,
                        fragment.tag,
                        &mut commands,
                    );

                    // 2. Solid background-color fill.
                    if background.a > 0 {
                        let cmd = if border_radius.is_zero() {
                            DrawCommand::FillRect {
                                rect: fragment.rect,
                                color: *background,
                                tag: fragment.tag,
                            }
                        } else {
                            DrawCommand::FillRoundedRect {
                                rect: fragment.rect,
                                radii: *border_radius,
                                color: *background,
                                tag: fragment.tag,
                            }
                        };
                        push_with_cmyk(&mut commands, bg_cmyk, cmd);
                    }

                    // 3. `background-image` layers (CSS paints last-listed layer at the bottom).
                    for layer in background_layers.iter().rev() {
                        emit_background_layer(
                            fragment.rect,
                            *border_radius,
                            layer,
                            fragment.tag,
                            &mut commands,
                        );
                    }

                    // 4. Inset box-shadows (painted above background, below borders, clipped to padding box).
                    emit_inset_shadows(
                        fragment.rect,
                        *borders,
                        *border_radius,
                        box_shadows,
                        fragment.tag,
                        &mut commands,
                    );
                }

                // 5. Borders.
                emit_box_borders_with_cmyk(
                    fragment.rect,
                    *borders,
                    *border_radius,
                    border_cmyk,
                    fragment.tag,
                    &mut commands,
                );
            }
            FragmentKind::Outline {
                side,
                offset,
                border_radius,
                cmyk,
            } => {
                emit_outline(
                    fragment.rect,
                    *side,
                    *offset,
                    *border_radius,
                    *cmyk,
                    fragment.tag,
                    &mut commands,
                );
            }
            FragmentKind::TextLine { runs, .. } => {
                for run in runs {
                    if !run.visible {
                        continue;
                    }
                    let run_x = Pt(fragment.rect.x.raw() + run.x_offset.raw());
                    let base_y = Pt(fragment.rect.y.raw() + run.baseline_offset.raw());

                    if run.color.a > 0 && !run.glyphs.is_empty() {
                        if !run.text_shadows.is_empty() {
                            emit_text_shadows(run, run_x, base_y, &mut commands);
                        }
                        let cmd_tag = match fragment.tag {
                            FragmentTag::Artifact(kind) => FragmentTag::Artifact(kind),
                            other => run.struct_node.map_or(other, FragmentTag::Struct),
                        };
                        push_with_cmyk(
                            &mut commands,
                            run.cmyk_color,
                            DrawCommand::DrawGlyphRun {
                                x: run_x,
                                y: base_y,
                                run: run.clone(),
                                tag: cmd_tag,
                            },
                        );
                    }

                    if !run.decorations.is_empty() && run.advance.raw() > 0.0 {
                        let dec_tag = match fragment.tag {
                            FragmentTag::Artifact(kind) => FragmentTag::Artifact(kind),
                            _ => FragmentTag::Artifact(ArtifactKind::Layout),
                        };
                        for line in [
                            run.decorations.underline,
                            run.decorations.overline,
                            run.decorations.line_through,
                        ]
                        .into_iter()
                        .flatten()
                        {
                            emit_text_decoration_line(
                                run_x,
                                base_y,
                                run.advance,
                                line,
                                dec_tag,
                                &mut commands,
                            );
                        }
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
            FragmentKind::PushClip { radii } => {
                commands.push(DrawCommand::PushClip {
                    rect: fragment.rect,
                    radii: *radii,
                });
            }
            FragmentKind::PushClipPath { shape } => {
                commands.push(DrawCommand::PushClipPath {
                    rect: fragment.rect,
                    shape: shape.clone(),
                });
            }
            FragmentKind::PopClip => commands.push(DrawCommand::PopClip),
            FragmentKind::PushBoxCmyk {
                background,
                borders,
            } => {
                cmyk_stack.push((*background, *borders));
            }
            FragmentKind::PopBoxCmyk => {
                cmyk_stack.pop();
            }
            FragmentKind::PushOpacity(o) => commands.push(DrawCommand::PushOpacity(*o)),
            FragmentKind::PopOpacity => commands.push(DrawCommand::PopOpacity),
            FragmentKind::PushBlendMode(mode) => commands.push(DrawCommand::PushBlendMode(*mode)),
            FragmentKind::PopBlendMode => commands.push(DrawCommand::PopBlendMode),
            FragmentKind::PushTransform(m) => commands.push(DrawCommand::PushTransform(*m)),
            FragmentKind::PopTransform => commands.push(DrawCommand::PopTransform),
        }
    }

    if let Some(trim) = trim_box {
        commands.push(DrawCommand::PopTransform);
        emit_prepress_marks(
            trim,
            prepress.bleed.raw().max(0.0),
            prepress.marks,
            &mut commands,
        );
    }

    PageDisplayList {
        page_number: page.page_number,
        size: page_size,
        trim_box,
        bleed_box,
        commands,
        links,
    }
}

/// Emits CSS `text-shadow` passes in reverse author order behind a glyph run, tagged as
/// pagination/decorative artifacts so PDF/UA screen readers never duplicate shadowed text.
fn emit_text_shadows(run: &ShapedGlyphRun, run_x: Pt, base_y: Pt, out: &mut Vec<DrawCommand>) {
    let shadow_tag = FragmentTag::Artifact(ArtifactKind::Layout);
    for shadow in run.text_shadows.iter().rev() {
        let base_color = shadow.color.unwrap_or(run.color);
        if base_color.a == 0 {
            continue;
        }
        let ox = run_x.raw() + shadow.offset_x.raw();
        let oy = base_y.raw() + shadow.offset_y.raw();
        let blur = shadow.blur_radius.raw().max(0.0);

        if blur <= 0.25 {
            let mut srun = run.clone();
            srun.color = base_color;
            srun.cmyk_color = None;
            srun.text_shadows.clear();
            srun.decorations = RunDecorations::default();
            srun.link_href = None;
            srun.struct_node = None;
            srun.link_struct_node = None;
            out.push(DrawCommand::DrawGlyphRun {
                x: Pt(ox),
                y: Pt(oy),
                run: srun,
                tag: shadow_tag,
            });
        } else {
            // Pure-vector soft halo: outer 8-point ring + softer core pass.
            let ring_r = (blur * 0.45).min(6.0);
            let ring_alpha = ((f32::from(base_color.a) * 0.14).round() as u8).max(1);
            let core_alpha = ((f32::from(base_color.a) * 0.35).round() as u8).max(1);
            let diag = ring_r * std::f32::consts::FRAC_1_SQRT_2;
            let offsets = [
                (ring_r, 0.0),
                (-ring_r, 0.0),
                (0.0, ring_r),
                (0.0, -ring_r),
                (diag, diag),
                (-diag, diag),
                (diag, -diag),
                (-diag, -diag),
            ];
            let mut template = run.clone();
            template.cmyk_color = None;
            template.text_shadows.clear();
            template.decorations = RunDecorations::default();
            template.link_href = None;
            template.struct_node = None;
            template.link_struct_node = None;

            template.color = Color::rgba(base_color.r, base_color.g, base_color.b, ring_alpha);
            for (dx, dy) in offsets {
                out.push(DrawCommand::DrawGlyphRun {
                    x: Pt(ox + dx),
                    y: Pt(oy + dy),
                    run: template.clone(),
                    tag: shadow_tag,
                });
            }
            template.color = Color::rgba(base_color.r, base_color.g, base_color.b, core_alpha);
            out.push(DrawCommand::DrawGlyphRun {
                x: Pt(ox),
                y: Pt(oy),
                run: template,
                tag: shadow_tag,
            });
        }
    }
}

fn emit_prepress_marks(trim: Rect, bleed: f32, marks: PageMarks, out: &mut Vec<DrawCommand>) {
    if marks.is_none() {
        return;
    }
    let tag = FragmentTag::Artifact(ArtifactKind::PaginationOther);
    // Registration black (100% CMYK in standard PDF; falls back to sRGB black in PDF/A).
    let reg_cmyk = Some(CmykColor::new(1.0, 1.0, 1.0, 1.0));
    let stroke_w = Pt(0.25);
    let x0 = trim.x.raw();
    let y0 = trim.y.raw();
    let x1 = x0 + trim.width.raw();
    let y1 = y0 + trim.height.raw();
    let gap = bleed + 3.0;
    let available = x0.min(y0);
    let len = (available - gap - 2.0).clamp(4.0, 14.0);

    if marks.crop {
        let lines = [
            // Top-left corner
            (x0 - gap - len, y0, x0 - gap, y0),
            (x0, y0 - gap - len, x0, y0 - gap),
            // Top-right corner
            (x1 + gap, y0, x1 + gap + len, y0),
            (x1, y0 - gap - len, x1, y0 - gap),
            // Bottom-left corner
            (x0 - gap - len, y1, x0 - gap, y1),
            (x0, y1 + gap, x0, y1 + gap + len),
            // Bottom-right corner
            (x1 + gap, y1, x1 + gap + len, y1),
            (x1, y1 + gap, x1, y1 + gap + len),
        ];
        out.push(DrawCommand::SetActiveCmyk(reg_cmyk));
        for (lx1, ly1, lx2, ly2) in lines {
            out.push(DrawCommand::StrokeLine {
                x1: Pt(lx1),
                y1: Pt(ly1),
                x2: Pt(lx2),
                y2: Pt(ly2),
                width: stroke_w,
                style: BorderStyle::Solid,
                color: Color::BLACK,
                tag,
            });
        }
        out.push(DrawCommand::SetActiveCmyk(None));
    }

    if marks.cross {
        let mid_x = x0 + trim.width.raw() * 0.5;
        let mid_y = y0 + trim.height.raw() * 0.5;
        let offset = (bleed + 9.0).min((available - 6.0).max(6.0));
        let centers = [
            (mid_x, y0 - offset),
            (mid_x, y1 + offset),
            (x0 - offset, mid_y),
            (x1 + offset, mid_y),
        ];
        let r = 3.5_f32;
        let arm = 5.5_f32;
        out.push(DrawCommand::SetActiveCmyk(reg_cmyk));
        for (cx, cy) in centers {
            out.push(DrawCommand::StrokeRoundedRect {
                rect: Rect {
                    x: Pt(cx - r),
                    y: Pt(cy - r),
                    width: Pt(r * 2.0),
                    height: Pt(r * 2.0),
                },
                radii: CornerRadii::uniform(Pt(r)),
                width: stroke_w,
                style: BorderStyle::Solid,
                color: Color::BLACK,
                tag,
            });
            out.push(DrawCommand::StrokeLine {
                x1: Pt(cx - arm),
                y1: Pt(cy),
                x2: Pt(cx + arm),
                y2: Pt(cy),
                width: stroke_w,
                style: BorderStyle::Solid,
                color: Color::BLACK,
                tag,
            });
            out.push(DrawCommand::StrokeLine {
                x1: Pt(cx),
                y1: Pt(cy - arm),
                x2: Pt(cx),
                y2: Pt(cy + arm),
                width: stroke_w,
                style: BorderStyle::Solid,
                color: Color::BLACK,
                tag,
            });
        }
        out.push(DrawCommand::SetActiveCmyk(None));
    }
}

fn emit_outline(
    rect: Rect,
    side: BorderSide,
    offset: Pt,
    base_radii: CornerRadii,
    cmyk: Option<CmykColor>,
    tag: FragmentTag,
    out: &mut Vec<DrawCommand>,
) {
    let w = side.effective_width().raw();
    if w <= 0.0
        || side.color.a == 0
        || matches!(side.style, BorderStyle::None | BorderStyle::Hidden)
    {
        return;
    }
    let off = offset.raw();
    let expand = off + w * 0.5;
    let stroke_rect = Rect {
        x: Pt(rect.x.raw() - expand),
        y: Pt(rect.y.raw() - expand),
        width: Pt((rect.width.raw() + 2.0 * expand).max(0.0)),
        height: Pt((rect.height.raw() + 2.0 * expand).max(0.0)),
    };
    if stroke_rect.width.raw() <= 0.0 || stroke_rect.height.raw() <= 0.0 {
        return;
    }
    let adjust_radius = |r: Pt, d: f32| {
        if r.raw() > 0.0 {
            Pt((r.raw() + d).max(0.0))
        } else {
            Pt::ZERO
        }
    };
    let radii = CornerRadii {
        top_left: adjust_radius(base_radii.top_left, expand),
        top_right: adjust_radius(base_radii.top_right, expand),
        bottom_right: adjust_radius(base_radii.bottom_right, expand),
        bottom_left: adjust_radius(base_radii.bottom_left, expand),
    };

    if matches!(side.style, BorderStyle::Double) && w >= 2.25 {
        let stripe = w / 3.0;
        let delta = w / 3.0;
        let inner = Rect {
            x: Pt(stroke_rect.x.raw() + delta),
            y: Pt(stroke_rect.y.raw() + delta),
            width: Pt((stroke_rect.width.raw() - 2.0 * delta).max(0.0)),
            height: Pt((stroke_rect.height.raw() - 2.0 * delta).max(0.0)),
        };
        let outer = Rect {
            x: Pt(stroke_rect.x.raw() - delta),
            y: Pt(stroke_rect.y.raw() - delta),
            width: Pt((stroke_rect.width.raw() + 2.0 * delta).max(0.0)),
            height: Pt((stroke_rect.height.raw() + 2.0 * delta).max(0.0)),
        };
        let outer_radii = CornerRadii {
            top_left: adjust_radius(radii.top_left, delta),
            top_right: adjust_radius(radii.top_right, delta),
            bottom_right: adjust_radius(radii.bottom_right, delta),
            bottom_left: adjust_radius(radii.bottom_left, delta),
        };
        let inner_radii = CornerRadii {
            top_left: adjust_radius(radii.top_left, -delta),
            top_right: adjust_radius(radii.top_right, -delta),
            bottom_right: adjust_radius(radii.bottom_right, -delta),
            bottom_left: adjust_radius(radii.bottom_left, -delta),
        };
        if cmyk.is_some() {
            out.push(DrawCommand::SetActiveCmyk(cmyk));
        }
        out.push(DrawCommand::StrokeRoundedRect {
            rect: outer,
            radii: outer_radii,
            width: Pt(stripe),
            style: BorderStyle::Solid,
            color: side.color,
            tag,
        });
        out.push(DrawCommand::StrokeRoundedRect {
            rect: inner,
            radii: inner_radii,
            width: Pt(stripe),
            style: BorderStyle::Solid,
            color: side.color,
            tag,
        });
        if cmyk.is_some() {
            out.push(DrawCommand::SetActiveCmyk(None));
        }
        return;
    }

    push_with_cmyk(
        out,
        cmyk,
        DrawCommand::StrokeRoundedRect {
            rect: stroke_rect,
            radii,
            width: Pt(w),
            style: side.style,
            color: side.color,
            tag,
        },
    );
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

// ---------------------------------------------------------------------------
// Text Decorations
// ---------------------------------------------------------------------------

fn emit_text_decoration_line(
    run_x: Pt,
    baseline_y: Pt,
    advance: Pt,
    dec: RunDecorationLine,
    tag: FragmentTag,
    out: &mut Vec<DrawCommand>,
) {
    if dec.color.a == 0 || dec.thickness.raw() <= 0.0 || advance.raw() <= 0.0 {
        return;
    }
    let x1 = run_x.raw();
    let x2 = x1 + advance.raw();
    let cy = baseline_y.raw() + dec.y_offset.raw();
    let t = dec.thickness.raw();

    match dec.style {
        TextDecorationStyle::Solid => {
            out.push(DrawCommand::FillRect {
                rect: Rect {
                    x: Pt(x1),
                    y: Pt(cy - t * 0.5),
                    width: advance,
                    height: Pt(t),
                },
                color: dec.color,
                tag,
            });
        }
        TextDecorationStyle::Double => {
            let line_t = (t * 0.75).max(0.4);
            let gap = (line_t * 1.1).max(0.6);
            out.push(DrawCommand::FillRect {
                rect: Rect {
                    x: Pt(x1),
                    y: Pt(cy - gap * 0.5 - line_t),
                    width: advance,
                    height: Pt(line_t),
                },
                color: dec.color,
                tag,
            });
            out.push(DrawCommand::FillRect {
                rect: Rect {
                    x: Pt(x1),
                    y: Pt(cy + gap * 0.5),
                    width: advance,
                    height: Pt(line_t),
                },
                color: dec.color,
                tag,
            });
        }
        TextDecorationStyle::Dashed => {
            out.push(DrawCommand::StrokeLine {
                x1: Pt(x1),
                y1: Pt(cy),
                x2: Pt(x2),
                y2: Pt(cy),
                width: Pt(t),
                style: BorderStyle::Dashed,
                color: dec.color,
                tag,
            });
        }
        TextDecorationStyle::Dotted => {
            out.push(DrawCommand::StrokeLine {
                x1: Pt(x1),
                y1: Pt(cy),
                x2: Pt(x2),
                y2: Pt(cy),
                width: Pt(t),
                style: BorderStyle::Dotted,
                color: dec.color,
                tag,
            });
        }
        TextDecorationStyle::Wavy => {
            out.push(DrawCommand::StrokeWavyLine {
                x1: Pt(x1),
                y1: Pt(cy),
                x2: Pt(x2),
                width: Pt(t),
                color: dec.color,
                tag,
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Box Shadows (Outset & Inset, Crisp & Layered Vector Blur)
// ---------------------------------------------------------------------------

fn expand_rect(rect: Rect, delta: f32) -> Rect {
    Rect {
        x: Pt(rect.x.raw() - delta),
        y: Pt(rect.y.raw() - delta),
        width: Pt((rect.width.raw() + 2.0 * delta).max(0.0)),
        height: Pt((rect.height.raw() + 2.0 * delta).max(0.0)),
    }
}

fn adjust_radii(radii: CornerRadii, delta: f32) -> CornerRadii {
    let adj = |r: Pt| {
        if delta > 0.0 && r.raw() <= 0.0 {
            Pt(delta.max(0.0))
        } else if r.raw() <= 0.0 {
            Pt::ZERO
        } else {
            Pt((r.raw() + delta).max(0.0))
        }
    };
    CornerRadii {
        top_left: adj(radii.top_left),
        top_right: adj(radii.top_right),
        bottom_right: adj(radii.bottom_right),
        bottom_left: adj(radii.bottom_left),
    }
}

fn union_rect(a: Rect, b: Rect) -> Rect {
    let min_x = a.x.raw().min(b.x.raw());
    let min_y = a.y.raw().min(b.y.raw());
    let max_x = (a.x.raw() + a.width.raw()).max(b.x.raw() + b.width.raw());
    let max_y = (a.y.raw() + a.height.raw()).max(b.y.raw() + b.height.raw());
    Rect {
        x: Pt(min_x),
        y: Pt(min_y),
        width: Pt((max_x - min_x).max(0.0)),
        height: Pt((max_y - min_y).max(0.0)),
    }
}

fn emit_outset_shadows(
    rect: Rect,
    radii: CornerRadii,
    shadows: &[BoxShadow],
    tag: FragmentTag,
    out: &mut Vec<DrawCommand>,
) {
    for shadow in shadows.iter().rev() {
        if shadow.inset || shadow.color.a == 0 {
            continue;
        }
        let spread = shadow.spread_radius.raw();
        let blur = shadow.blur_radius.raw().max(0.0);
        let shifted = Rect {
            x: Pt(rect.x.raw() + shadow.offset_x.raw()),
            y: Pt(rect.y.raw() + shadow.offset_y.raw()),
            width: rect.width,
            height: rect.height,
        };
        let base_rect = expand_rect(shifted, spread);
        if base_rect.width.raw() + blur * 2.0 <= 0.0 || base_rect.height.raw() + blur * 2.0 <= 0.0 {
            continue;
        }

        let outer_extent = expand_rect(base_rect, blur + 2.0);
        let clip_bounds = expand_rect(union_rect(rect, outer_extent), 2.0);
        out.push(DrawCommand::PushClipOut {
            bounds: clip_bounds,
            hole_rect: rect,
            hole_radii: radii,
        });

        let base_radii = adjust_radii(radii, spread);
        if blur <= 0.1 {
            if base_radii.is_zero() {
                out.push(DrawCommand::FillRect {
                    rect: base_rect,
                    color: shadow.color,
                    tag,
                });
            } else {
                out.push(DrawCommand::FillRoundedRect {
                    rect: base_rect,
                    radii: base_radii,
                    color: shadow.color,
                    tag,
                });
            }
        } else {
            // Layered concentric shells approximating Gaussian blur falloff in pure vector PDF.
            let steps = (blur * 0.75).ceil().clamp(6.0, 14.0) as usize;
            let target_alpha = f32::from(shadow.color.a) / 255.0;
            // Solve 1 - (1 - a)^steps == target_alpha so core opacity matches `shadow.color.a`.
            let step_alpha = 1.0 - (1.0 - target_alpha).powf(1.0 / (steps as f32));
            let a_u8 = (step_alpha * 255.0).round().clamp(1.0, 255.0) as u8;
            let layer_color = Color::rgba(shadow.color.r, shadow.color.g, shadow.color.b, a_u8);

            for i in 0..steps {
                // `t` goes from 1.0 (outermost soft edge) down to -0.35 (innermost core).
                let frac = (i as f32) / ((steps - 1).max(1) as f32);
                let delta = blur * (1.0 - frac * 1.35);
                let shell_rect = expand_rect(base_rect, delta);
                if shell_rect.width.raw() <= 0.0 || shell_rect.height.raw() <= 0.0 {
                    continue;
                }
                let shell_radii = adjust_radii(base_radii, delta);
                if shell_radii.is_zero() {
                    out.push(DrawCommand::FillRect {
                        rect: shell_rect,
                        color: layer_color,
                        tag,
                    });
                } else {
                    out.push(DrawCommand::FillRoundedRect {
                        rect: shell_rect,
                        radii: shell_radii,
                        color: layer_color,
                        tag,
                    });
                }
            }
        }

        out.push(DrawCommand::PopClip);
    }
}

fn emit_inset_shadows(
    rect: Rect,
    borders: Borders,
    radii: CornerRadii,
    shadows: &[BoxShadow],
    tag: FragmentTag,
    out: &mut Vec<DrawCommand>,
) {
    let has_inset = shadows.iter().any(|s| s.inset && s.color.a > 0);
    if !has_inset {
        return;
    }

    let bw = borders.widths();
    let pad_rect = Rect {
        x: Pt(rect.x.raw() + bw.left.raw()),
        y: Pt(rect.y.raw() + bw.top.raw()),
        width: Pt((rect.width.raw() - bw.horizontal().raw()).max(0.0)),
        height: Pt((rect.height.raw() - bw.vertical().raw()).max(0.0)),
    };
    if pad_rect.width.raw() <= 0.0 || pad_rect.height.raw() <= 0.0 {
        return;
    }
    let pad_radii = CornerRadii {
        top_left: Pt((radii.top_left.raw() - bw.left.raw().max(bw.top.raw())).max(0.0)),
        top_right: Pt((radii.top_right.raw() - bw.right.raw().max(bw.top.raw())).max(0.0)),
        bottom_right: Pt((radii.bottom_right.raw() - bw.right.raw().max(bw.bottom.raw())).max(0.0)),
        bottom_left: Pt((radii.bottom_left.raw() - bw.left.raw().max(bw.bottom.raw())).max(0.0)),
    };

    out.push(DrawCommand::PushClip {
        rect: pad_rect,
        radii: pad_radii,
    });

    for shadow in shadows.iter().rev() {
        if !shadow.inset || shadow.color.a == 0 {
            continue;
        }
        let spread = shadow.spread_radius.raw();
        let blur = shadow.blur_radius.raw().max(0.0);
        let shifted = Rect {
            x: Pt(pad_rect.x.raw() + shadow.offset_x.raw()),
            y: Pt(pad_rect.y.raw() + shadow.offset_y.raw()),
            width: pad_rect.width,
            height: pad_rect.height,
        };
        let outer_bounds = expand_rect(union_rect(pad_rect, shifted), blur + spread.abs() + 4.0);

        if blur <= 0.1 {
            let inner = expand_rect(shifted, -spread);
            let inner_radii = adjust_radii(pad_radii, -spread);
            out.push(DrawCommand::FillRoundedRing {
                outer_rect: outer_bounds,
                outer_radii: CornerRadii::default(),
                inner_rect: inner,
                inner_radii,
                color: shadow.color,
                tag,
            });
        } else {
            let steps = (blur * 0.75).ceil().clamp(6.0, 14.0) as usize;
            let target_alpha = f32::from(shadow.color.a) / 255.0;
            let step_alpha = 1.0 - (1.0 - target_alpha).powf(1.0 / (steps as f32));
            let a_u8 = (step_alpha * 255.0).round().clamp(1.0, 255.0) as u8;
            let layer_color = Color::rgba(shadow.color.r, shadow.color.g, shadow.color.b, a_u8);

            for i in 0..steps {
                let frac = (i as f32) / ((steps - 1).max(1) as f32);
                let shrink = spread + blur * (1.0 - frac * 1.35);
                let inner = expand_rect(shifted, -shrink);
                let inner_radii = adjust_radii(pad_radii, -shrink);
                out.push(DrawCommand::FillRoundedRing {
                    outer_rect: outer_bounds,
                    outer_radii: CornerRadii::default(),
                    inner_rect: inner,
                    inner_radii,
                    color: layer_color,
                    tag,
                });
            }
        }
    }

    out.push(DrawCommand::PopClip);
}

// ---------------------------------------------------------------------------
// Background Images & Gradients
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_lines)]
fn emit_background_layer(
    rect: Rect,
    radii: CornerRadii,
    layer: &ResolvedBackgroundLayer,
    tag: FragmentTag,
    out: &mut Vec<DrawCommand>,
) {
    let w = rect.width.raw();
    let h = rect.height.raw();
    if w <= 0.0 || h <= 0.0 {
        return;
    }

    match layer {
        ResolvedBackgroundLayer::LinearGradient {
            direction,
            stops,
            repeating,
        } => {
            let angle_rad = match *direction {
                GradientDirection::Angle(deg) => deg.to_radians(),
                GradientDirection::ToCorner(hs, vs) => {
                    // CSS Images 3 §3.2.1 magic corner gradient line: perpendicular to corner diagonal.
                    let dx = match hs {
                        HorizontalSide::Right => h,
                        HorizontalSide::Left => -h,
                    };
                    let dy = match vs {
                        VerticalSide::Top => -w,
                        VerticalSide::Bottom => w,
                    };
                    // Convert screen vector (dx, dy) to CSS bearing angle (0 = up, 90 = right).
                    dx.atan2(-dy)
                }
            };
            // CSS bearing: 0rad = up (0, -1), pi/2 = right (1, 0), pi = down (0, 1).
            let ux = angle_rad.sin();
            let uy = -angle_rad.cos();
            let grad_len = (w * ux.abs() + h * uy.abs()).max(1e-3);
            let cx = rect.x.raw() + w * 0.5;
            let cy = rect.y.raw() + h * 0.5;
            let half = grad_len * 0.5;
            let x1 = cx - ux * half;
            let y1 = cy - uy * half;
            let x2 = cx + ux * half;
            let y2 = cy + uy * half;

            let (norm_stops, gx1, gy1, gx2, gy2) =
                normalize_linear_stops(stops, grad_len, x1, y1, x2, y2, *repeating);
            if norm_stops.len() >= 2 {
                out.push(DrawCommand::FillLinearGradient {
                    rect,
                    radii,
                    x1: Pt(gx1),
                    y1: Pt(gy1),
                    x2: Pt(gx2),
                    y2: Pt(gy2),
                    stops: norm_stops,
                    repeating: *repeating,
                    tag,
                });
            }
        }
        ResolvedBackgroundLayer::RadialGradient {
            shape,
            size,
            position,
            stops,
            repeating,
        } => {
            let cx = rect.x.raw() + position.x.resolve(rect.width).raw();
            let cy = rect.y.raw() + position.y.resolve(rect.height).raw();
            let (rx, ry) = resolve_radial_radii(rect, cx, cy, *shape, *size);
            let ref_len = rx.max(ry).max(1e-3);
            let norm_stops = normalize_stops(stops, ref_len);
            if norm_stops.len() >= 2 && rx > 0.0 && ry > 0.0 {
                out.push(DrawCommand::FillRadialGradient {
                    rect,
                    radii,
                    cx: Pt(cx),
                    cy: Pt(cy),
                    rx: Pt(rx),
                    ry: Pt(ry),
                    stops: norm_stops,
                    repeating: *repeating,
                    tag,
                });
            }
        }
        ResolvedBackgroundLayer::ConicGradient {
            from_angle,
            position,
            stops,
            repeating,
        } => {
            let cx = rect.x.raw() + position.x.resolve(rect.width).raw();
            let cy = rect.y.raw() + position.y.resolve(rect.height).raw();
            let norm_stops = normalize_stops(stops, 100.0);
            if norm_stops.len() >= 2 {
                out.push(DrawCommand::FillConicGradient {
                    rect,
                    radii,
                    cx: Pt(cx),
                    cy: Pt(cy),
                    start_angle_deg: *from_angle,
                    stops: norm_stops,
                    repeating: *repeating,
                    tag,
                });
            }
        }
        ResolvedBackgroundLayer::Image {
            source,
            natural_width,
            natural_height,
            size,
            position,
            repeat,
        } => {
            emit_background_image(
                rect,
                radii,
                source,
                *natural_width,
                *natural_height,
                *size,
                *position,
                *repeat,
                tag,
                out,
            );
        }
    }
}

fn normalize_linear_stops(
    stops: &[GradientStop],
    grad_len: f32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    repeating: bool,
) -> (Vec<(f32, Color)>, f32, f32, f32, f32) {
    let raw = normalize_stops_unclamped(stops, grad_len);
    if !repeating || raw.len() < 2 {
        let clamped: Vec<(f32, Color)> = raw
            .into_iter()
            .map(|(p, c)| (p.clamp(0.0, 1.0), c))
            .collect();
        return (clamped, x1, y1, x2, y2);
    }
    let first = raw[0].0;
    let last = raw[raw.len() - 1].0;
    let span = last - first;
    if span <= 1e-4 {
        let clamped: Vec<(f32, Color)> = raw
            .into_iter()
            .map(|(p, c)| (p.clamp(0.0, 1.0), c))
            .collect();
        return (clamped, x1, y1, x2, y2);
    }
    let dx = x2 - x1;
    let dy = y2 - y1;
    let nx1 = x1 + dx * first;
    let ny1 = y1 + dy * first;
    let nx2 = x1 + dx * last;
    let ny2 = y1 + dy * last;
    let rescaled = raw
        .into_iter()
        .map(|(p, c)| (((p - first) / span).clamp(0.0, 1.0), c))
        .collect();
    (rescaled, nx1, ny1, nx2, ny2)
}

fn normalize_stops(stops: &[GradientStop], ref_len: f32) -> Vec<(f32, Color)> {
    normalize_stops_unclamped(stops, ref_len)
        .into_iter()
        .map(|(p, c)| (p.clamp(0.0, 1.0), c))
        .collect()
}

fn normalize_stops_unclamped(stops: &[GradientStop], ref_len: f32) -> Vec<(f32, Color)> {
    if stops.len() < 2 {
        return Vec::new();
    }
    let mut positions: Vec<Option<f32>> = stops
        .iter()
        .map(|s| {
            s.position.map(|lp| match lp {
                charta_css::LengthOrPercent::Percent(p) => p / 100.0,
                charta_css::LengthOrPercent::Length(pt) => {
                    if ref_len > 0.0 {
                        pt.raw() / ref_len
                    } else {
                        0.0
                    }
                }
            })
        })
        .collect();

    if positions[0].is_none() {
        positions[0] = Some(0.0);
    }
    let last_idx = positions.len() - 1;
    if positions[last_idx].is_none() {
        positions[last_idx] = Some(1.0);
    }

    // Ensure non-decreasing specified stops per CSS Images 3 §3.4.3.
    let mut running_max = positions[0].unwrap_or(0.0);
    for slot in &mut positions {
        if let Some(p) = *slot {
            if p < running_max {
                *slot = Some(running_max);
            } else {
                running_max = p;
            }
        }
    }

    // Linearly interpolate any unspecified intermediate stops.
    let mut i = 0;
    while i < positions.len() {
        if positions[i].is_none() {
            let start_idx = i - 1;
            let start_val = positions[start_idx].unwrap_or(0.0);
            let mut end_idx = i + 1;
            while end_idx < positions.len() && positions[end_idx].is_none() {
                end_idx += 1;
            }
            let end_val = positions[end_idx].unwrap_or(1.0);
            let count = (end_idx - start_idx) as f32;
            for (offset, slot) in positions[(start_idx + 1)..end_idx].iter_mut().enumerate() {
                let t = ((offset + 1) as f32) / count;
                *slot = Some(start_val + (end_val - start_val) * t);
            }
            i = end_idx;
        } else {
            i += 1;
        }
    }

    positions
        .into_iter()
        .zip(stops.iter())
        .map(|(p, s)| (p.unwrap_or(0.0), s.color))
        .collect()
}

fn resolve_radial_radii(
    rect: Rect,
    cx: f32,
    cy: f32,
    shape: RadialShape,
    size: RadialSize,
) -> (f32, f32) {
    let left = (cx - rect.x.raw()).abs();
    let right = (rect.x.raw() + rect.width.raw() - cx).abs();
    let top = (cy - rect.y.raw()).abs();
    let bottom = (rect.y.raw() + rect.height.raw() - cy).abs();

    let min_x = left.min(right);
    let max_x = left.max(right);
    let min_y = top.min(bottom);
    let max_y = top.max(bottom);

    match size {
        RadialSize::Explicit(a, b) => {
            let rx = a.resolve(rect.width).raw().max(0.0);
            let ry = match b {
                Some(v) => v.resolve(rect.height).raw().max(0.0),
                None => rx,
            };
            (rx, ry)
        }
        RadialSize::ClosestSide => match shape {
            RadialShape::Circle => {
                let r = min_x.min(min_y);
                (r, r)
            }
            RadialShape::Ellipse => (min_x, min_y),
        },
        RadialSize::FarthestSide => match shape {
            RadialShape::Circle => {
                let r = max_x.max(max_y);
                (r, r)
            }
            RadialShape::Ellipse => (max_x, max_y),
        },
        RadialSize::ClosestCorner => match shape {
            RadialShape::Circle => {
                let r = min_x.hypot(min_y);
                (r, r)
            }
            RadialShape::Ellipse => {
                let scale = std::f32::consts::SQRT_2;
                (min_x * scale, min_y * scale)
            }
        },
        RadialSize::FarthestCorner => match shape {
            RadialShape::Circle => {
                let r = max_x.hypot(max_y);
                (r, r)
            }
            RadialShape::Ellipse => {
                let scale = std::f32::consts::SQRT_2;
                (max_x * scale, max_y * scale)
            }
        },
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn emit_background_image(
    rect: Rect,
    radii: CornerRadii,
    source: &ImageSource,
    natural_w: Pt,
    natural_h: Pt,
    size: BackgroundSize,
    position: BackgroundPosition,
    repeat: BackgroundRepeat,
    tag: FragmentTag,
    out: &mut Vec<DrawCommand>,
) {
    let bw = rect.width.raw();
    let bh = rect.height.raw();
    let nw = natural_w.raw().max(1.0);
    let nh = natural_h.raw().max(1.0);
    let ratio = nw / nh;

    let (tile_w, tile_h) = match size {
        BackgroundSize::Auto => (nw, nh),
        BackgroundSize::Cover => {
            let s = (bw / nw).max(bh / nh);
            (nw * s, nh * s)
        }
        BackgroundSize::Contain => {
            let s = (bw / nw).min(bh / nh);
            (nw * s, nh * s)
        }
        BackgroundSize::Explicit(w_opt, h_opt) => match (w_opt, h_opt) {
            (Some(w_lp), Some(h_lp)) => (
                w_lp.resolve(rect.width).raw().max(1.0),
                h_lp.resolve(rect.height).raw().max(1.0),
            ),
            (Some(w_lp), None) => {
                let tw = w_lp.resolve(rect.width).raw().max(1.0);
                (tw, (tw / ratio).max(1.0))
            }
            (None, Some(h_lp)) => {
                let th = h_lp.resolve(rect.height).raw().max(1.0);
                ((th * ratio).max(1.0), th)
            }
            (None, None) => (nw, nh),
        },
    };

    if tile_w <= 0.0 || tile_h <= 0.0 {
        return;
    }

    // CSS `background-position` percentage aligns `p%` of image to `p%` of container.
    let anchor_x = rect.x.raw()
        + match position.x {
            charta_css::LengthOrPercent::Percent(p) => (bw - tile_w) * (p / 100.0),
            charta_css::LengthOrPercent::Length(pt) => pt.raw(),
        };
    let anchor_y = rect.y.raw()
        + match position.y {
            charta_css::LengthOrPercent::Percent(p) => (bh - tile_h) * (p / 100.0),
            charta_css::LengthOrPercent::Length(pt) => pt.raw(),
        };

    let repeat_x = matches!(repeat, BackgroundRepeat::Repeat | BackgroundRepeat::RepeatX);
    let repeat_y = matches!(repeat, BackgroundRepeat::Repeat | BackgroundRepeat::RepeatY);

    let start_x = if repeat_x {
        let mut x = anchor_x;
        while x > rect.x.raw() {
            x -= tile_w;
        }
        x
    } else {
        anchor_x
    };
    let start_y = if repeat_y {
        let mut y = anchor_y;
        while y > rect.y.raw() {
            y -= tile_h;
        }
        y
    } else {
        anchor_y
    };

    let end_x = rect.x.raw() + bw;
    let end_y = rect.y.raw() + bh;

    out.push(DrawCommand::PushClip { rect, radii });

    let mut y = start_y;
    let mut rows = 0_usize;
    while rows < MAX_BG_TILES_PER_AXIS {
        let mut x = start_x;
        let mut cols = 0_usize;
        while cols < MAX_BG_TILES_PER_AXIS {
            out.push(DrawCommand::DrawImage {
                rect: Rect {
                    x: Pt(x),
                    y: Pt(y),
                    width: Pt(tile_w),
                    height: Pt(tile_h),
                },
                clip_rect: None,
                source: source.clone(),
                tag,
            });
            cols += 1;
            if !repeat_x {
                break;
            }
            x += tile_w;
            if x >= end_x {
                break;
            }
        }
        rows += 1;
        if !repeat_y {
            break;
        }
        y += tile_h;
        if y >= end_y {
            break;
        }
    }

    out.push(DrawCommand::PopClip);
}

// ---------------------------------------------------------------------------
// Borders
// ---------------------------------------------------------------------------

fn emit_box_borders_with_cmyk(
    rect: Rect,
    borders: Borders,
    radii: CornerRadii,
    cmyk: BorderCmykColors,
    tag: FragmentTag,
    out: &mut Vec<DrawCommand>,
) {
    if !radii.is_zero()
        && borders.top == borders.right
        && borders.right == borders.bottom
        && borders.bottom == borders.left
        && cmyk.top == cmyk.right
        && cmyk.right == cmyk.bottom
        && cmyk.bottom == cmyk.left
    {
        let side = borders.top;
        let bw = side.effective_width().raw();
        if bw > 0.0 && side.color.a > 0 && rect.width.raw() > bw && rect.height.raw() > bw {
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
            push_with_cmyk(
                out,
                cmyk.top,
                DrawCommand::StrokeRoundedRect {
                    rect: inset_rect,
                    radii: inset_radii,
                    width: Pt(bw),
                    style: side.style,
                    color: side.color,
                    tag,
                },
            );
            return;
        }
    }
    emit_borders_with_cmyk(rect, borders, cmyk, tag, out);
}

fn emit_borders_with_cmyk(
    rect: Rect,
    borders: Borders,
    cmyk: BorderCmykColors,
    tag: FragmentTag,
    out: &mut Vec<DrawCommand>,
) {
    let x = rect.x.raw();
    let y = rect.y.raw();
    let w = rect.width.raw();
    let h = rect.height.raw();

    if w <= 0.0 || h <= 0.0 {
        return;
    }

    if let Some(c) = cmyk.top {
        out.push(DrawCommand::SetActiveCmyk(Some(c)));
        emit_horizontal_border(x, y, w, borders.top, true, tag, out);
        out.push(DrawCommand::SetActiveCmyk(None));
    } else {
        emit_horizontal_border(x, y, w, borders.top, true, tag, out);
    }
    if let Some(c) = cmyk.bottom {
        out.push(DrawCommand::SetActiveCmyk(Some(c)));
        emit_horizontal_border(x, y + h, w, borders.bottom, false, tag, out);
        out.push(DrawCommand::SetActiveCmyk(None));
    } else {
        emit_horizontal_border(x, y + h, w, borders.bottom, false, tag, out);
    }
    if let Some(c) = cmyk.left {
        out.push(DrawCommand::SetActiveCmyk(Some(c)));
        emit_vertical_border(x, y, h, borders.left, true, tag, out);
        out.push(DrawCommand::SetActiveCmyk(None));
    } else {
        emit_vertical_border(x, y, h, borders.left, true, tag, out);
    }
    if let Some(c) = cmyk.right {
        out.push(DrawCommand::SetActiveCmyk(Some(c)));
        emit_vertical_border(x + w, y, h, borders.right, false, tag, out);
        out.push(DrawCommand::SetActiveCmyk(None));
    } else {
        emit_vertical_border(x + w, y, h, borders.right, false, tag, out);
    }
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
            prepress: charta_layout::PrepressSettings::default(),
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
                    background_layers: Vec::new(),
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
                    box_shadows: Vec::new(),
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

    #[test]
    #[allow(clippy::too_many_lines)]
    fn paints_gradients_shadows_decorations_and_state_stack() {
        use charta_css::{GradientStop, LengthOrPercent};
        use charta_layout::Fragment;

        let page = PageFragment {
            page_number: 1,
            page_name: None,
            is_blank: false,
            style: PageStyle::default(),
            prepress: charta_layout::PrepressSettings::default(),
            links: Vec::new(),
            fragments: vec![
                Fragment {
                    rect: Rect {
                        x: Pt(10.0),
                        y: Pt(10.0),
                        width: Pt(120.0),
                        height: Pt(60.0),
                    },
                    kind: FragmentKind::PushTransform([1.0, 0.0, 0.0, 1.0, 5.0, 5.0]),
                    tag: FragmentTag::None,
                },
                Fragment {
                    rect: Rect {
                        x: Pt(10.0),
                        y: Pt(10.0),
                        width: Pt(120.0),
                        height: Pt(60.0),
                    },
                    kind: FragmentKind::PushOpacity(0.5),
                    tag: FragmentTag::None,
                },
                Fragment {
                    rect: Rect {
                        x: Pt(10.0),
                        y: Pt(10.0),
                        width: Pt(120.0),
                        height: Pt(60.0),
                    },
                    kind: FragmentKind::Box {
                        background: Color::WHITE,
                        background_layers: vec![ResolvedBackgroundLayer::LinearGradient {
                            direction: GradientDirection::Angle(90.0),
                            stops: vec![
                                GradientStop {
                                    color: Color::rgb(255, 0, 0),
                                    position: None,
                                },
                                GradientStop {
                                    color: Color::rgb(0, 0, 255),
                                    position: Some(LengthOrPercent::Percent(100.0)),
                                },
                            ],
                            repeating: false,
                        }],
                        borders: Borders::default(),
                        border_radius: CornerRadii::uniform(Pt(6.0)),
                        box_shadows: vec![
                            BoxShadow {
                                inset: false,
                                offset_x: Pt(0.0),
                                offset_y: Pt(4.0),
                                blur_radius: Pt(8.0),
                                spread_radius: Pt::ZERO,
                                color: Color::rgba(0, 0, 0, 80),
                            },
                            BoxShadow {
                                inset: true,
                                offset_x: Pt(0.0),
                                offset_y: Pt(1.0),
                                blur_radius: Pt(0.0),
                                spread_radius: Pt(1.0),
                                color: Color::rgba(255, 255, 255, 128),
                            },
                        ],
                    },
                    tag: FragmentTag::None,
                },
                Fragment {
                    rect: Rect::default(),
                    kind: FragmentKind::PopOpacity,
                    tag: FragmentTag::None,
                },
                Fragment {
                    rect: Rect::default(),
                    kind: FragmentKind::PopTransform,
                    tag: FragmentTag::None,
                },
            ],
        };

        let dl = paint_page(&page);
        assert!(
            dl.commands
                .iter()
                .any(|c| matches!(c, DrawCommand::FillLinearGradient { .. }))
        );
        assert!(
            dl.commands
                .iter()
                .any(|c| matches!(c, DrawCommand::PushClipOut { .. }))
        );
        assert!(
            dl.commands
                .iter()
                .any(|c| matches!(c, DrawCommand::FillRoundedRing { .. }))
        );
        assert!(
            dl.commands
                .iter()
                .any(|c| matches!(c, DrawCommand::PushOpacity(_)))
        );
        assert!(
            dl.commands
                .iter()
                .any(|c| matches!(c, DrawCommand::PushTransform(_)))
        );
    }

    #[test]
    fn paints_double_outline_without_redundant_cmyk_and_insets_inner_radii() {
        let mut cmds = Vec::new();
        let rect = Rect {
            x: Pt(20.0),
            y: Pt(20.0),
            width: Pt(80.0),
            height: Pt(40.0),
        };
        let side = BorderSide {
            width: Pt(6.0),
            style: BorderStyle::Double,
            color: Color::rgb(15, 23, 42),
        };
        emit_outline(
            rect,
            side,
            Pt(2.0),
            CornerRadii::uniform(Pt(6.0)),
            None,
            FragmentTag::Artifact(ArtifactKind::Layout),
            &mut cmds,
        );
        assert_eq!(cmds.len(), 2, "expected 2 strokes with no SetActiveCmyk");
        let (outer_r, inner_r) = match (&cmds[0], &cmds[1]) {
            (
                DrawCommand::StrokeRoundedRect { radii: o, .. },
                DrawCommand::StrokeRoundedRect { radii: i, .. },
            ) => (o.top_left.raw(), i.top_left.raw()),
            other => panic!("unexpected outline commands: {other:?}"),
        };
        assert!(
            outer_r > inner_r,
            "outer double outline radius ({outer_r}) must exceed inner ({inner_r})"
        );
    }
}
