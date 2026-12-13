//! Block formatting context (BFC), box model, margin collapsing, and
//! fragmentation-first line-level pagination with `orphans`/`widows` and `break-*`.

use charta_css::{
    BorderSide, BorderStyle, Borders, BreakRule, Color, ComputedStyle, Display, PageStyle, Pt,
    StyleTree,
};
use charta_dom::{Document, NodeData, NodeId};
use parley::{FontContext as ParleyFontContext, LayoutContext};

use crate::inline::{InlineItem, TextBrush, shape_inline_items};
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

/// Either a nested block box or an anonymous inline formatting context.
#[derive(Debug, Clone)]
pub(crate) enum BlockChild {
    Block(BlockNode),
    Inline {
        items: Vec<InlineItem>,
        style: ComputedStyle,
    },
}

/// Builds the root block tree from `doc` and `style_tree`, skipping `display: none` subtrees.
pub(crate) fn build_block_tree(doc: &Document, style_tree: &StyleTree) -> BlockNode {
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

fn collect_node(
    doc: &Document,
    style_tree: &StyleTree,
    node_id: NodeId,
    container_style: &ComputedStyle,
    preserve_ws: bool,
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

            let child_preserve = preserve_ws || el.tag.eq_ignore_ascii_case("pre");

            if style.display == Display::Inline {
                collect_inline_subtree(
                    doc,
                    style_tree,
                    node_id,
                    child_preserve,
                    pending_inlines,
                    out_children,
                );
            } else {
                flush_inlines(pending_inlines, container_style, out_children);
                let block = build_block_element(doc, style_tree, node_id, child_preserve);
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
            pending_inlines,
            out_children,
        );
    }
}

