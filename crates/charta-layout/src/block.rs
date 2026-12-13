//! Block formatting context (BFC), box model, margin collapsing, and
//! fragmentation-first line-level pagination with `orphans`/`widows` and `break-*`.

use std::path::Path;

use charta_css::{
    BorderSide, BorderStyle, Borders, BoxSizing, BreakRule, Color, ComputedStyle, CornerRadii,
    Display, PageStyle, Pt, SizeValue, StyleTree,
};
use charta_dom::{Document, NodeData, NodeId};
use parley::{FontContext as ParleyFontContext, LayoutContext};

use crate::inline::{InlineItem, TextBrush, shape_inline_items};
use crate::media::{
    ReplacedNode, build_img_node, build_svg_node, compute_object_fit, resolve_replaced_content_size,
};
use crate::table::{
    TableNode, build_table_node, layout_table_paginated, measure_table_height,
    measure_table_min_start_height,
};
use crate::taffy_layout::{
    FlexGridNode, build_flex_grid_node, is_flex_or_grid, layout_flex_grid_paginated,
    measure_flex_grid_height, measure_flex_grid_min_start_height,
};
use crate::{
    Fragment, FragmentKind, LayoutDocument, LayoutError, PageFragment, Rect, ShapedLine,
};

/// A block-level layout box built from the DOM and resolved [`StyleTree`].
#[derive(Debug, Clone)]
pub(crate) struct BlockNode {
    pub style: ComputedStyle,
    pub is_hr: bool,
    pub children: Vec<BlockChild>,
}

/// Either a nested block box, a flex/grid container, an HTML table, a replaced image/SVG,
/// or an anonymous inline formatting context.
#[derive(Debug, Clone)]
pub(crate) enum BlockChild {
    Block(BlockNode),
    FlexGrid(Box<FlexGridNode>),
    Table(TableNode),
    Replaced(ReplacedNode),
    Inline {
        items: Vec<InlineItem>,
        style: ComputedStyle,
    },
}