fn build_block_element(
    doc: &Document,
    style_tree: &StyleTree,
    elem_id: NodeId,
    preserve_ws: bool,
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
struct ActiveBox {
    x: Pt,
    width: Pt,
    background: Color,
    borders: Borders,
    slice_start_y: Pt,
    fragment_index: usize,
    is_continuation: bool,
}

/// Fragmentation-first page flow cursor and container stack.
struct Paginator<'a> {
    pages: Vec<PageFragment>,
    base_page: PageStyle,
    max_pages: usize,
    cursor_y: Pt,
    pending_margin_bottom: Pt,
    page_has_content: bool,
    active_boxes: Vec<ActiveBox>,
    font_cx: &'a mut ParleyFontContext,
    layout_cx: LayoutContext<TextBrush>,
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

    fn current_page(&self) -> &PageFragment {
        self.pages
            .last()
            .expect("paginator always has at least one page")
    }

    fn current_page_mut(&mut self) -> &mut PageFragment {
        self.pages
            .last_mut()
            .expect("paginator always has at least one page")
    }

    fn content_height(&self) -> Pt {
        self.current_page().style.content_height()
    }

    fn content_origin(&self) -> (Pt, Pt) {
        let style = self.current_page().style;
        (style.margin.left, style.margin.top)
    }

    fn remaining_height(&self) -> f32 {
        (self.content_height().raw() - self.cursor_y.raw()).max(0.0)
    }

    /// Advances to a fresh page, slicing any currently open container boxes cleanly.
    fn new_page(&mut self) -> Result<(), LayoutError> {
        // Finalize open box slices on the outgoing page (bottom borders omitted on split).
        let outgoing_origin_y = self.current_page().style.margin.top;
        let outgoing_cursor = self.cursor_y;
        let page_idx = self.pages.len() - 1;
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
                },
            };
        }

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
        self.cursor_y = Pt::ZERO;
        // CSS Fragmentation Level 3: adjoined margins truncate to 0 at an unforced page break.
        self.pending_margin_bottom = Pt::ZERO;
        self.page_has_content = false;

        // Open continuation slices for every enclosing container box on the new page.
        let new_origin_y = self.base_page.margin.top;
        let new_page_idx = self.pages.len() - 1;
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
                },
            });
            active.fragment_index = frag_idx;
            active.slice_start_y = Pt::ZERO;
            active.is_continuation = true;
        }

        Ok(())
    }

    fn apply_collapsed_margin(&mut self, top_margin: Pt) {
        if !self.page_has_content && self.cursor_y.raw() == 0.0 {
            self.pending_margin_bottom = Pt::ZERO;
            return;
        }
        let gap = collapse_margins(self.pending_margin_bottom, top_margin);
        self.cursor_y = Pt(self.cursor_y.raw() + gap.raw());
        self.pending_margin_bottom = Pt::ZERO;
    }

    fn peek_collapsed_margin(&self, top_margin: Pt) -> f32 {
        if !self.page_has_content && self.cursor_y.raw() == 0.0 {
            return 0.0;
        }
        collapse_margins(self.pending_margin_bottom, top_margin).raw()
    }

    fn layout_block(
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

        let border_box_x = Pt(container_x.raw() + style.margin.left.raw());
        let border_box_width =
            Pt((container_width.raw() - style.margin.horizontal().raw()).max(1.0));
        let border_widths = style.borders.widths();
        let content_x =
            Pt(border_box_x.raw() + border_widths.left.raw() + style.padding.left.raw());
        let content_width = Pt((border_box_width.raw()
            - border_widths.horizontal().raw()
            - style.padding.horizontal().raw())
        .max(1.0));

        // Special handling for `display: table-row` preview (Milestone 3 replaces with full table engine).
        if !is_root && style.display == Display::TableRow {
            let cells: Vec<&BlockNode> = block
                .children
                .iter()
                .filter_map(|c| match c {
                    BlockChild::Block(b) => Some(b),
                    BlockChild::Inline { .. } => None,
                })
                .collect();
            if cells.len() >= 2 && content_width.raw() / (cells.len() as f32) >= 24.0 {
                return self.layout_table_row_preview(
                    block,
                    &cells,
                    border_box_x,
                    border_box_width,
                    content_x,
                    content_width,
                );
            }
        }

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

    fn open_box_slice(&mut self, x: Pt, width: Pt, style: &ComputedStyle) {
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
            },
        });
        self.active_boxes.push(ActiveBox {
            x,
            width,
            background: style.background_color,
            borders: style.borders,
            slice_start_y,
            fragment_index: frag_idx,
            is_continuation: false,
        });
    }

    fn close_box_slice(&mut self) {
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
                },
            };
        }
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
                            BlockChild::Inline { .. } => child_block.style.margin.bottom.raw(),
                        };
                        let next_min_h = match next_sibling {
                            BlockChild::Block(nb) => self.measure_min_start_height(nb, content_width),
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

    /// Lightweight horizontal multi-column preview for `<tr>` cells until Milestone 3's
    /// full table engine (`colspan`/`rowspan`, `border-collapse`, repeating `<thead>`/`<tfoot>`).
    fn layout_table_row_preview(
        &mut self,
        row: &BlockNode,
        cells: &[&BlockNode],
        border_box_x: Pt,
        border_box_width: Pt,
        content_x: Pt,
        content_width: Pt,
    ) -> Result<(), LayoutError> {
        let col_count = cells.len();
        let col_width = Pt(content_width.raw() / (col_count as f32));

        // Measure each cell's shaped lines and height.
        let mut cell_layouts: Vec<(Vec<ShapedLine>, f32)> = Vec::with_capacity(col_count);
        let mut max_cell_h = 0.0_f32;

        for cell in cells {
            let cell_bw = cell.style.borders.widths();
            let inner_w = Pt((col_width.raw()
                - cell_bw.horizontal().raw()
                - cell.style.padding.horizontal().raw())
            .max(1.0));
            let lines = self.shape_all_descendant_lines(cell, inner_w);
            let text_h: f32 = lines.iter().map(|l| l.height.raw()).sum();
            let total_h = text_h + cell_bw.vertical().raw() + cell.style.padding.vertical().raw();
            max_cell_h = max_cell_h.max(total_h);
            cell_layouts.push((lines, total_h));
        }

        let row_bw = row.style.borders.widths();
        let row_h = max_cell_h + row_bw.vertical().raw() + row.style.padding.vertical().raw();

        if self.page_has_content
            && self.peek_collapsed_margin(row.style.margin.top) + row_h > self.remaining_height()
            && row_h <= self.base_page.content_height().raw()
        {
            self.new_page()?;
        }

        self.apply_collapsed_margin(row.style.margin.top);

        let (_, origin_y) = self.content_origin();
        let row_top = Pt(origin_y.raw() + self.cursor_y.raw());

        if has_visible_box(&row.style) {
            self.current_page_mut().fragments.push(Fragment {
                rect: Rect {
                    x: border_box_x,
                    y: row_top,
                    width: border_box_width,
                    height: Pt(row_h),
                },
                kind: FragmentKind::Box {
                    background: row.style.background_color,
                    borders: row.style.borders,
                },
            });
        }

        let cell_y_top = Pt(row_top.raw() + row_bw.top.raw() + row.style.padding.top.raw());

        for (col_idx, (cell, (lines, _))) in cells.iter().zip(cell_layouts).enumerate() {
            let cell_x = Pt(content_x.raw() + (col_idx as f32) * col_width.raw());
            let cell_bw = cell.style.borders.widths();

            if has_visible_box(&cell.style) {
                self.current_page_mut().fragments.push(Fragment {
                    rect: Rect {
                        x: cell_x,
                        y: cell_y_top,
                        width: col_width,
                        height: Pt(max_cell_h),
                    },
                    kind: FragmentKind::Box {
                        background: cell.style.background_color,
                        borders: cell.style.borders,
                    },
                });
            }

            let text_x = Pt(cell_x.raw() + cell_bw.left.raw() + cell.style.padding.left.raw());
            let inner_w = Pt((col_width.raw()
                - cell_bw.horizontal().raw()
                - cell.style.padding.horizontal().raw())
            .max(1.0));
            let mut line_y = cell_y_top.raw() + cell_bw.top.raw() + cell.style.padding.top.raw();

            for line in lines {
                self.current_page_mut().fragments.push(Fragment {
                    rect: Rect {
                        x: text_x,
                        y: Pt(line_y),
                        width: inner_w,
                        height: line.height,
                    },
                    kind: FragmentKind::TextLine {
                        runs: line.runs,
                        baseline: line.baseline,
                    },
                });
                line_y += line.height.raw();
            }
        }

        self.cursor_y = Pt(self.cursor_y.raw() + row_h);
        self.page_has_content = true;
        self.pending_margin_bottom =
            collapse_margins(self.pending_margin_bottom, row.style.margin.bottom);
        Ok(())
    }

    fn shape_all_descendant_lines(&mut self, block: &BlockNode, width: Pt) -> Vec<ShapedLine> {
        let mut out = Vec::new();
        for child in &block.children {
            match child {
                BlockChild::Inline { items, style } => {
                    out.extend(shape_inline_items(
                        items,
                        style,
                        width,
                        self.font_cx,
                        &mut self.layout_cx,
                    ));
                }
                BlockChild::Block(b) => {
                    let bw = b.style.borders.widths();
                    let inner_w = Pt((width.raw()
                        - b.style.margin.horizontal().raw()
                        - bw.horizontal().raw()
                        - b.style.padding.horizontal().raw())
                    .max(1.0));
                    out.extend(self.shape_all_descendant_lines(b, inner_w));
                }
            }
        }
        out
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
) -> Result<LayoutDocument, LayoutError> {
    let root = build_block_tree(doc, style_tree);
    let mut paginator = Paginator::new(style_tree.page, style_tree.first_page, max_pages, font_cx)?;

    let (origin_x, _) = paginator.content_origin();
    let content_w = paginator.current_page().style.content_width();
    paginator.layout_block(&root, origin_x, content_w, true)?;

    Ok(LayoutDocument {
        pages: paginator.pages,
    })
}

fn has_visible_box(style: &ComputedStyle) -> bool {
    if style.background_color.a > 0 {
        return true;
    }
    let sides = [
        style.borders.top,
        style.borders.right,
        style.borders.bottom,
        style.borders.left,
    ];
    sides
        .iter()
        .any(|s| s.style != BorderStyle::None && s.width.raw() > 0.0 && s.color.a > 0)
}

fn collapse_margins(a: Pt, b: Pt) -> Pt {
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