/// Builds the root block tree from `doc` and `style_tree`, skipping `display: none` subtrees.
pub(crate) fn build_block_tree(
    doc: &Document,
    style_tree: &StyleTree,
    base_dir: Option<&Path>,
) -> BlockNode {
    let start = doc.body().unwrap_or_else(|| doc.root());
    let root_style = style_tree.get(start).clone();
    let mut children = Vec::new();
    let mut pending_inlines = Vec::new();

    for child_id in doc.children(start) {
        collect_node(
            doc,
            style_tree,
            child_id,
            &root_style,
            false,
            base_dir,
            &mut pending_inlines,
            &mut children,
        );
    }
    flush_inlines(&mut pending_inlines, &root_style, &mut children);

    BlockNode {
        style: root_style,
        is_hr: false,
        children,
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn collect_node(
    doc: &Document,
    style_tree: &StyleTree,
    node_id: NodeId,
    container_style: &ComputedStyle,
    preserve_ws: bool,
    base_dir: Option<&Path>,
    pending_inlines: &mut Vec<InlineItem>,
    out_children: &mut Vec<BlockChild>,
) {
    let style = style_tree.get(node_id);
    match &doc.get(node_id).data {
        NodeData::Element(el) => {
            if style.display == Display::None {
                return;
            }
            if el.tag.eq_ignore_ascii_case("br") {
                pending_inlines.push(InlineItem::LineBreak {
                    style: style.clone(),
                });
                return;
            }
            if el.tag.eq_ignore_ascii_case("hr") {
                flush_inlines(pending_inlines, container_style, out_children);
                let mut hr_style = style.clone();
                if hr_style.borders.top.style == BorderStyle::None
                    && hr_style.borders.bottom.style == BorderStyle::None
                {
                    hr_style.borders.top = BorderSide {
                        width: Pt(0.75),
                        style: BorderStyle::Solid,
                        color: Color::rgb(156, 163, 175),
                    };
                }
                if hr_style.margin.top.raw() == 0.0 && hr_style.margin.bottom.raw() == 0.0 {
                    hr_style.margin.top = Pt(6.0);
                    hr_style.margin.bottom = Pt(6.0);
                }
                out_children.push(BlockChild::Block(BlockNode {
                    style: hr_style,
                    is_hr: true,
                    children: Vec::new(),
                }));
                return;
            }
            if el.tag.eq_ignore_ascii_case("img") {
                flush_inlines(pending_inlines, container_style, out_children);
                if let Some(replaced) = build_img_node(doc, style_tree, node_id, base_dir) {
                    out_children.push(BlockChild::Replaced(replaced));
                }
                return;
            }
            if el.tag.eq_ignore_ascii_case("svg") {
                flush_inlines(pending_inlines, container_style, out_children);
                if let Some(replaced) = build_svg_node(doc, style_tree, node_id) {
                    out_children.push(BlockChild::Replaced(replaced));
                }
                return;
            }

            let child_preserve = preserve_ws || el.tag.eq_ignore_ascii_case("pre");

            if style.display == Display::Inline {
                collect_inline_subtree(
                    doc,
                    style_tree,
                    node_id,
                    child_preserve,
                    base_dir,
                    pending_inlines,
                    out_children,
                );
            } else if is_flex_or_grid(style.display) {
                flush_inlines(pending_inlines, container_style, out_children);
                let fg = build_flex_grid_node(doc, style_tree, node_id, child_preserve, base_dir);
                out_children.push(BlockChild::FlexGrid(Box::new(fg)));
            } else if style.display == Display::Table {
                flush_inlines(pending_inlines, container_style, out_children);
                let table = build_table_node(doc, style_tree, node_id, child_preserve, base_dir);
                out_children.push(BlockChild::Table(table));
            } else {
                flush_inlines(pending_inlines, container_style, out_children);
                let block = build_block_element(doc, style_tree, node_id, child_preserve, base_dir);
                out_children.push(BlockChild::Block(block));
            }
        }
        NodeData::Text(raw) => {
            if !raw.is_empty() {
                pending_inlines.push(InlineItem::Text {
                    text: raw.clone(),
                    style: style.clone(),
                    preserve_whitespace: preserve_ws,
                });
            }
        }
        NodeData::Document | NodeData::DocumentFragment => {
            for child_id in doc.children(node_id) {
                collect_node(
                    doc,
                    style_tree,
                    child_id,
                    container_style,
                    preserve_ws,
                    base_dir,
                    pending_inlines,
                    out_children,
                );
            }
        }
        NodeData::Doctype { .. }
        | NodeData::Comment(_)
        | NodeData::ProcessingInstruction { .. } => {}
    }
}

fn collect_inline_subtree(
    doc: &Document,
    style_tree: &StyleTree,
    elem_id: NodeId,
    preserve_ws: bool,
    base_dir: Option<&Path>,
    pending_inlines: &mut Vec<InlineItem>,
    out_children: &mut Vec<BlockChild>,
) {
    let elem_style = style_tree.get(elem_id);
    for child_id in doc.children(elem_id) {
        collect_node(
            doc,
            style_tree,
            child_id,
            elem_style,
            preserve_ws,
            base_dir,
            pending_inlines,
            out_children,
        );
    }
}

pub(crate) fn build_block_element(
    doc: &Document,
    style_tree: &StyleTree,
    elem_id: NodeId,
    preserve_ws: bool,
    base_dir: Option<&Path>,
) -> BlockNode {
    let style = style_tree.get(elem_id).clone();
    let mut children = Vec::new();
    let mut pending_inlines = Vec::new();

    if style.display == Display::ListItem {
        pending_inlines.push(InlineItem::Text {
            text: String::from("\u{2022} "),
            style: style.clone(),
            preserve_whitespace: true,
        });
    }

    for child_id in doc.children(elem_id) {
        collect_node(
            doc,
            style_tree,
            child_id,
            &style,
            preserve_ws,
            base_dir,
            &mut pending_inlines,
            &mut children,
        );
    }
    flush_inlines(&mut pending_inlines, &style, &mut children);

    BlockNode {
        style,
        is_hr: false,
        children,
    }
}

fn flush_inlines(
    pending: &mut Vec<InlineItem>,
    block_style: &ComputedStyle,
    out_children: &mut Vec<BlockChild>,
) {
    if pending.is_empty() {
        return;
    }
    let has_meaningful_content = pending.iter().any(|item| match item {
        InlineItem::LineBreak { .. } => true,
        InlineItem::Text {
            text,
            preserve_whitespace,
            ..
        } => *preserve_whitespace || !text.trim().is_empty(),
    });
    if has_meaningful_content {
        out_children.push(BlockChild::Inline {
            items: std::mem::take(pending),
            style: block_style.clone(),
        });
    } else {
        pending.clear();
    }
}

/// Active container box being sliced across one or more pages.
pub(crate) struct ActiveBox {
    x: Pt,
    width: Pt,
    background: Color,
    borders: Borders,
    border_radius: CornerRadii,
    slice_start_y: Pt,
    fragment_index: usize,
    is_continuation: bool,
}

/// Fragmentation-first page flow cursor and container stack.
pub(crate) struct Paginator<'a> {
    pub(crate) pages: Vec<PageFragment>,
    current_page_idx: usize,
    pub(crate) base_page: PageStyle,
    max_pages: usize,
    pub(crate) cursor_y: Pt,
    pub(crate) pending_margin_bottom: Pt,
    pub(crate) page_has_content: bool,
    pub(crate) active_boxes: Vec<ActiveBox>,
    pub(crate) font_cx: &'a mut ParleyFontContext,
    pub(crate) layout_cx: LayoutContext<TextBrush>,
}

impl<'a> Paginator<'a> {
    fn new(
        base_page: PageStyle,
        first_page: Option<PageStyle>,
        max_pages: usize,
        font_cx: &'a mut ParleyFontContext,
    ) -> Result<Self, LayoutError> {
        if max_pages == 0 {
            return Err(LayoutError::PageBudgetExceeded { limit: 0 });
        }
        let page_1_style = first_page.unwrap_or(base_page);
        Ok(Self {
            pages: vec![PageFragment {
                page_number: 1,
                style: page_1_style,
                fragments: Vec::new(),
            }],
            current_page_idx: 0,
            base_page,
            max_pages,
            cursor_y: Pt::ZERO,
            pending_margin_bottom: Pt::ZERO,
            page_has_content: false,
            active_boxes: Vec::new(),
            font_cx,
            layout_cx: LayoutContext::new(),
        })
    }

    pub(crate) const fn current_page_index(&self) -> usize {
        self.current_page_idx
    }

    pub(crate) fn set_cursor(&mut self, page_idx: usize, cursor_y: Pt, page_has_content: bool) {
        self.current_page_idx = page_idx.min(self.pages.len().saturating_sub(1));
        self.cursor_y = cursor_y;
        self.pending_margin_bottom = Pt::ZERO;
        self.page_has_content = page_has_content;
    }

    /// Finalizes `saved_boxes` across a multi-column band spanning `start_page..=end_page`
    /// and restores them into `self.active_boxes` positioned at `end_page`.
    pub(crate) fn restore_boxes_after_band(
        &mut self,
        mut saved_boxes: Vec<ActiveBox>,
        start_page: usize,
        end_page: usize,
    ) {
        if end_page > start_page {
            let start_origin_y = self.pages[start_page].style.margin.top;
            let start_content_h = self.pages[start_page].style.content_height();
            for active in &saved_boxes {
                let slice_height = Pt((start_content_h.raw() - active.slice_start_y.raw()).max(0.0));
                let borders = Borders {
                    top: if active.is_continuation {
                        BorderSide::default()
                    } else {
                        active.borders.top
                    },
                    right: active.borders.right,
                    bottom: BorderSide::default(),
                    left: active.borders.left,
                };
                let radii = CornerRadii {
                    top_left: if active.is_continuation {
                        Pt::ZERO
                    } else {
                        active.border_radius.top_left
                    },
                    top_right: if active.is_continuation {
                        Pt::ZERO
                    } else {
                        active.border_radius.top_right
                    },
                    bottom_right: Pt::ZERO,
                    bottom_left: Pt::ZERO,
                };
                self.pages[start_page].fragments[active.fragment_index] = Fragment {
                    rect: Rect {
                        x: active.x,
                        y: Pt(start_origin_y.raw() + active.slice_start_y.raw()),
                        width: active.width,
                        height: slice_height,
                    },
                    kind: FragmentKind::Box {
                        background: active.background,
                        borders,
                        border_radius: radii,
                    },
                };
            }

            for page in &mut self.pages[(start_page + 1)..end_page] {
                let mid_origin_y = page.style.margin.top;
                let mid_h = page.style.content_height();
                for (insert_idx, active) in saved_boxes.iter().enumerate() {
                    let borders = Borders {
                        top: BorderSide::default(),
                        right: active.borders.right,
                        bottom: BorderSide::default(),
                        left: active.borders.left,
                    };
                    page.fragments.insert(
                        insert_idx,
                        Fragment {
                            rect: Rect {
                                x: active.x,
                                y: mid_origin_y,
                                width: active.width,
                                height: mid_h,
                            },
                            kind: FragmentKind::Box {
                                background: active.background,
                                borders,
                                border_radius: CornerRadii::default(),
                            },
                        },
                    );
                }
            }

            let end_origin_y = self.pages[end_page].style.margin.top;
            for (insert_idx, active) in saved_boxes.iter_mut().enumerate() {
                self.pages[end_page].fragments.insert(
                    insert_idx,
                    Fragment {
                        rect: Rect {
                            x: active.x,
                            y: end_origin_y,
                            width: active.width,
                            height: Pt::ZERO,
                        },
                        kind: FragmentKind::Box {
                            background: active.background,
                            borders: Borders::default(),
                            border_radius: CornerRadii::default(),
                        },
                    },
                );
                active.fragment_index = insert_idx;
                active.slice_start_y = Pt::ZERO;
                active.is_continuation = true;
            }
        }
        self.active_boxes = saved_boxes;
    }

    pub(crate) fn current_page(&self) -> &PageFragment {
        &self.pages[self.current_page_idx]
    }

    pub(crate) fn current_page_mut(&mut self) -> &mut PageFragment {
        &mut self.pages[self.current_page_idx]
    }

    fn content_height(&self) -> Pt {
        self.current_page().style.content_height()
    }

    pub(crate) fn content_origin(&self) -> (Pt, Pt) {
        let style = self.current_page().style;
        (style.margin.left, style.margin.top)
    }

    pub(crate) fn remaining_height(&self) -> f32 {
        (self.content_height().raw() - self.cursor_y.raw()).max(0.0)
    }

    /// Advances to a fresh page (or reuses an already-allocated next page during multi-column flow),
    /// slicing any currently open container boxes cleanly.
    pub(crate) fn new_page(&mut self) -> Result<(), LayoutError> {
        // Finalize open box slices on the outgoing page (bottom borders omitted on split).
        let outgoing_origin_y = self.current_page().style.margin.top;
        let outgoing_cursor = self.cursor_y;
        let page_idx = self.current_page_idx;
        for active in &self.active_boxes {
            let slice_height = Pt((outgoing_cursor.raw() - active.slice_start_y.raw()).max(0.0));
            let borders = Borders {
                top: if active.is_continuation {
                    BorderSide::default()
                } else {
                    active.borders.top
                },
                right: active.borders.right,
                bottom: BorderSide::default(),
                left: active.borders.left,
            };
            let radii = CornerRadii {
                top_left: if active.is_continuation {
                    Pt::ZERO
                } else {
                    active.border_radius.top_left
                },
                top_right: if active.is_continuation {
                    Pt::ZERO
                } else {
                    active.border_radius.top_right
                },
                bottom_right: Pt::ZERO,
                bottom_left: Pt::ZERO,
            };
            self.pages[page_idx].fragments[active.fragment_index] = Fragment {
                rect: Rect {
                    x: active.x,
                    y: Pt(outgoing_origin_y.raw() + active.slice_start_y.raw()),
                    width: active.width,
                    height: slice_height,
                },
                kind: FragmentKind::Box {
                    background: active.background,
                    borders,
                    border_radius: radii,
                },
            };
        }

        if self.current_page_idx + 1 < self.pages.len() {
            self.current_page_idx += 1;
        } else {
            if self.pages.len() >= self.max_pages {
                return Err(LayoutError::PageBudgetExceeded {
                    limit: self.max_pages,
                });
            }

            let next_page_num = self.pages.len() + 1;
            self.pages.push(PageFragment {
                page_number: next_page_num,
                style: self.base_page,
                fragments: Vec::new(),
            });
            self.current_page_idx = self.pages.len() - 1;
        }

        self.cursor_y = Pt::ZERO;
        // CSS Fragmentation Level 3: adjoined margins truncate to 0 at an unforced page break.
        self.pending_margin_bottom = Pt::ZERO;
        self.page_has_content = false;

        // Open continuation slices for every enclosing container box on the new page.
        let new_origin_y = self.pages[self.current_page_idx].style.margin.top;
        let new_page_idx = self.current_page_idx;
        for active in &mut self.active_boxes {
            let frag_idx = self.pages[new_page_idx].fragments.len();
            self.pages[new_page_idx].fragments.push(Fragment {
                rect: Rect {
                    x: active.x,
                    y: new_origin_y,
                    width: active.width,
                    height: Pt::ZERO,
                },
                kind: FragmentKind::Box {
                    background: active.background,
                    borders: Borders::default(),
                    border_radius: CornerRadii::default(),
                },
            });
            active.fragment_index = frag_idx;
            active.slice_start_y = Pt::ZERO;
            active.is_continuation = true;
        }

        Ok(())
    }

    pub(crate) fn apply_collapsed_margin(&mut self, top_margin: Pt) {
        if !self.page_has_content && self.cursor_y.raw() == 0.0 {
            self.pending_margin_bottom = Pt::ZERO;
            return;
        }
        let gap = collapse_margins(self.pending_margin_bottom, top_margin);
        self.cursor_y = Pt(self.cursor_y.raw() + gap.raw());
        self.pending_margin_bottom = Pt::ZERO;
    }

    pub(crate) fn peek_collapsed_margin(&self, top_margin: Pt) -> f32 {
        if !self.page_has_content && self.cursor_y.raw() == 0.0 {
            return 0.0;
        }
        collapse_margins(self.pending_margin_bottom, top_margin).raw()
    }

    pub(crate) fn layout_block(
        &mut self,
        block: &BlockNode,
        container_x: Pt,
        container_width: Pt,
        is_root: bool,
    ) -> Result<(), LayoutError> {
        let style = &block.style;

        // Honor `break-before: always` (skip if already at the top of a fresh page).
        if !is_root && style.break_before == BreakRule::Always && self.page_has_content {
            self.new_page()?;
        }

        let border_widths = style.borders.widths();
        let h_chrome = border_widths.horizontal().raw() + style.padding.horizontal().raw();
        let avail_border_box =
            (container_width.raw() - style.margin.horizontal().raw()).max(1.0);
        let mut border_box_w = if !is_root
            && let Some(spec_w) = style.width.resolve(container_width)
        {
            let raw = match style.box_sizing {
                BoxSizing::BorderBox => spec_w.raw(),
                BoxSizing::ContentBox => spec_w.raw() + h_chrome,
            };
            raw.min(avail_border_box).max(1.0)
        } else {
            avail_border_box
        };
        if !is_root
            && let Some(max_w) = style.max_width.resolve(container_width)
        {
            let cap = match style.box_sizing {
                BoxSizing::BorderBox => max_w.raw(),
                BoxSizing::ContentBox => max_w.raw() + h_chrome,
            };
            border_box_w = border_box_w.min(cap.max(1.0));
        }
        let border_box_width = Pt(border_box_w);
        let border_box_x = if !is_root && style.margin_left_auto && style.margin_right_auto {
            Pt(container_x.raw() + ((container_width.raw() - border_box_width.raw()).max(0.0)) * 0.5)
        } else if !is_root && style.margin_left_auto {
            let right_edge = container_x.raw() + container_width.raw() - style.margin.right.raw();
            Pt((right_edge - border_box_width.raw()).max(container_x.raw()))
        } else {
            Pt(container_x.raw() + style.margin.left.raw())
        };
        let content_x =
            Pt(border_box_x.raw() + border_widths.left.raw() + style.padding.left.raw());
        let content_width = Pt((border_box_width.raw()
            - border_widths.horizontal().raw()
            - style.padding.horizontal().raw())
        .max(1.0));

        // Check `break-inside: avoid` or minimum starting height to avoid empty slivers.
        if !is_root && self.page_has_content {
            let margin_gap = self.peek_collapsed_margin(style.margin.top);
            let remaining = self.remaining_height();
            let page_h = self.base_page.content_height().raw();

            if style.break_inside == BreakRule::Avoid {
                let full_h = self.measure_block_height(block, container_width);
                if margin_gap + full_h > remaining && full_h <= page_h {
                    self.new_page()?;
                }
            } else {
                let min_start = self.measure_min_start_height(block, container_width);
                if min_start > 0.0 && margin_gap + min_start > remaining && min_start <= page_h {
                    self.new_page()?;
                }
            }
        }

        if !is_root {
            self.apply_collapsed_margin(style.margin.top);
        }

        let has_box_chrome = has_visible_box(style);
        let top_chrome = border_widths.top.raw() + style.padding.top.raw();
        let bottom_chrome = border_widths.bottom.raw() + style.padding.bottom.raw();

        if has_box_chrome {
            self.open_box_slice(border_box_x, border_box_width, style);
        }

        if top_chrome > 0.0 {
            self.cursor_y = Pt(self.cursor_y.raw() + top_chrome);
            self.pending_margin_bottom = Pt::ZERO;
            self.page_has_content = true;
        }

        if block.is_hr {
            self.cursor_y = Pt(self.cursor_y.raw() + 1.0);
            self.page_has_content = true;
        } else {
            self.layout_children(&block.children, content_x, content_width)?;
        }

        // Flush any trailing child margin inside a box that has bottom padding or border.
        if bottom_chrome > 0.0 {
            if self.pending_margin_bottom.raw() > 0.0 {
                self.cursor_y = Pt(self.cursor_y.raw() + self.pending_margin_bottom.raw());
                self.pending_margin_bottom = Pt::ZERO;
            }
            self.cursor_y = Pt(self.cursor_y.raw() + bottom_chrome);
            self.page_has_content = true;
        }

        if has_box_chrome {
            self.close_box_slice();
        }

        if !is_root {
            self.pending_margin_bottom =
                collapse_margins(self.pending_margin_bottom, style.margin.bottom);
            if style.break_after == BreakRule::Always && self.page_has_content {
                self.new_page()?;
            }
        }

        Ok(())
    }

    pub(crate) fn open_box_slice(&mut self, x: Pt, width: Pt, style: &ComputedStyle) {
        let origin_y = self.current_page().style.margin.top;
        let slice_start_y = self.cursor_y;
        let frag_idx = self.current_page().fragments.len();
        self.current_page_mut().fragments.push(Fragment {
            rect: Rect {
                x,
                y: Pt(origin_y.raw() + slice_start_y.raw()),
                width,
                height: Pt::ZERO,
            },
            kind: FragmentKind::Box {
                background: style.background_color,
                borders: Borders::default(),
                border_radius: CornerRadii::default(),
            },
        });
        self.active_boxes.push(ActiveBox {
            x,
            width,
            background: style.background_color,
            borders: style.borders,
            border_radius: style.border_radius,
            slice_start_y,
            fragment_index: frag_idx,
            is_continuation: false,
        });
    }

    pub(crate) fn close_box_slice(&mut self) {
        if let Some(active) = self.active_boxes.pop() {
            let origin_y = self.current_page().style.margin.top;
            let slice_height = Pt((self.cursor_y.raw() - active.slice_start_y.raw()).max(0.0));
            let borders = Borders {
                top: if active.is_continuation {
                    BorderSide::default()
                } else {
                    active.borders.top
                },
                right: active.borders.right,
                bottom: active.borders.bottom,
                left: active.borders.left,
            };
            let radii = CornerRadii {
                top_left: if active.is_continuation {
                    Pt::ZERO
                } else {
                    active.border_radius.top_left
                },
                top_right: if active.is_continuation {
                    Pt::ZERO
                } else {
                    active.border_radius.top_right
                },
                bottom_right: active.border_radius.bottom_right,
                bottom_left: active.border_radius.bottom_left,
            };
            self.current_page_mut().fragments[active.fragment_index] = Fragment {
                rect: Rect {
                    x: active.x,
                    y: Pt(origin_y.raw() + active.slice_start_y.raw()),
                    width: active.width,
                    height: slice_height,
                },
                kind: FragmentKind::Box {
                    background: active.background,
                    borders,
                    border_radius: radii,
                },
            };
        }
    }

    /// Lays out a replaced element (`<img>` or inline `<svg>`) as an atomic block-level fragment.
    pub(crate) fn layout_replaced(
        &mut self,
        replaced: &ReplacedNode,
        container_x: Pt,
        container_width: Pt,
    ) -> Result<(), LayoutError> {
        let style = &replaced.style;
        if style.break_before == BreakRule::Always && self.page_has_content {
            self.new_page()?;
        }

        let (total_h, mut frags) =
            layout_replaced_unpaginated(replaced, container_x, container_width);

        if self.page_has_content {
            let margin_gap = self.peek_collapsed_margin(style.margin.top);
            let page_h = self.base_page.content_height().raw();
            if margin_gap + total_h > self.remaining_height() + 0.05 && total_h <= page_h + 0.05 {
                self.new_page()?;
            }
        }

        self.apply_collapsed_margin(style.margin.top);
        let (_, origin_y) = self.content_origin();
        let top_y = origin_y.raw() + self.cursor_y.raw();
        crate::table::translate_fragments(&mut frags, 0.0, top_y);
        self.current_page_mut().fragments.extend(frags);
        self.cursor_y = Pt(self.cursor_y.raw() + total_h);
        self.page_has_content = true;
        self.pending_margin_bottom =
            collapse_margins(self.pending_margin_bottom, style.margin.bottom);

        if style.break_after == BreakRule::Always && self.page_has_content {
            self.new_page()?;
        }
        Ok(())
    }

    fn layout_children(
        &mut self,
        children: &[BlockChild],
        content_x: Pt,
        content_width: Pt,
    ) -> Result<(), LayoutError> {
        for (i, child) in children.iter().enumerate() {
            match child {
                BlockChild::Block(child_block) => {
                    // Honor `break-after: avoid` (keep headings attached to their following sibling).
                    if child_block.style.break_after == BreakRule::Avoid
                        && self.page_has_content
                        && let Some(next_sibling) = children.get(i + 1)
                    {
                        let margin_gap = self.peek_collapsed_margin(child_block.style.margin.top);
                        let this_h = self.measure_block_height(child_block, content_width);
                        let next_margin = match next_sibling {
                            BlockChild::Block(nb) => {
                                collapse_margins(child_block.style.margin.bottom, nb.style.margin.top)
                                    .raw()
                            }
                            BlockChild::FlexGrid(nf) => {
                                collapse_margins(child_block.style.margin.bottom, nf.style.margin.top)
                                    .raw()
                            }
                            BlockChild::Table(nt) => {
                                collapse_margins(child_block.style.margin.bottom, nt.style.margin.top)
                                    .raw()
                            }
                            BlockChild::Replaced(nr) => {
                                collapse_margins(child_block.style.margin.bottom, nr.style.margin.top)
                                    .raw()
                            }
                            BlockChild::Inline { .. } => child_block.style.margin.bottom.raw(),
                        };
                        let next_min_h = match next_sibling {
                            BlockChild::Block(nb) => self.measure_min_start_height(nb, content_width),
                            BlockChild::FlexGrid(nf) => measure_flex_grid_min_start_height(
                                nf,
                                content_width,
                                self.font_cx,
                                &mut self.layout_cx,
                            ),
                            BlockChild::Table(nt) => measure_table_min_start_height(
                                nt,
                                content_width,
                                self.font_cx,
                                &mut self.layout_cx,
                            ),
                            BlockChild::Replaced(nr) => measure_replaced_height(nr, content_width),
                            BlockChild::Inline { items, style } => {
                                self.measure_inline_min_height(items, style, content_width)
                            }
                        };
                        let keep_total = margin_gap + this_h + next_margin + next_min_h;
                        let page_h = self.base_page.content_height().raw();
                        if keep_total > self.remaining_height() && keep_total <= page_h {
                            self.new_page()?;
                        }
                    }

                    self.layout_block(child_block, content_x, content_width, false)?;
                }
                BlockChild::FlexGrid(fg_node) => {
                    layout_flex_grid_paginated(self, fg_node, content_x, content_width)?;
                }
                BlockChild::Table(table_node) => {
                    layout_table_paginated(self, table_node, content_x, content_width)?;
                }
                BlockChild::Replaced(replaced_node) => {
                    self.layout_replaced(replaced_node, content_x, content_width)?;
                }
                BlockChild::Inline { items, style } => {
                    self.layout_inline_block(items, style, content_x, content_width)?;
                }
            }
        }
        Ok(())
    }

    fn layout_inline_block(
        &mut self,
        items: &[InlineItem],
        style: &ComputedStyle,
        content_x: Pt,
        content_width: Pt,
    ) -> Result<(), LayoutError> {
        let lines = shape_inline_items(
            items,
            style,
            content_width,
            self.font_cx,
            &mut self.layout_cx,
        );
        if lines.is_empty() {
            return Ok(());
        }

        // Flush any preceding block's bottom margin before placing inline lines.
        if self.pending_margin_bottom.raw() > 0.0 && self.page_has_content {
            self.cursor_y = Pt(self.cursor_y.raw() + self.pending_margin_bottom.raw());
            self.pending_margin_bottom = Pt::ZERO;
        }

        let orphans = usize::from(style.orphans.max(1));
        let widows = usize::from(style.widows.max(1));

        let mut idx = 0;
        while idx < lines.len() {
            let remaining_lines = lines.len() - idx;
            let remaining_h = self.remaining_height();
            let fit_count = count_fitting_lines(&lines[idx..], remaining_h);

            if fit_count == remaining_lines {
                self.place_lines(&lines[idx..], content_x, content_width);
                break;
            }

            // Need to split or push to the next page, honoring `orphans` and `widows`.
            let take = if fit_count < orphans {
                if self.page_has_content {
                    self.new_page()?;
                    continue;
                }
                // Empty page: guarantee monotonic progress even for oversized lines.
                fit_count.max(1)
            } else {
                let leftover = remaining_lines - fit_count;
                if leftover < widows {
                    let adjusted = remaining_lines.saturating_sub(widows);
                    if adjusted >= orphans && adjusted > 0 {
                        adjusted
                    } else if self.page_has_content {
                        self.new_page()?;
                        continue;
                    } else {
                        fit_count.max(1)
                    }
                } else {
                    fit_count
                }
            };

            self.place_lines(&lines[idx..idx + take], content_x, content_width);
            idx += take;
            if idx < lines.len() {
                self.new_page()?;
            }
        }

        Ok(())
    }

    fn place_lines(&mut self, lines: &[ShapedLine], content_x: Pt, content_width: Pt) {
        let (_, origin_y) = self.content_origin();
        for line in lines {
            let line_y = Pt(origin_y.raw() + self.cursor_y.raw());
            self.current_page_mut().fragments.push(Fragment {
                rect: Rect {
                    x: content_x,
                    y: line_y,
                    width: content_width,
                    height: line.height,
                },
                kind: FragmentKind::TextLine {
                    runs: line.runs.clone(),
                    baseline: line.baseline,
                },
            });
            self.cursor_y = Pt(self.cursor_y.raw() + line.height.raw());
            self.page_has_content = true;
        }
    }

    /// Measures the full unsplit height of a block (for `break-inside: avoid` and `break-after: avoid`).
    fn measure_block_height(&mut self, block: &BlockNode, container_width: Pt) -> f32 {
        let style = &block.style;
        let bw = style.borders.widths();
        let content_width = Pt((container_width.raw()
            - style.margin.horizontal().raw()
            - bw.horizontal().raw()
            - style.padding.horizontal().raw())
        .max(1.0));

        let mut total = bw.vertical().raw() + style.padding.vertical().raw();
        if block.is_hr {
            return total + 1.0;
        }

        let mut prev_margin = Pt::ZERO;
        let mut first = true;
        for child in &block.children {
            match child {
                BlockChild::Block(cb) => {
                    if !first {
                        total += collapse_margins(prev_margin, cb.style.margin.top).raw();
                    }
                    total += self.measure_block_height(cb, content_width);
                    prev_margin = cb.style.margin.bottom;
                    first = false;
                }
                BlockChild::FlexGrid(fg) => {
                    if !first {
                        total += collapse_margins(prev_margin, fg.style.margin.top).raw();
                    }
                    total += measure_flex_grid_height(
                        fg,
                        content_width,
                        self.font_cx,
                        &mut self.layout_cx,
                    );
                    prev_margin = fg.style.margin.bottom;
                    first = false;
                }
                BlockChild::Table(tb) => {
                    if !first {
                        total += collapse_margins(prev_margin, tb.style.margin.top).raw();
                    }
                    total += measure_table_height(
                        tb,
                        content_width,
                        self.font_cx,
                        &mut self.layout_cx,
                    );
                    prev_margin = tb.style.margin.bottom;
                    first = false;
                }
                BlockChild::Replaced(rep) => {
                    if !first {
                        total += collapse_margins(prev_margin, rep.style.margin.top).raw();
                    }
                    total += measure_replaced_height(rep, content_width);
                    prev_margin = rep.style.margin.bottom;
                    first = false;
                }
                BlockChild::Inline { items, style } => {
                    if !first {
                        total += prev_margin.raw();
                    }
                    let lines = shape_inline_items(
                        items,
                        style,
                        content_width,
                        self.font_cx,
                        &mut self.layout_cx,
                    );
                    total += lines.iter().map(|l| l.height.raw()).sum::<f32>();
                    prev_margin = Pt::ZERO;
                    first = false;
                }
            }
        }
        total
    }

    /// Measures the minimum height needed to start this block without creating an empty sliver
    /// or violating `orphans` on its first inline paragraph.
    fn measure_min_start_height(&mut self, block: &BlockNode, container_width: Pt) -> f32 {
        let style = &block.style;
        let bw = style.borders.widths();
        let top_chrome = bw.top.raw() + style.padding.top.raw();
        if block.is_hr {
            return top_chrome + bw.bottom.raw() + style.padding.bottom.raw() + 1.0;
        }

        let content_width = Pt((container_width.raw()
            - style.margin.horizontal().raw()
            - bw.horizontal().raw()
            - style.padding.horizontal().raw())
        .max(1.0));

        let first_child_h = match block.children.first() {
            Some(BlockChild::Inline { items, style }) => {
                self.measure_inline_min_height(items, style, content_width)
            }
            Some(BlockChild::Block(cb)) => self.measure_min_start_height(cb, content_width),
            Some(BlockChild::FlexGrid(fg)) => measure_flex_grid_min_start_height(
                fg,
                content_width,
                self.font_cx,
                &mut self.layout_cx,
            ),
            Some(BlockChild::Table(tb)) => measure_table_min_start_height(
                tb,
                content_width,
                self.font_cx,
                &mut self.layout_cx,
            ),
            Some(BlockChild::Replaced(rep)) => measure_replaced_height(rep, content_width),
            None => bw.bottom.raw() + style.padding.bottom.raw(),
        };

        top_chrome + first_child_h
    }

    fn measure_inline_min_height(
        &mut self,
        items: &[InlineItem],
        style: &ComputedStyle,
        content_width: Pt,
    ) -> f32 {
        let lines = shape_inline_items(
            items,
            style,
            content_width,
            self.font_cx,
            &mut self.layout_cx,
        );
        if lines.is_empty() {
            return 0.0;
        }
        let orphans = usize::from(style.orphans.max(1)).min(lines.len());
        lines[..orphans].iter().map(|l| l.height.raw()).sum()
    }
}

/// Executes full fragmentation-first layout on a parsed DOM and resolved [`StyleTree`].
pub(crate) fn layout_tree(
    doc: &Document,
    style_tree: &StyleTree,
    font_cx: &mut ParleyFontContext,
    max_pages: usize,
    base_dir: Option<&Path>,
) -> Result<LayoutDocument, LayoutError> {
    let root = build_block_tree(doc, style_tree, base_dir);
    let mut paginator = Paginator::new(style_tree.page, style_tree.first_page, max_pages, font_cx)?;

    let (origin_x, _) = paginator.content_origin();
    let content_w = paginator.current_page().style.content_width();
    paginator.layout_block(&root, origin_x, content_w, true)?;

    Ok(LayoutDocument {
        pages: paginator.pages,
    })
}

/// Computes outer `(min_content, max_content)` widths of a replaced element (`<img>` / `<svg>`).
#[must_use]
pub(crate) fn measure_replaced_intrinsic_widths(replaced: &ReplacedNode) -> (f32, f32) {
    let style = &replaced.style;
    let bw = style.borders.widths();
    let chrome = style.margin.horizontal().raw()
        + bw.horizontal().raw()
        + style.padding.horizontal().raw();
    let w = match style.width {
        SizeValue::Length(pt) => match style.box_sizing {
            BoxSizing::BorderBox => pt.raw().max(0.0) + style.margin.horizontal().raw(),
            BoxSizing::ContentBox => pt.raw().max(0.0) + chrome,
        },
        SizeValue::Auto | SizeValue::Percent(_) => {
            let nat = replaced
                .attr_width
                .unwrap_or(replaced.natural_width)
                .raw()
                .max(1.0);
            nat + chrome
        }
    };
    (w, w)
}

/// Computes outer border-box height of a replaced element at `container_width`.
#[must_use]
pub(crate) fn measure_replaced_height(replaced: &ReplacedNode, container_width: Pt) -> f32 {
    let style = &replaced.style;
    let bw = style.borders.widths();
    let avail_w = Pt((container_width.raw() - style.margin.horizontal().raw()).max(1.0));
    let (_, content_h) = resolve_replaced_content_size(replaced, avail_w, None);
    content_h.raw() + bw.vertical().raw() + style.padding.vertical().raw()
}

/// Lays out a replaced element (`<img>` / `<svg>`) unpaginated at `(container_x, 0)`,
/// returning `(border_box_height, fragments)`.
#[must_use]
pub(crate) fn layout_replaced_unpaginated(
    replaced: &ReplacedNode,
    container_x: Pt,
    container_width: Pt,
) -> (f32, Vec<Fragment>) {
    let style = &replaced.style;
    let bw = style.borders.widths();
    let avail_w = Pt((container_width.raw() - style.margin.horizontal().raw()).max(1.0));
    let (content_w, content_h) = resolve_replaced_content_size(replaced, avail_w, None);
    let border_box_w = Pt(content_w.raw() + bw.horizontal().raw() + style.padding.horizontal().raw());
    let border_box_h = content_h.raw() + bw.vertical().raw() + style.padding.vertical().raw();

    let border_box_x = if style.margin_left_auto && style.margin_right_auto {
        Pt(container_x.raw() + ((container_width.raw() - border_box_w.raw()).max(0.0)) * 0.5)
    } else if style.margin_left_auto {
        let right_edge = container_x.raw() + container_width.raw() - style.margin.right.raw();
        Pt((right_edge - border_box_w.raw()).max(container_x.raw()))
    } else {
        Pt(container_x.raw() + style.margin.left.raw())
    };

    let mut out = Vec::with_capacity(2);
    if has_visible_box(style) {
        out.push(Fragment {
            rect: Rect {
                x: border_box_x,
                y: Pt::ZERO,
                width: border_box_w,
                height: Pt(border_box_h),
            },
            kind: FragmentKind::Box {
                background: style.background_color,
                borders: style.borders,
                border_radius: style.border_radius,
            },
        });
    }

    let content_rect = Rect {
        x: Pt(border_box_x.raw() + bw.left.raw() + style.padding.left.raw()),
        y: Pt(bw.top.raw() + style.padding.top.raw()),
        width: content_w,
        height: content_h,
    };
    let (draw_rect, clip_rect) = compute_object_fit(
        content_rect,
        replaced.natural_width,
        replaced.natural_height,
        replaced.style.object_fit,
    );
    out.push(Fragment {
        rect: draw_rect,
        kind: FragmentKind::Image {
            source: replaced.source.clone(),
            clip_rect,
        },
    });

    (border_box_h, out)
}

pub(crate) fn has_visible_box(style: &ComputedStyle) -> bool {
    if style.background_color.a > 0 {
        return true;
    }
    let sides = [
        style.borders.top,
        style.borders.right,
        style.borders.bottom,
        style.borders.left,
    ];
    sides.iter().any(|s| {
        !matches!(s.style, BorderStyle::None | BorderStyle::Hidden)
            && s.width.raw() > 0.0
            && s.color.a > 0
    })
}

pub(crate) fn collapse_margins(a: Pt, b: Pt) -> Pt {
    if a.raw() >= 0.0 && b.raw() >= 0.0 {
        Pt(a.raw().max(b.raw()))
    } else if a.raw() < 0.0 && b.raw() < 0.0 {
        Pt(a.raw().min(b.raw()))
    } else {
        Pt(a.raw() + b.raw())
    }
}

fn count_fitting_lines(lines: &[ShapedLine], remaining_h: f32) -> usize {
    let mut used = 0.0_f32;
    let mut count = 0;
    for line in lines {
        // Small floating-point epsilon avoids spurious breaks on exact page-height matches.
        if used + line.height.raw() <= remaining_h + 0.05 {
            used += line.height.raw();
            count += 1;
        } else {
            break;
        }
    }
    count
}
