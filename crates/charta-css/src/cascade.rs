//! CSS Cascade, inheritance, `@page` resolution, and flat-arena [`StyleTree`].

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use charta_dom::{Document, NodeData, NodeId};
use cssparser::{Parser, ParserInput};
#[cfg(feature = "parallel")]
use rayon::prelude::*;

use crate::modern::{
    BorderCmykColors, ClipCornerRadii, ClipPath, CmykColor, ColumnWidth, PageBleed, PageMarks,
    RawClipPath, RawColumnWidth, RawPageBleed, RawShapeRadius, ShapeRadius, parse_page_bleed,
    parse_page_marks,
};
use crate::parser::{
    Declaration, FontFaceRule, PageRule, Property, Stylesheet, parse_inline_declarations,
    parse_property_from_str, parse_stylesheet,
};
use crate::selector::{DomIndex, PseudoElement, Specificity};
use crate::values::{
    BorderShorthand, ColorValue, FontSizeValue, Length, LineHeightValue, MarginLength,
    RawGridTrackBreadth, RawGridTrackEntry, RawGridTrackSize, SizeLength, parse_box_shorthand,
    parse_length, parse_page_size,
};
use crate::vars::substitute_vars;
use crate::visual::{
    BackgroundImage, BackgroundPosition, BackgroundRepeat, BackgroundSize, BoxShadow, GradientStop,
    LengthOrPercent, ListStyleImage, ListStylePosition, ListStyleType, RadialSize,
    RawBackgroundImage, RawBackgroundPosition, RawBackgroundSize, RawGradientStop, RawRadialSize,
    RawTextDecorationThickness, RawTransformOp, TextDecorationStyle, TextDecorationThickness,
    TextIndent, TransformOp, TransformOrigin,
};
use crate::{
    BorderSide, BorderStyle, Borders, CalcSize, Color, ComputedStyle, ContentValue, CornerRadii,
    Direction, Display, Edges, FloatMode, GridTrackBreadth, GridTrackEntry, GridTrackSize,
    InsetValue, MarginBoxKind, PageStyle, Pt, SizeValue, UnicodeBidi,
};

/// Minimal built-in User-Agent stylesheet providing print-sane HTML defaults.
const UA_STYLESHEET_CSS: &str = r#"
head, style, script, title, meta, link, template { display: none; }
html, body, div, p, h1, h2, h3, h4, h5, h6, ul, ol, blockquote, pre, hr,
section, article, header, footer, main, nav, aside, figure, figcaption { display: block; }
li { display: list-item; }
ul, ol { margin: 6pt 0; padding-inline-start: 24pt; }
ul { list-style-type: disc; }
ul ul { list-style-type: circle; }
ul ul ul { list-style-type: square; }
ol { list-style-type: decimal; }
table { display: table; border-spacing: 2px; }
thead { display: table-header-group; vertical-align: middle; }
tbody { display: table-row-group; vertical-align: middle; }
tfoot { display: table-footer-group; vertical-align: middle; }
tr { display: table-row; vertical-align: middle; }
th, td { display: table-cell; vertical-align: middle; }
col { display: table-column; }
colgroup { display: table-column-group; }
caption { display: table-caption; text-align: center; }
img, svg { display: inline-block; }
span, a, strong, b, em, i, small, code, br, u, s, del, ins, sub, sup, label, bdi, bdo { display: inline; }
body { margin: 0; font-size: 12pt; line-height: 1.4; }
a { color: #1d4ed8; }
u, ins { text-decoration: underline; }
s, del { text-decoration: line-through; }
h1 { font-size: 24pt; font-weight: 700; margin: 12pt 0; break-after: avoid; bookmark-level: 1; }
h2 { font-size: 18pt; font-weight: 700; margin: 10pt 0; break-after: avoid; bookmark-level: 2; }
h3 { font-size: 14pt; font-weight: 700; margin: 8pt 0; break-after: avoid; bookmark-level: 3; }
h4 { font-size: 12pt; font-weight: 700; margin: 6pt 0; break-after: avoid; bookmark-level: 4; }
h5 { font-size: 10pt; font-weight: 700; margin: 4pt 0; break-after: avoid; bookmark-level: 5; }
h6 { font-size: 9pt; font-weight: 700; margin: 4pt 0; break-after: avoid; bookmark-level: 6; }
p { margin: 6pt 0; }
strong, b, th { font-weight: 700; }
th { text-align: center; }
em, i { font-style: italic; }
small { font-size: 0.833em; }
sup { font-size: 0.75em; vertical-align: super; }
sub { font-size: 0.75em; vertical-align: sub; }
code, pre { font-family: monospace; }
pre { white-space: pre; }
::footnote-call { content: counter(footnote); font-size: 0.75em; vertical-align: super; }
::footnote-marker { content: counter(footnote) ". "; }
"#;

/// Tag-bucketed rule table for either normal elements or a specific pseudo-element.
#[derive(Default)]
struct BucketSet {
    /// Rules whose selector has an explicit rightmost tag (lowercased ASCII).
    by_tag: HashMap<String, Vec<(usize, usize)>>,
    /// Rules whose selector has no rightmost tag (universal / class-only / id-only / attr-only).
    universal: Vec<(usize, usize)>,
}

impl BucketSet {
    fn is_empty(&self) -> bool {
        self.by_tag.is_empty() && self.universal.is_empty()
    }

    fn insert(&mut self, tag: Option<&str>, entry: (usize, usize)) {
        if let Some(t) = tag {
            self.by_tag
                .entry(t.to_ascii_lowercase())
                .or_default()
                .push(entry);
        } else {
            self.universal.push(entry);
        }
    }
}

/// Pre-indexed stylesheet buckets keyed by rightmost selector tag name and pseudo-element.
struct RuleIndex {
    normal: BucketSet,
    before: BucketSet,
    after: BucketSet,
    footnote_call: BucketSet,
    footnote_marker: BucketSet,
    first_letter: BucketSet,
    first_line: BucketSet,
}

impl RuleIndex {
    fn build(sheet: &Stylesheet) -> Self {
        let mut normal = BucketSet::default();
        let mut before = BucketSet::default();
        let mut after = BucketSet::default();
        let mut footnote_call = BucketSet::default();
        let mut footnote_marker = BucketSet::default();
        let mut first_letter = BucketSet::default();
        let mut first_line = BucketSet::default();

        for (rule_order, rule) in sheet.rules.iter().enumerate() {
            for (sel_idx, selector) in rule.selectors.iter().enumerate() {
                let target = match selector.pseudo_element {
                    None => &mut normal,
                    Some(PseudoElement::Before) => &mut before,
                    Some(PseudoElement::After) => &mut after,
                    Some(PseudoElement::FootnoteCall) => &mut footnote_call,
                    Some(PseudoElement::FootnoteMarker) => &mut footnote_marker,
                    Some(PseudoElement::FirstLetter) => &mut first_letter,
                    Some(PseudoElement::FirstLine) => &mut first_line,
                };
                target.insert(selector.rightmost_tag(), (rule_order, sel_idx));
            }
        }
        Self {
            normal,
            before,
            after,
            footnote_call,
            footnote_marker,
            first_letter,
            first_line,
        }
    }
}

/// Builds the CSS Cascade Level 5 total layer order from declared layer paths.
///
/// Sub-layers (`a.b`) rank strictly before direct rules in their parent (`a`),
/// and earlier siblings rank before later siblings. Lower rank = weaker normal layer
/// (and stronger `!important` layer).
fn compute_layer_ranks(declared_layers: &[String]) -> HashMap<String, usize> {
    #[derive(Default)]
    struct LayerNode {
        children: Vec<(String, usize)>,
        full_name: String,
    }

    fn dfs(
        nodes: &[LayerNode],
        idx: usize,
        out: &mut HashMap<String, usize>,
        next_rank: &mut usize,
    ) {
        for &(_, child_idx) in &nodes[idx].children {
            dfs(nodes, child_idx, out, next_rank);
        }
        if !nodes[idx].full_name.is_empty() {
            out.insert(nodes[idx].full_name.clone(), *next_rank);
            *next_rank = next_rank.saturating_add(1);
        }
    }

    if declared_layers.is_empty() {
        return HashMap::new();
    }

    let mut nodes = vec![LayerNode::default()];
    for path in declared_layers {
        let mut cursor = 0_usize;
        let mut accum = String::new();
        for seg in path.split('.') {
            if !accum.is_empty() {
                accum.push('.');
            }
            accum.push_str(seg);
            if let Some(&(_, child_idx)) = nodes[cursor].children.iter().find(|(n, _)| n == seg) {
                cursor = child_idx;
            } else {
                let new_idx = nodes.len();
                nodes.push(LayerNode {
                    children: Vec::new(),
                    full_name: accum.clone(),
                });
                nodes[cursor].children.push((seg.to_string(), new_idx));
                cursor = new_idx;
            }
        }
    }

    let mut ranks = HashMap::new();
    let mut next_rank = 0_usize;
    dfs(&nodes, 0, &mut ranks, &mut next_rank);
    ranks
}

struct CachedUaSheet {
    sheet: Stylesheet,
    index: RuleIndex,
}

fn ua_stylesheet() -> &'static CachedUaSheet {
    static UA: OnceLock<CachedUaSheet> = OnceLock::new();
    UA.get_or_init(|| {
        let sheet = parse_stylesheet(UA_STYLESHEET_CSS);
        let index = RuleIndex::build(&sheet);
        CachedUaSheet { sheet, index }
    })
}

/// Resolved style for a single generated `@page` margin box.
#[derive(Debug, Clone, PartialEq)]
pub struct MarginBoxStyle {
    pub kind: MarginBoxKind,
    pub style: ComputedStyle,
}

/// Fully cascaded `@page` properties for one physical page, including active margin boxes,
/// `@footnote` area styling, pre-press `bleed`/`marks`, and optional exact CMYK background.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPageStyle {
    pub page: PageStyle,
    pub background_color: Color,
    pub cmyk_background_color: Option<CmykColor>,
    pub bleed: PageBleed,
    pub marks: PageMarks,
    pub page_counter_reset: Option<i32>,
    pub footnote_counter_reset: Option<i32>,
    pub margin_boxes: Vec<MarginBoxStyle>,
    pub footnote_area: ComputedStyle,
}

impl ResolvedPageStyle {
    /// Looks up the cascaded style for a specific margin box, if generated (content != normal/none).
    #[must_use]
    pub fn margin_box(&self, kind: MarginBoxKind) -> Option<&MarginBoxStyle> {
        self.margin_boxes.iter().find(|mb| mb.kind == kind)
    }
}

/// Resolved styles for an entire [`Document`], stored flat and indexed by [`NodeId::index()`].
#[derive(Debug, Clone, PartialEq)]
pub struct StyleTree {
    pub page: PageStyle,
    pub first_page: Option<PageStyle>,
    default_page: PageStyle,
    page_rules: Vec<PageRule>,
    layer_ranks: HashMap<String, usize>,
    font_faces: Vec<FontFaceRule>,
    root_font_size: Pt,
    page_base_style: ComputedStyle,
    page_custom_vars: Option<Arc<HashMap<String, String>>>,
    styles: Vec<ComputedStyle>,
    before_styles: HashMap<NodeId, ComputedStyle>,
    after_styles: HashMap<NodeId, ComputedStyle>,
    footnote_call_styles: HashMap<NodeId, ComputedStyle>,
    footnote_marker_styles: HashMap<NodeId, ComputedStyle>,
    first_letter_styles: HashMap<NodeId, ComputedStyle>,
    first_line_styles: HashMap<NodeId, ComputedStyle>,
}

impl StyleTree {
    /// Returns the resolved [`ComputedStyle`] for `node_id`.
    #[must_use]
    pub fn get(&self, node_id: NodeId) -> &ComputedStyle {
        &self.styles[node_id.index()]
    }

    /// Returns the resolved `::before` pseudo-element style for `node_id`, if generated
    /// (`content` is neither `normal` nor `none`).
    #[must_use]
    pub fn before_style(&self, node_id: NodeId) -> Option<&ComputedStyle> {
        self.before_styles.get(&node_id)
    }

    /// Returns the resolved `::after` pseudo-element style for `node_id`, if generated
    /// (`content` is neither `normal` nor `none`).
    #[must_use]
    pub fn after_style(&self, node_id: NodeId) -> Option<&ComputedStyle> {
        self.after_styles.get(&node_id)
    }

    /// Returns the resolved `::footnote-call` pseudo-element style for a `float: footnote` element.
    #[must_use]
    pub fn footnote_call_style(&self, node_id: NodeId) -> Option<&ComputedStyle> {
        self.footnote_call_styles.get(&node_id)
    }

    /// Returns the resolved `::footnote-marker` pseudo-element style for a `float: footnote` element.
    #[must_use]
    pub fn footnote_marker_style(&self, node_id: NodeId) -> Option<&ComputedStyle> {
        self.footnote_marker_styles.get(&node_id)
    }

    /// Returns the resolved `::first-letter` pseudo-element style for `node_id`, if matched.
    #[must_use]
    pub fn first_letter_style(&self, node_id: NodeId) -> Option<&ComputedStyle> {
        self.first_letter_styles.get(&node_id)
    }

    /// Returns the resolved `::first-line` pseudo-element style for `node_id`, if matched.
    #[must_use]
    pub fn first_line_style(&self, node_id: NodeId) -> Option<&ComputedStyle> {
        self.first_line_styles.get(&node_id)
    }

    /// Returns the parsed `@font-face` rules collected from the document's stylesheets.
    #[must_use]
    pub fn font_faces(&self) -> &[FontFaceRule] {
        &self.font_faces
    }

    /// Returns the total number of styled nodes (matches `Document::len()`).
    #[must_use]
    pub fn len(&self) -> usize {
        self.styles.len()
    }

    /// Returns `true` if no nodes are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.styles.is_empty()
    }

    /// Resolves `@page` geometry, page-context styling, pre-press `bleed`/`marks`,
    /// `counter-reset: page`, and all generated margin boxes for a physical page
    /// `(page_number, page_name, is_blank)`.
    #[must_use]
    pub fn resolve_page(
        &self,
        page_number: usize,
        page_name: Option<&str>,
        is_blank: bool,
    ) -> ResolvedPageStyle {
        resolve_page_for(
            &self.page_rules,
            &self.layer_ranks,
            self.default_page,
            &self.page_base_style,
            self.page_custom_vars.as_ref(),
            self.root_font_size,
            page_number,
            page_name,
            is_blank,
        )
    }
}

/// Minimum DOM node count before selector matching fans out across Rayon threads.
#[cfg(feature = "parallel")]
const PARALLEL_CASCADE_THRESHOLD: usize = 256;

/// Resolves `@page` styles and cascaded [`ComputedStyle`]s for every node in `doc`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn resolve_styles(
    doc: &Document,
    author_sheet: &Stylesheet,
    default_page: PageStyle,
) -> StyleTree {
    let ua = ua_stylesheet();
    let author_index = RuleIndex::build(author_sheet);
    let layer_ranks = compute_layer_ranks(&author_sheet.layers);
    let dom_index = DomIndex::build(doc);

    let match_node = |idx: usize| -> Option<Vec<OrderedDecl<'_>>> {
        let node_id = NodeId::from_index(idx);
        match &doc.get(node_id).data {
            NodeData::Element(el) => Some(collect_matched_declarations(
                doc,
                node_id,
                &el.tag,
                el.inline_style(),
                &ua.sheet,
                &ua.index,
                author_sheet,
                &author_index,
                &layer_ranks,
                &dom_index,
            )),
            _ => None,
        }
    };

    // Match selectors for all elements (in parallel with Rayon on medium/large documents).
    #[cfg(feature = "parallel")]
    let matched_all: Vec<Option<Vec<OrderedDecl<'_>>>> = if doc.len() >= PARALLEL_CASCADE_THRESHOLD
    {
        (0..doc.len()).into_par_iter().map(match_node).collect()
    } else {
        (0..doc.len()).map(match_node).collect()
    };
    #[cfg(not(feature = "parallel"))]
    let matched_all: Vec<Option<Vec<OrderedDecl<'_>>>> = (0..doc.len()).map(match_node).collect();

    let default_root = ComputedStyle::default();
    let mut styles = vec![ComputedStyle::default(); doc.len()];
    let mut custom_vars: Vec<Option<Arc<HashMap<String, String>>>> = vec![None; doc.len()];
    let mut root_font_size = Pt(12.0);
    let mut root_vars: Option<Arc<HashMap<String, String>>> = None;

    // Pre-order traversal guarantees parents are always resolved before children.
    for node_id in doc.descendants(doc.root()) {
        let parent_idx = doc.get(node_id).parent.map(NodeId::index);
        let parent_font_size = parent_idx.map_or(default_root.font_size, |p| styles[p].font_size);
        let parent_vars = parent_idx.and_then(|p| custom_vars[p].clone());

        match &doc.get(node_id).data {
            NodeData::Element(el) => {
                let mut computed = inherit_from(parent_idx.map_or(&default_root, |p| &styles[p]));
                apply_html_bidi_and_lang_hints(el, &mut computed);
                let node_vars = if let Some(matched) = &matched_all[node_id.index()] {
                    apply_declarations(
                        &mut computed,
                        matched,
                        parent_font_size,
                        root_font_size,
                        parent_vars,
                    )
                } else {
                    parent_vars
                };

                if el.tag.eq_ignore_ascii_case("html") {
                    root_font_size = computed.font_size;
                    root_vars.clone_from(&node_vars);
                }
                styles[node_id.index()] = computed;
                custom_vars[node_id.index()] = node_vars;
            }
            NodeData::Text(_) => {
                styles[node_id.index()] =
                    inherit_from(parent_idx.map_or(&default_root, |p| &styles[p]));
                custom_vars[node_id.index()] = parent_vars;
            }
            _ => {
                styles[node_id.index()] =
                    parent_idx.map_or_else(ComputedStyle::default, |p| styles[p].clone());
                custom_vars[node_id.index()] = parent_vars;
            }
        }
    }

    let has_before = !ua.index.before.is_empty() || !author_index.before.is_empty();
    let has_after = !ua.index.after.is_empty() || !author_index.after.is_empty();
    let has_first_letter =
        !ua.index.first_letter.is_empty() || !author_index.first_letter.is_empty();
    let has_first_line = !ua.index.first_line.is_empty() || !author_index.first_line.is_empty();
    let mut before_styles: HashMap<NodeId, ComputedStyle> = HashMap::new();
    let mut after_styles: HashMap<NodeId, ComputedStyle> = HashMap::new();
    let mut footnote_call_styles: HashMap<NodeId, ComputedStyle> = HashMap::new();
    let mut footnote_marker_styles: HashMap<NodeId, ComputedStyle> = HashMap::new();
    let mut first_letter_styles: HashMap<NodeId, ComputedStyle> = HashMap::new();
    let mut first_line_styles: HashMap<NodeId, ComputedStyle> = HashMap::new();
    let empty_layers: HashMap<String, usize> = HashMap::new();

    for node_id in doc.descendants(doc.root()) {
        let NodeData::Element(el) = &doc.get(node_id).data else {
            continue;
        };
        let parent_style = &styles[node_id.index()];
        if parent_style.display == Display::None {
            continue;
        }
        let is_footnote = parent_style.float_mode == FloatMode::Footnote;
        if !has_before && !has_after && !has_first_letter && !has_first_line && !is_footnote {
            continue;
        }
        let parent_vars = custom_vars[node_id.index()].clone();

        if has_before {
            let mut decls = Vec::new();
            collect_sheet(
                doc,
                node_id,
                &el.tag,
                &ua.sheet,
                &ua.index.before,
                &empty_layers,
                &dom_index,
                true,
                &mut decls,
            );
            collect_sheet(
                doc,
                node_id,
                &el.tag,
                author_sheet,
                &author_index.before,
                &layer_ranks,
                &dom_index,
                false,
                &mut decls,
            );
            if !decls.is_empty() {
                decls.sort_by_key(|d| d.key);
                let mut ps = inherit_from(parent_style);
                ps.display = Display::Inline;
                ps.content = ContentValue::Normal;
                let _ = apply_declarations(
                    &mut ps,
                    &decls,
                    parent_style.font_size,
                    root_font_size,
                    parent_vars.clone(),
                );
                if !matches!(ps.content, ContentValue::Normal | ContentValue::None)
                    && ps.display != Display::None
                {
                    before_styles.insert(node_id, ps);
                }
            }
        }

        if has_after {
            let mut decls = Vec::new();
            collect_sheet(
                doc,
                node_id,
                &el.tag,
                &ua.sheet,
                &ua.index.after,
                &empty_layers,
                &dom_index,
                true,
                &mut decls,
            );
            collect_sheet(
                doc,
                node_id,
                &el.tag,
                author_sheet,
                &author_index.after,
                &layer_ranks,
                &dom_index,
                false,
                &mut decls,
            );
            if !decls.is_empty() {
                decls.sort_by_key(|d| d.key);
                let mut ps = inherit_from(parent_style);
                ps.display = Display::Inline;
                ps.content = ContentValue::Normal;
                let _ = apply_declarations(
                    &mut ps,
                    &decls,
                    parent_style.font_size,
                    root_font_size,
                    parent_vars.clone(),
                );
                if !matches!(ps.content, ContentValue::Normal | ContentValue::None)
                    && ps.display != Display::None
                {
                    after_styles.insert(node_id, ps);
                }
            }
        }

        if has_first_letter {
            let mut decls = Vec::new();
            collect_sheet(
                doc,
                node_id,
                &el.tag,
                &ua.sheet,
                &ua.index.first_letter,
                &empty_layers,
                &dom_index,
                true,
                &mut decls,
            );
            collect_sheet(
                doc,
                node_id,
                &el.tag,
                author_sheet,
                &author_index.first_letter,
                &layer_ranks,
                &dom_index,
                false,
                &mut decls,
            );
            if !decls.is_empty() {
                decls.sort_by_key(|d| d.key);
                let mut ps = inherit_from(parent_style);
                ps.display = Display::Inline;
                let _ = apply_declarations(
                    &mut ps,
                    &decls,
                    parent_style.font_size,
                    root_font_size,
                    parent_vars.clone(),
                );
                first_letter_styles.insert(node_id, ps);
            }
        }

        if has_first_line {
            let mut decls = Vec::new();
            collect_sheet(
                doc,
                node_id,
                &el.tag,
                &ua.sheet,
                &ua.index.first_line,
                &empty_layers,
                &dom_index,
                true,
                &mut decls,
            );
            collect_sheet(
                doc,
                node_id,
                &el.tag,
                author_sheet,
                &author_index.first_line,
                &layer_ranks,
                &dom_index,
                false,
                &mut decls,
            );
            if !decls.is_empty() {
                decls.sort_by_key(|d| d.key);
                let mut ps = inherit_from(parent_style);
                ps.display = Display::Inline;
                let _ = apply_declarations(
                    &mut ps,
                    &decls,
                    parent_style.font_size,
                    root_font_size,
                    parent_vars.clone(),
                );
                first_line_styles.insert(node_id, ps);
            }
        }

        if is_footnote {
            // `::footnote-call` inherits from the footnote's parent (the call site in the body text).
            let call_base_style = doc
                .get(node_id)
                .parent
                .map_or(parent_style, |p| &styles[p.index()]);
            let mut call_decls = Vec::new();
            collect_sheet(
                doc,
                node_id,
                &el.tag,
                &ua.sheet,
                &ua.index.footnote_call,
                &empty_layers,
                &dom_index,
                true,
                &mut call_decls,
            );
            collect_sheet(
                doc,
                node_id,
                &el.tag,
                author_sheet,
                &author_index.footnote_call,
                &layer_ranks,
                &dom_index,
                false,
                &mut call_decls,
            );
            if !call_decls.is_empty() {
                call_decls.sort_by_key(|d| d.key);
                let mut ps = inherit_from(call_base_style);
                ps.display = Display::Inline;
                ps.content = ContentValue::Normal;
                let _ = apply_declarations(
                    &mut ps,
                    &call_decls,
                    call_base_style.font_size,
                    root_font_size,
                    parent_vars.clone(),
                );
                if !matches!(ps.content, ContentValue::None) && ps.display != Display::None {
                    footnote_call_styles.insert(node_id, ps);
                }
            }

            let mut marker_decls = Vec::new();
            collect_sheet(
                doc,
                node_id,
                &el.tag,
                &ua.sheet,
                &ua.index.footnote_marker,
                &empty_layers,
                &dom_index,
                true,
                &mut marker_decls,
            );
            collect_sheet(
                doc,
                node_id,
                &el.tag,
                author_sheet,
                &author_index.footnote_marker,
                &layer_ranks,
                &dom_index,
                false,
                &mut marker_decls,
            );
            if !marker_decls.is_empty() {
                marker_decls.sort_by_key(|d| d.key);
                let mut ps = inherit_from(parent_style);
                ps.display = Display::Inline;
                ps.content = ContentValue::Normal;
                let _ = apply_declarations(
                    &mut ps,
                    &marker_decls,
                    parent_style.font_size,
                    root_font_size,
                    parent_vars,
                );
                if !matches!(ps.content, ContentValue::None) && ps.display != Display::None {
                    footnote_marker_styles.insert(node_id, ps);
                }
            }
        }
    }

    let (page_base_style, page_custom_vars) = if let Some(body_id) = doc.body() {
        (
            styles[body_id.index()].clone(),
            custom_vars[body_id.index()].clone().or(root_vars),
        )
    } else {
        (ComputedStyle::default(), root_vars)
    };

    let (page, first_page) = resolve_page_styles(
        &author_sheet.page_rules,
        &layer_ranks,
        default_page,
        page_custom_vars.as_ref(),
        root_font_size,
    );

    StyleTree {
        page,
        first_page,
        default_page,
        page_rules: author_sheet.page_rules.clone(),
        layer_ranks,
        font_faces: author_sheet.font_faces.clone(),
        root_font_size,
        page_base_style,
        page_custom_vars,
        styles,
        before_styles,
        after_styles,
        footnote_call_styles,
        footnote_marker_styles,
        first_letter_styles,
        first_line_styles,
    }
}

fn resolve_page_styles(
    page_rules: &[PageRule],
    layer_ranks: &HashMap<String, usize>,
    default_page: PageStyle,
    base_vars: Option<&Arc<HashMap<String, String>>>,
    root_font_size: Pt,
) -> (PageStyle, Option<PageStyle>) {
    let mut matching_base: Vec<(usize, usize, &PageRule)> = page_rules
        .iter()
        .enumerate()
        .filter(|(_, rule)| {
            rule.selectors
                .iter()
                .any(|s| s.name.is_none() && s.pseudos.is_empty())
        })
        .map(|(order, rule)| {
            let layer_rank = rule
                .layer
                .as_deref()
                .and_then(|name| layer_ranks.get(name))
                .copied()
                .unwrap_or(usize::MAX);
            (layer_rank, order, rule)
        })
        .collect();
    matching_base.sort_by_key(|&(layer_rank, order, _)| (layer_rank, order));

    let mut base = default_page;
    let mut base_bleed = PageBleed::Auto;
    let mut base_marks = PageMarks::NONE;
    for (_, _, rule) in matching_base {
        apply_page_rule(&mut base, &mut base_bleed, &mut base_marks, rule);
        if let Some(vars) = base_vars {
            apply_page_deferred_vars(
                &mut base,
                &mut base_bleed,
                &mut base_marks,
                &rule.declarations,
                vars,
            );
        }
    }

    let first_resolved = resolve_page_for(
        page_rules,
        layer_ranks,
        default_page,
        &ComputedStyle::default(),
        base_vars,
        root_font_size,
        1,
        None,
        false,
    );
    let first_page = if first_resolved.page == base {
        None
    } else {
        Some(first_resolved.page)
    };

    (base, first_page)
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn resolve_page_for(
    page_rules: &[PageRule],
    layer_ranks: &HashMap<String, usize>,
    default_page: PageStyle,
    base_doc_style: &ComputedStyle,
    base_vars: Option<&Arc<HashMap<String, String>>>,
    root_font_size: Pt,
    page_number: usize,
    page_name: Option<&str>,
    is_blank: bool,
) -> ResolvedPageStyle {
    struct MatchedPageRule<'a> {
        layer_rank: usize,
        spec: (u16, u16, u16),
        order: usize,
        rule: &'a PageRule,
    }
    // Collect matching `@page` rules sorted by (layer_rank, specificity, rule_order).
    let mut matching: Vec<MatchedPageRule<'_>> = Vec::new();
    for (rule_order, rule) in page_rules.iter().enumerate() {
        let mut best_spec: Option<(u16, u16, u16)> = None;
        for selector in &rule.selectors {
            if selector.matches(page_number, page_name, is_blank) {
                let spec = selector.specificity();
                best_spec = Some(match best_spec {
                    Some(prev) => prev.max(spec),
                    None => spec,
                });
            }
        }
        if let Some(spec) = best_spec {
            let layer_rank = rule
                .layer
                .as_deref()
                .and_then(|name| layer_ranks.get(name))
                .copied()
                .unwrap_or(usize::MAX);
            matching.push(MatchedPageRule {
                layer_rank,
                spec,
                order: rule_order,
                rule,
            });
        }
    }
    matching.sort_by_key(|m| (m.layer_rank, m.spec, m.order));

    let mut page = default_page;
    let mut bleed = PageBleed::Auto;
    let mut marks = PageMarks::NONE;
    let mut page_ordered_decls: Vec<OrderedDecl<'_>> = Vec::new();
    for m in &matching {
        let (layer_rank, spec, rule_order, rule) = (m.layer_rank, m.spec, m.order, m.rule);
        let mapped_spec = Specificity(spec.0, spec.1, spec.2);
        for (decl_order, decl) in rule.declarations.iter().enumerate() {
            let (origin, layer_priority) = author_origin_and_layer(
                decl.important,
                (layer_rank != usize::MAX).then_some(layer_rank),
            );
            page_ordered_decls.push(OrderedDecl {
                key: CascadeKey {
                    origin,
                    layer_priority,
                    specificity: mapped_spec,
                    rule_order,
                    decl_order,
                },
                property: OwnedOrRef::Ref(&decl.property),
            });
        }
    }
    page_ordered_decls.sort_by_key(|d| d.key);

    let mut page_ctx_style = inherit_from(base_doc_style);
    let page_vars = apply_declarations(
        &mut page_ctx_style,
        &page_ordered_decls,
        base_doc_style.font_size,
        root_font_size,
        base_vars.cloned(),
    );
    // Apply literal descriptors and deferred `var()` descriptors per rule in sorted
    // `(layer_rank, specificity, rule_order)` order so an earlier `var()` never
    // overrides a later literal descriptor.
    for m in &matching {
        apply_page_rule(&mut page, &mut bleed, &mut marks, m.rule);
        if let Some(vars) = page_vars.as_deref() {
            apply_page_deferred_vars(
                &mut page,
                &mut bleed,
                &mut marks,
                &m.rule.declarations,
                vars,
            );
        }
    }

    let page_counter_reset = page_ctx_style
        .counter_reset
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case("page"))
        .map(|(_, val)| *val);

    let footnote_counter_reset = page_ctx_style
        .counter_reset
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case("footnote"))
        .map(|(_, val)| *val);

    // Resolve `@footnote` area style (with print-sane defaults overridable by `@page { @footnote { ... } }`).
    let mut footnote_area = inherit_from(&page_ctx_style);
    footnote_area.margin.top = Pt(8.0);
    footnote_area.padding.top = Pt(4.0);
    footnote_area.borders.top = BorderSide {
        width: Pt(0.5),
        style: BorderStyle::Solid,
        color: Color::rgb(107, 114, 128),
    };
    footnote_area.font_size = Pt((page_ctx_style.font_size.raw() * 0.85).max(8.0));
    let mut fn_decls: Vec<OrderedDecl<'_>> = Vec::new();
    for m in &matching {
        let (layer_rank, spec, rule_order, rule) = (m.layer_rank, m.spec, m.order, m.rule);
        let mapped_spec = Specificity(spec.0, spec.1, spec.2);
        for (decl_order, decl) in rule.footnote_area.iter().enumerate() {
            let (origin, layer_priority) = author_origin_and_layer(
                decl.important,
                (layer_rank != usize::MAX).then_some(layer_rank),
            );
            fn_decls.push(OrderedDecl {
                key: CascadeKey {
                    origin,
                    layer_priority,
                    specificity: mapped_spec,
                    rule_order,
                    decl_order,
                },
                property: OwnedOrRef::Ref(&decl.property),
            });
        }
    }
    if !fn_decls.is_empty() {
        fn_decls.sort_by_key(|d| d.key);
        let default_border = footnote_area.borders.top;
        let has_border_override = fn_decls.iter().any(|d| {
            matches!(
                d.property.as_ref(),
                Property::Border(_)
                    | Property::BorderTop(_)
                    | Property::BorderStyle(_)
                    | Property::BorderTopStyle(_)
                    | Property::BorderWidth(_)
                    | Property::BorderTopWidth(_)
                    | Property::BorderColor(_)
                    | Property::BorderTopColor(_)
            )
        });
        let _ = apply_declarations(
            &mut footnote_area,
            &fn_decls,
            page_ctx_style.font_size,
            root_font_size,
            page_vars.clone(),
        );
        if !has_border_override {
            footnote_area.borders.top = default_border;
        }
    }

    // Resolve each of the 16 margin boxes that has at least one matching rule.
    let mut margin_boxes = Vec::new();
    for kind in MarginBoxKind::ALL {
        let mut box_decls: Vec<OrderedDecl<'_>> = Vec::new();
        for m in &matching {
            let (layer_rank, spec, rule_order, rule) = (m.layer_rank, m.spec, m.order, m.rule);
            let mapped_spec = Specificity(spec.0, spec.1, spec.2);
            for (mb_idx, mb_rule) in rule.margin_boxes.iter().enumerate() {
                if mb_rule.kind != kind {
                    continue;
                }
                for (decl_order, decl) in mb_rule.declarations.iter().enumerate() {
                    let (origin, layer_priority) = author_origin_and_layer(
                        decl.important,
                        (layer_rank != usize::MAX).then_some(layer_rank),
                    );
                    box_decls.push(OrderedDecl {
                        key: CascadeKey {
                            origin,
                            layer_priority,
                            specificity: mapped_spec,
                            rule_order: rule_order * 64 + mb_idx,
                            decl_order,
                        },
                        property: OwnedOrRef::Ref(&decl.property),
                    });
                }
            }
        }
        if box_decls.is_empty() {
            continue;
        }
        box_decls.sort_by_key(|d| d.key);

        let mut mb_style = inherit_from(&page_ctx_style);
        mb_style.text_align = kind.default_text_align();
        mb_style.vertical_align = kind.default_vertical_align();
        mb_style.content = ContentValue::Normal;
        let _ = apply_declarations(
            &mut mb_style,
            &box_decls,
            page_ctx_style.font_size,
            root_font_size,
            page_vars.clone(),
        );

        // Per CSS Paged Media §4.2, a margin box is generated iff `content` is neither `normal` nor `none`.
        if !matches!(mb_style.content, ContentValue::Normal | ContentValue::None) {
            margin_boxes.push(MarginBoxStyle {
                kind,
                style: mb_style,
            });
        }
    }

    ResolvedPageStyle {
        page,
        background_color: page_ctx_style.background_color,
        cmyk_background_color: page_ctx_style.cmyk_background_color,
        bleed,
        marks,
        page_counter_reset,
        footnote_counter_reset,
        margin_boxes,
        footnote_area,
    }
}

fn apply_page_rule(
    page: &mut PageStyle,
    bleed: &mut PageBleed,
    marks: &mut PageMarks,
    rule: &PageRule,
) {
    if let Some(size) = rule.size {
        page.size = size;
    }
    if let Some(len) = rule.margin_top.as_ref().and_then(Length::resolve_absolute) {
        page.margin.top = len;
    }
    if let Some(len) = rule
        .margin_right
        .as_ref()
        .and_then(Length::resolve_absolute)
    {
        page.margin.right = len;
    }
    if let Some(len) = rule
        .margin_bottom
        .as_ref()
        .and_then(Length::resolve_absolute)
    {
        page.margin.bottom = len;
    }
    if let Some(len) = rule.margin_left.as_ref().and_then(Length::resolve_absolute) {
        page.margin.left = len;
    }
    if let Some(raw_bleed) = &rule.bleed {
        *bleed = match raw_bleed {
            RawPageBleed::Auto => PageBleed::Auto,
            RawPageBleed::Length(len) => len.resolve_absolute().map_or(*bleed, PageBleed::Length),
        };
    }
    if let Some(m) = rule.marks {
        *marks = m;
    }
}

fn apply_page_deferred_vars(
    page: &mut PageStyle,
    bleed: &mut PageBleed,
    marks: &mut PageMarks,
    declarations: &[Declaration],
    vars: &HashMap<String, String>,
) {
    for decl in declarations {
        let Property::DeferredVar { name, raw_value } = &decl.property else {
            continue;
        };
        let Some(expanded) = substitute_vars(raw_value, vars) else {
            continue;
        };
        let mut input = ParserInput::new(&expanded);
        let mut parser = Parser::new(&mut input);
        if name == "size" {
            if let Ok(sz) = parse_page_size(&mut parser) {
                parser.skip_whitespace();
                if parser.is_exhausted() {
                    page.size = sz;
                }
            }
        } else if name == "bleed" {
            if let Ok(raw_b) = parse_page_bleed(&mut parser) {
                parser.skip_whitespace();
                if parser.is_exhausted() {
                    *bleed = match raw_b {
                        RawPageBleed::Auto => PageBleed::Auto,
                        RawPageBleed::Length(len) => {
                            len.resolve_absolute().map_or(*bleed, PageBleed::Length)
                        }
                    };
                }
            }
        } else if name == "marks" {
            if let Ok(m) = parse_page_marks(&mut parser) {
                parser.skip_whitespace();
                if parser.is_exhausted() {
                    *marks = m;
                }
            }
        } else if name == "margin" {
            if let Ok(b) = parse_box_shorthand(&mut parser, false) {
                parser.skip_whitespace();
                if parser.is_exhausted() {
                    if let Some(v) = b.top.resolve_absolute() {
                        page.margin.top = v;
                    }
                    if let Some(v) = b.right.resolve_absolute() {
                        page.margin.right = v;
                    }
                    if let Some(v) = b.bottom.resolve_absolute() {
                        page.margin.bottom = v;
                    }
                    if let Some(v) = b.left.resolve_absolute() {
                        page.margin.left = v;
                    }
                }
            }
        } else if matches!(
            name.as_str(),
            "margin-top" | "margin-right" | "margin-bottom" | "margin-left"
        ) && let Ok(len) = parse_length(&mut parser)
        {
            parser.skip_whitespace();
            if parser.is_exhausted()
                && let Some(pt) = len.resolve_absolute()
            {
                match name.as_str() {
                    "margin-top" => page.margin.top = pt,
                    "margin-right" => page.margin.right = pt,
                    "margin-bottom" => page.margin.bottom = pt,
                    "margin-left" => page.margin.left = pt,
                    _ => {}
                }
            }
        }
    }
}

fn apply_html_bidi_and_lang_hints(el: &charta_dom::ElementData, computed: &mut ComputedStyle) {
    if let Some(lang) = el
        .attr("lang")
        .or_else(|| el.attr("xml:lang"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        computed.lang = Some(Arc::from(lang));
    }

    let is_isolate_tag = el.tag.eq_ignore_ascii_case("bdi");
    let is_override_tag = el.tag.eq_ignore_ascii_case("bdo");

    if is_isolate_tag {
        computed.unicode_bidi = UnicodeBidi::Isolate;
        computed.dir_auto = true;
    } else if is_override_tag {
        computed.unicode_bidi = UnicodeBidi::BidiOverride;
    }

    if let Some(dir) = el.attr("dir").map(str::trim) {
        if dir.eq_ignore_ascii_case("rtl") {
            computed.direction = Direction::Rtl;
            computed.dir_auto = false;
            if !is_override_tag {
                computed.unicode_bidi = UnicodeBidi::Isolate;
            }
        } else if dir.eq_ignore_ascii_case("ltr") {
            computed.direction = Direction::Ltr;
            computed.dir_auto = false;
            if !is_override_tag {
                computed.unicode_bidi = UnicodeBidi::Isolate;
            }
        } else if dir.eq_ignore_ascii_case("auto") {
            computed.dir_auto = true;
            if !is_override_tag {
                computed.unicode_bidi = UnicodeBidi::Isolate;
            }
        }
    }
}

/// Creates a fresh [`ComputedStyle`] copying inherited properties from `parent`
/// and resetting non-inherited properties to their CSS initial values.
fn inherit_from(parent: &ComputedStyle) -> ComputedStyle {
    ComputedStyle {
        color: parent.color,
        cmyk_color: parent.cmyk_color,
        visibility: parent.visibility,
        font_family: Arc::clone(&parent.font_family),
        font_size: parent.font_size,
        font_weight: parent.font_weight,
        font_style: parent.font_style,
        line_height: parent.line_height,
        letter_spacing: parent.letter_spacing,
        word_spacing: parent.word_spacing,
        font_feature_settings: parent.font_feature_settings.clone(),
        font_variant_numeric: parent.font_variant_numeric,
        font_variation_settings: parent.font_variation_settings.clone(),
        text_shadows: parent.text_shadows.clone(),
        hyphens: parent.hyphens,
        direction: parent.direction,
        lang: parent.lang.clone(),
        text_align: parent.text_align,
        text_transform: parent.text_transform,
        white_space: parent.white_space,
        overflow_wrap: parent.overflow_wrap,
        word_break: parent.word_break,
        text_indent: parent.text_indent.clone(),
        list_style_type: parent.list_style_type.clone(),
        list_style_position: parent.list_style_position,
        list_style_image: parent.list_style_image.clone(),
        border_collapse: parent.border_collapse,
        border_spacing: parent.border_spacing,
        caption_side: parent.caption_side,
        page: parent.page.clone(),
        orphans: parent.orphans,
        widows: parent.widows,
        ..ComputedStyle::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CascadeOrigin {
    UaNormal = 0,
    AuthorNormal = 1,
    InlineNormal = 2,
    AuthorImportant = 3,
    InlineImportant = 4,
    UaImportant = 5,
}

/// Computes `(CascadeOrigin, layer_priority)` for an author declaration per CSS Cascade Level 5:
/// - Normal: earlier layers (`0, 1, ...`) lose to later layers, and unlayered (`usize::MAX`) wins.
/// - `!important`: unlayered (`0`) loses to layered, and earlier layers (`usize::MAX - rank`) win.
const fn author_origin_and_layer(
    important: bool,
    layer_rank: Option<usize>,
) -> (CascadeOrigin, usize) {
    match (important, layer_rank) {
        (false, Some(rank)) => (CascadeOrigin::AuthorNormal, rank),
        (false, None) => (CascadeOrigin::AuthorNormal, usize::MAX),
        (true, Some(rank)) => (CascadeOrigin::AuthorImportant, usize::MAX - rank),
        (true, None) => (CascadeOrigin::AuthorImportant, 0),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CascadeKey {
    origin: CascadeOrigin,
    layer_priority: usize,
    specificity: Specificity,
    rule_order: usize,
    decl_order: usize,
}

struct MatchedDeclaration<'a> {
    key: CascadeKey,
    property: &'a Property,
}

enum OwnedOrRef<'a> {
    Ref(&'a Property),
    Owned(Property),
}

impl OwnedOrRef<'_> {
    fn as_ref(&self) -> &Property {
        match self {
            Self::Ref(p) => p,
            Self::Owned(p) => p,
        }
    }
}

struct OrderedDecl<'a> {
    key: CascadeKey,
    property: OwnedOrRef<'a>,
}

#[allow(clippy::too_many_arguments)]
fn collect_matched_declarations<'a>(
    doc: &Document,
    node_id: NodeId,
    tag: &str,
    inline_style: Option<&str>,
    ua_sheet: &'a Stylesheet,
    ua_index: &RuleIndex,
    author_sheet: &'a Stylesheet,
    author_index: &RuleIndex,
    layer_ranks: &HashMap<String, usize>,
    dom_index: &DomIndex,
) -> Vec<OrderedDecl<'a>> {
    let mut matched: Vec<OrderedDecl<'a>> = Vec::new();
    let empty_layers: HashMap<String, usize> = HashMap::new();

    collect_sheet(
        doc,
        node_id,
        tag,
        ua_sheet,
        &ua_index.normal,
        &empty_layers,
        dom_index,
        true,
        &mut matched,
    );
    collect_sheet(
        doc,
        node_id,
        tag,
        author_sheet,
        &author_index.normal,
        layer_ranks,
        dom_index,
        false,
        &mut matched,
    );

    if let Some(inline_css) = inline_style {
        let inline_decls: Vec<Declaration> = parse_inline_declarations(inline_css);
        for (decl_order, decl) in inline_decls.into_iter().enumerate() {
            let origin = if decl.important {
                CascadeOrigin::InlineImportant
            } else {
                CascadeOrigin::InlineNormal
            };
            matched.push(OrderedDecl {
                key: CascadeKey {
                    origin,
                    layer_priority: 0,
                    specificity: Specificity::INLINE,
                    rule_order: usize::MAX,
                    decl_order,
                },
                property: OwnedOrRef::Owned(decl.property),
            });
        }
    }

    matched.sort_by_key(|d| d.key);
    matched
}

#[allow(clippy::too_many_arguments)]
fn collect_sheet<'a>(
    doc: &Document,
    node_id: NodeId,
    tag: &str,
    sheet: &'a Stylesheet,
    index: &BucketSet,
    layer_ranks: &HashMap<String, usize>,
    dom_index: &DomIndex,
    is_ua: bool,
    out: &mut Vec<OrderedDecl<'a>>,
) {
    let tag_candidates = if tag.bytes().all(|b| !b.is_ascii_uppercase()) {
        index.by_tag.get(tag)
    } else {
        index.by_tag.get(&tag.to_ascii_lowercase())
    };

    let mut matched_rules: Vec<(usize, Specificity)> = Vec::new();

    let mut test_bucket = |bucket: &[(usize, usize)]| {
        for &(rule_order, sel_idx) in bucket {
            let selector = &sheet.rules[rule_order].selectors[sel_idx];
            if selector.matches_indexed(doc, node_id, dom_index) {
                if let Some(existing) = matched_rules.iter_mut().find(|(ro, _)| *ro == rule_order) {
                    if selector.specificity > existing.1 {
                        existing.1 = selector.specificity;
                    }
                } else {
                    matched_rules.push((rule_order, selector.specificity));
                }
            }
        }
    };

    test_bucket(&index.universal);
    if let Some(bucket) = tag_candidates {
        test_bucket(bucket);
    }

    for (rule_order, specificity) in matched_rules {
        let rule = &sheet.rules[rule_order];
        let layer_rank = rule
            .layer
            .as_deref()
            .and_then(|name| layer_ranks.get(name))
            .copied();
        for (decl_order, decl) in rule.declarations.iter().enumerate() {
            let (origin, layer_priority) = if is_ua {
                let o = if decl.important {
                    CascadeOrigin::UaImportant
                } else {
                    CascadeOrigin::UaNormal
                };
                (o, 0)
            } else {
                author_origin_and_layer(decl.important, layer_rank)
            };
            let entry = MatchedDeclaration {
                key: CascadeKey {
                    origin,
                    layer_priority,
                    specificity,
                    rule_order,
                    decl_order,
                },
                property: &decl.property,
            };
            out.push(OrderedDecl {
                key: entry.key,
                property: OwnedOrRef::Ref(entry.property),
            });
        }
    }
}

#[derive(Default)]
struct PendingSideRule {
    width: Option<Length>,
    style: Option<BorderStyle>,
    color: Option<ColorValue>,
}

impl PendingSideRule {
    fn set(&mut self, sh: &BorderShorthand) {
        self.width = Some(sh.width.clone());
        self.style = Some(sh.style);
        self.color = Some(sh.color);
    }

    fn resolve(
        self,
        current_color: Color,
        current_cmyk: Option<CmykColor>,
        em: Pt,
        rem: Pt,
    ) -> (BorderSide, Option<CmykColor>) {
        let style = self.style.unwrap_or(BorderStyle::None);
        let width = match style {
            BorderStyle::None | BorderStyle::Hidden => Pt::ZERO,
            _ => self
                .width
                .map_or(Pt::from_px(3.0), |len| len.resolve(em, rem, em)),
        };
        let (color, cmyk) = self
            .color
            .unwrap_or(ColorValue::CurrentColor)
            .resolve(current_color, current_cmyk);
        (
            BorderSide {
                width,
                style,
                color,
            },
            cmyk,
        )
    }
}

#[derive(Default)]
struct PendingBorders {
    top_width: Option<Length>,
    right_width: Option<Length>,
    bottom_width: Option<Length>,
    left_width: Option<Length>,
    top_style: Option<BorderStyle>,
    right_style: Option<BorderStyle>,
    bottom_style: Option<BorderStyle>,
    left_style: Option<BorderStyle>,
    top_color: Option<ColorValue>,
    right_color: Option<ColorValue>,
    bottom_color: Option<ColorValue>,
    left_color: Option<ColorValue>,
}

impl PendingBorders {
    fn set_side(&mut self, side: BorderSideSlot, sh: &BorderShorthand) {
        match side {
            BorderSideSlot::Top => {
                self.top_width = Some(sh.width.clone());
                self.top_style = Some(sh.style);
                self.top_color = Some(sh.color);
            }
            BorderSideSlot::Right => {
                self.right_width = Some(sh.width.clone());
                self.right_style = Some(sh.style);
                self.right_color = Some(sh.color);
            }
            BorderSideSlot::Bottom => {
                self.bottom_width = Some(sh.width.clone());
                self.bottom_style = Some(sh.style);
                self.bottom_color = Some(sh.color);
            }
            BorderSideSlot::Left => {
                self.left_width = Some(sh.width.clone());
                self.left_style = Some(sh.style);
                self.left_color = Some(sh.color);
            }
        }
    }

    fn resolve(
        self,
        current_color: Color,
        current_cmyk: Option<CmykColor>,
        em: Pt,
        rem: Pt,
    ) -> (Borders, BorderCmykColors) {
        let resolve_side = |w: Option<Length>, s: Option<BorderStyle>, c: Option<ColorValue>| {
            let style = s.unwrap_or(BorderStyle::None);
            let width = match style {
                BorderStyle::None | BorderStyle::Hidden => Pt::ZERO,
                _ => w.map_or(Pt::from_px(3.0), |len| len.resolve(em, rem, em)),
            };
            let (color, cmyk) = c
                .unwrap_or(ColorValue::CurrentColor)
                .resolve(current_color, current_cmyk);
            (
                BorderSide {
                    width,
                    style,
                    color,
                },
                cmyk,
            )
        };

        let (top, top_cmyk) = resolve_side(self.top_width, self.top_style, self.top_color);
        let (right, right_cmyk) =
            resolve_side(self.right_width, self.right_style, self.right_color);
        let (bottom, bottom_cmyk) =
            resolve_side(self.bottom_width, self.bottom_style, self.bottom_color);
        let (left, left_cmyk) = resolve_side(self.left_width, self.left_style, self.left_color);

        (
            Borders {
                top,
                right,
                bottom,
                left,
            },
            BorderCmykColors {
                top: top_cmyk,
                right: right_cmyk,
                bottom: bottom_cmyk,
                left: left_cmyk,
            },
        )
    }
}

#[derive(Clone, Copy)]
enum BorderSideSlot {
    Top,
    Right,
    Bottom,
    Left,
}

#[allow(clippy::too_many_lines)]
fn apply_declarations(
    computed: &mut ComputedStyle,
    decls: &[OrderedDecl<'_>],
    parent_font_size: Pt,
    root_font_size: Pt,
    parent_vars: Option<Arc<HashMap<String, String>>>,
) -> Option<Arc<HashMap<String, String>>> {
    // Pass 0 (fast-path skipped when no custom properties or `var()` exist):
    // apply custom property definitions (`--*`) and expand `DeferredVar` declarations.
    let mut has_custom = false;
    let mut has_deferred = false;
    for entry in decls {
        match entry.property.as_ref() {
            Property::Custom { .. } => has_custom = true,
            Property::DeferredVar { .. } => has_deferred = true,
            _ => {}
        }
    }

    let node_vars: Option<Arc<HashMap<String, String>>> = if has_custom {
        let mut map = parent_vars.map_or_else(HashMap::new, |p| (*p).clone());
        for entry in decls {
            if let Property::Custom { name, value } = entry.property.as_ref() {
                map.insert(name.clone(), value.clone());
            }
        }
        Some(Arc::new(map))
    } else {
        parent_vars
    };

    let empty_vars = HashMap::new();
    let expanded_buf: Vec<OwnedOrRef<'_>> = if has_deferred {
        let vars_ref = node_vars.as_deref().unwrap_or(&empty_vars);
        let mut resolved = Vec::with_capacity(decls.len());
        for entry in decls {
            match entry.property.as_ref() {
                Property::Custom { .. } => {}
                Property::DeferredVar { name, raw_value } => {
                    if let Some(substituted) = substitute_vars(raw_value, vars_ref)
                        && let Some(parsed) = parse_property_from_str(name, &substituted)
                    {
                        resolved.push(OwnedOrRef::Owned(parsed));
                    }
                }
                other => resolved.push(OwnedOrRef::Ref(other)),
            }
        }
        resolved
    } else {
        Vec::new()
    };

    let iter_props = |f: &mut dyn FnMut(&Property)| {
        if has_deferred {
            for prop in &expanded_buf {
                f(prop.as_ref());
            }
        } else {
            for entry in decls {
                f(entry.property.as_ref());
            }
        }
    };

    // Pass 1: resolve `font-size`, `color`, and `direction` first so `em`, `currentColor`,
    // and logical inline properties (`margin-inline-start`, `padding-inline-start`, etc.)
    // resolve accurately.
    iter_props(&mut |prop| match prop {
        Property::FontSize(val) => {
            computed.font_size = match val {
                FontSizeValue::Length(len) => {
                    len.resolve(parent_font_size, root_font_size, parent_font_size)
                }
                FontSizeValue::Smaller => Pt(parent_font_size.raw() / 1.2),
                FontSizeValue::Larger => Pt(parent_font_size.raw() * 1.2),
            };
        }
        Property::Color(ColorValue::Color(c)) => {
            computed.color = *c;
            computed.cmyk_color = None;
        }
        Property::Color(ColorValue::Cmyk(cmyk)) => {
            computed.color = cmyk.to_srgb();
            computed.cmyk_color = Some(*cmyk);
        }
        Property::Direction(d) => {
            computed.direction = *d;
            computed.dir_auto = false;
        }
        _ => {}
    });

    let em = computed.font_size;
    let rem = root_font_size;
    let current_color = computed.color;
    let current_cmyk = computed.cmyk_color;
    let is_rtl = computed.direction == Direction::Rtl;
    let mut pending_borders = PendingBorders::default();
    let mut pending_outline = PendingSideRule::default();
    let mut pending_column_rule = PendingSideRule::default();

    // Pass 2: apply all remaining properties in cascade order.
    iter_props(&mut |prop| match prop {
        Property::Display(d) => computed.display = *d,
        Property::BoxSizing(bs) => computed.box_sizing = *bs,
        Property::Width(sz) => computed.width = resolve_size_len(sz, em, rem),
        Property::Height(sz) => computed.height = resolve_size_len(sz, em, rem),
        Property::MinWidth(sz) => computed.min_width = resolve_size_len(sz, em, rem),
        Property::MaxWidth(sz) => computed.max_width = resolve_size_len(sz, em, rem),
        Property::MinHeight(sz) => computed.min_height = resolve_size_len(sz, em, rem),
        Property::MaxHeight(sz) => computed.max_height = resolve_size_len(sz, em, rem),
        Property::AspectRatio(ar) => computed.aspect_ratio = *ar,
        Property::Color(_)
        | Property::FontSize(_)
        | Property::Direction(_)
        | Property::Custom { .. }
        | Property::DeferredVar { .. } => {}
        Property::UnicodeBidi(ub) => {
            computed.unicode_bidi = *ub;
            if *ub == UnicodeBidi::Plaintext {
                computed.dir_auto = true;
            }
        }
        Property::BackgroundColor(c) => {
            let (srgb, cmyk) = c.resolve(current_color, current_cmyk);
            computed.background_color = srgb;
            computed.cmyk_background_color = cmyk;
        }
        Property::BackgroundImage(imgs) => {
            computed.background_images = imgs
                .iter()
                .map(|img| resolve_background_image(img, current_color, em, rem))
                .filter(|img| !matches!(img, BackgroundImage::None))
                .collect();
        }
        Property::BackgroundSize(sz) => {
            computed.background_size = resolve_background_size(sz, em, rem);
        }
        Property::BackgroundPosition(pos) => {
            computed.background_position = resolve_background_position(pos, em, rem);
        }
        Property::BackgroundRepeat(r) => computed.background_repeat = *r,
        Property::Background(sh) => {
            let (srgb, cmyk) = sh.color.map_or((Color::TRANSPARENT, None), |c| {
                c.resolve(current_color, current_cmyk)
            });
            computed.background_color = srgb;
            computed.cmyk_background_color = cmyk;
            computed.background_images = sh
                .images
                .iter()
                .map(|img| resolve_background_image(img, current_color, em, rem))
                .filter(|img| !matches!(img, BackgroundImage::None))
                .collect();
            computed.background_position = sh
                .position
                .as_ref()
                .map_or_else(BackgroundPosition::default, |p| {
                    resolve_background_position(p, em, rem)
                });
            computed.background_size = sh.size.as_ref().map_or(BackgroundSize::Auto, |s| {
                resolve_background_size(s, em, rem)
            });
            computed.background_repeat = sh.repeat.unwrap_or(BackgroundRepeat::Repeat);
        }
        Property::BoxShadow(shadows) => {
            computed.box_shadows = shadows
                .iter()
                .map(|s| BoxShadow {
                    inset: s.inset,
                    offset_x: s.offset_x.resolve(em, rem, em),
                    offset_y: s.offset_y.resolve(em, rem, em),
                    blur_radius: Pt(s.blur_radius.resolve(em, rem, em).raw().max(0.0)),
                    spread_radius: s.spread_radius.resolve(em, rem, em),
                    color: resolve_color_val(s.color, current_color),
                })
                .collect();
        }
        Property::Opacity(o) => computed.opacity = o.clamp(0.0, 1.0),
        Property::Visibility(v) => computed.visibility = *v,
        Property::Overflow(ox, oy) => {
            computed.overflow_x = *ox;
            computed.overflow_y = *oy;
        }
        Property::OverflowX(ox) => computed.overflow_x = *ox,
        Property::OverflowY(oy) => computed.overflow_y = *oy,
        Property::Transform(ops) => {
            computed.transform = ops
                .iter()
                .map(|op| resolve_transform_op(op, em, rem))
                .collect();
        }
        Property::TransformOrigin(orig) => {
            computed.transform_origin = TransformOrigin {
                x: resolve_len_or_pct(&orig.x, em, rem),
                y: resolve_len_or_pct(&orig.y, em, rem),
            };
        }
        Property::FontFamily(f) => computed.font_family = Arc::clone(f),
        Property::FontWeight(w) => computed.font_weight = *w,
        Property::FontStyle(s) => computed.font_style = *s,
        Property::LineHeight(lh) => {
            computed.line_height = match lh {
                LineHeightValue::Normal => 1.2,
                LineHeightValue::Number(n) => *n,
                LineHeightValue::Length(len) => {
                    let resolved = len.resolve(em, rem, em);
                    if em.raw() > 0.0 {
                        resolved.raw() / em.raw()
                    } else {
                        1.2
                    }
                }
            };
        }
        Property::LetterSpacing(len) => computed.letter_spacing = len.resolve(em, rem, em),
        Property::TextAlign(a) => computed.text_align = *a,
        Property::TextTransform(t) => computed.text_transform = *t,
        Property::TextDecoration(raw) => {
            if let Some(line) = raw.line {
                computed.text_decoration.line = line;
            }
            computed.text_decoration.style = raw.style.unwrap_or(TextDecorationStyle::Solid);
            computed.text_decoration.color = raw.color.and_then(|c| match c {
                ColorValue::Color(col) => Some(col),
                ColorValue::Cmyk(cmyk) => Some(cmyk.to_srgb()),
                ColorValue::CurrentColor => None,
            });
            computed.text_decoration.thickness = raw
                .thickness
                .as_ref()
                .map_or(TextDecorationThickness::Auto, |t| {
                    resolve_decoration_thickness(t, em, rem)
                });
        }
        Property::TextDecorationLine(line) => computed.text_decoration.line = *line,
        Property::TextDecorationStyle(st) => computed.text_decoration.style = *st,
        Property::TextDecorationColor(c) => {
            computed.text_decoration.color = match *c {
                ColorValue::Color(col) => Some(col),
                ColorValue::Cmyk(cmyk) => Some(cmyk.to_srgb()),
                ColorValue::CurrentColor => None,
            };
        }
        Property::TextDecorationThickness(t) => {
            computed.text_decoration.thickness = resolve_decoration_thickness(t, em, rem);
        }
        Property::WhiteSpace(ws) => computed.white_space = *ws,
        Property::OverflowWrap(ow) => computed.overflow_wrap = *ow,
        Property::WordBreak(wb) => computed.word_break = *wb,
        Property::TextIndent(len) => computed.text_indent = resolve_text_indent(len, em, rem),
        Property::ListStyle(sh) => {
            computed.list_style_type = sh.list_type.clone().unwrap_or(ListStyleType::Disc);
            computed.list_style_position = sh.position.unwrap_or(ListStylePosition::Outside);
            computed.list_style_image = sh.image.clone().unwrap_or(ListStyleImage::None);
        }
        Property::ListStyleType(ty) => computed.list_style_type = ty.clone(),
        Property::ListStylePosition(pos) => computed.list_style_position = *pos,
        Property::ListStyleImage(img) => computed.list_style_image = img.clone(),
        Property::VerticalAlign(v) => computed.vertical_align = *v,
        Property::Margin(b) => {
            match &b.top {
                MarginLength::Auto => {
                    computed.margin.top = Pt::ZERO;
                    computed.margin_top_auto = true;
                }
                MarginLength::Length(l) => {
                    computed.margin.top = l.resolve(em, rem, em);
                    computed.margin_top_auto = false;
                }
            }
            match &b.bottom {
                MarginLength::Auto => {
                    computed.margin.bottom = Pt::ZERO;
                    computed.margin_bottom_auto = true;
                }
                MarginLength::Length(l) => {
                    computed.margin.bottom = l.resolve(em, rem, em);
                    computed.margin_bottom_auto = false;
                }
            }
            match &b.right {
                MarginLength::Auto => {
                    computed.margin.right = Pt::ZERO;
                    computed.margin_right_auto = true;
                }
                MarginLength::Length(l) => {
                    computed.margin.right = l.resolve(em, rem, em);
                    computed.margin_right_auto = false;
                }
            }
            match &b.left {
                MarginLength::Auto => {
                    computed.margin.left = Pt::ZERO;
                    computed.margin_left_auto = true;
                }
                MarginLength::Length(l) => {
                    computed.margin.left = l.resolve(em, rem, em);
                    computed.margin_left_auto = false;
                }
            }
        }
        Property::MarginTop(l) | Property::MarginBlockStart(l) => match l {
            MarginLength::Auto => {
                computed.margin.top = Pt::ZERO;
                computed.margin_top_auto = true;
            }
            MarginLength::Length(len) => {
                computed.margin.top = len.resolve(em, rem, em);
                computed.margin_top_auto = false;
            }
        },
        Property::MarginRight(l) => match l {
            MarginLength::Auto => {
                computed.margin.right = Pt::ZERO;
                computed.margin_right_auto = true;
            }
            MarginLength::Length(len) => {
                computed.margin.right = len.resolve(em, rem, em);
                computed.margin_right_auto = false;
            }
        },
        Property::MarginBottom(l) | Property::MarginBlockEnd(l) => match l {
            MarginLength::Auto => {
                computed.margin.bottom = Pt::ZERO;
                computed.margin_bottom_auto = true;
            }
            MarginLength::Length(len) => {
                computed.margin.bottom = len.resolve(em, rem, em);
                computed.margin_bottom_auto = false;
            }
        },
        Property::MarginLeft(l) => match l {
            MarginLength::Auto => {
                computed.margin.left = Pt::ZERO;
                computed.margin_left_auto = true;
            }
            MarginLength::Length(len) => {
                computed.margin.left = len.resolve(em, rem, em);
                computed.margin_left_auto = false;
            }
        },
        Property::MarginInlineStart(l) => {
            let (edge, auto_flag) = if is_rtl {
                (&mut computed.margin.right, &mut computed.margin_right_auto)
            } else {
                (&mut computed.margin.left, &mut computed.margin_left_auto)
            };
            match l {
                MarginLength::Auto => {
                    *edge = Pt::ZERO;
                    *auto_flag = true;
                }
                MarginLength::Length(len) => {
                    *edge = len.resolve(em, rem, em);
                    *auto_flag = false;
                }
            }
        }
        Property::MarginInlineEnd(l) => {
            let (edge, auto_flag) = if is_rtl {
                (&mut computed.margin.left, &mut computed.margin_left_auto)
            } else {
                (&mut computed.margin.right, &mut computed.margin_right_auto)
            };
            match l {
                MarginLength::Auto => {
                    *edge = Pt::ZERO;
                    *auto_flag = true;
                }
                MarginLength::Length(len) => {
                    *edge = len.resolve(em, rem, em);
                    *auto_flag = false;
                }
            }
        }
        Property::Padding(b) => {
            computed.padding = Edges {
                top: b.top.resolve(em, rem, em),
                right: b.right.resolve(em, rem, em),
                bottom: b.bottom.resolve(em, rem, em),
                left: b.left.resolve(em, rem, em),
            };
        }
        Property::PaddingTop(l) | Property::PaddingBlockStart(l) => {
            computed.padding.top = l.resolve(em, rem, em);
        }
        Property::PaddingRight(l) => computed.padding.right = l.resolve(em, rem, em),
        Property::PaddingBottom(l) | Property::PaddingBlockEnd(l) => {
            computed.padding.bottom = l.resolve(em, rem, em);
        }
        Property::PaddingLeft(l) => computed.padding.left = l.resolve(em, rem, em),
        Property::PaddingInlineStart(l) => {
            let val = l.resolve(em, rem, em);
            if is_rtl {
                computed.padding.right = val;
            } else {
                computed.padding.left = val;
            }
        }
        Property::PaddingInlineEnd(l) => {
            let val = l.resolve(em, rem, em);
            if is_rtl {
                computed.padding.left = val;
            } else {
                computed.padding.right = val;
            }
        }
        Property::Border(sh) => {
            pending_borders.set_side(BorderSideSlot::Top, sh);
            pending_borders.set_side(BorderSideSlot::Right, sh);
            pending_borders.set_side(BorderSideSlot::Bottom, sh);
            pending_borders.set_side(BorderSideSlot::Left, sh);
        }
        Property::BorderTop(sh) => pending_borders.set_side(BorderSideSlot::Top, sh),
        Property::BorderRight(sh) => pending_borders.set_side(BorderSideSlot::Right, sh),
        Property::BorderBottom(sh) => pending_borders.set_side(BorderSideSlot::Bottom, sh),
        Property::BorderLeft(sh) => pending_borders.set_side(BorderSideSlot::Left, sh),
        Property::BorderInlineStart(sh) => pending_borders.set_side(
            if is_rtl {
                BorderSideSlot::Right
            } else {
                BorderSideSlot::Left
            },
            sh,
        ),
        Property::BorderInlineEnd(sh) => pending_borders.set_side(
            if is_rtl {
                BorderSideSlot::Left
            } else {
                BorderSideSlot::Right
            },
            sh,
        ),
        Property::BorderWidth(b) => {
            pending_borders.top_width = Some(b.top.clone());
            pending_borders.right_width = Some(b.right.clone());
            pending_borders.bottom_width = Some(b.bottom.clone());
            pending_borders.left_width = Some(b.left.clone());
        }
        Property::BorderTopWidth(l) => pending_borders.top_width = Some(l.clone()),
        Property::BorderRightWidth(l) => pending_borders.right_width = Some(l.clone()),
        Property::BorderBottomWidth(l) => pending_borders.bottom_width = Some(l.clone()),
        Property::BorderLeftWidth(l) => pending_borders.left_width = Some(l.clone()),
        Property::BorderStyle(s) => {
            pending_borders.top_style = Some(*s);
            pending_borders.right_style = Some(*s);
            pending_borders.bottom_style = Some(*s);
            pending_borders.left_style = Some(*s);
        }
        Property::BorderTopStyle(s) => pending_borders.top_style = Some(*s),
        Property::BorderRightStyle(s) => pending_borders.right_style = Some(*s),
        Property::BorderBottomStyle(s) => pending_borders.bottom_style = Some(*s),
        Property::BorderLeftStyle(s) => pending_borders.left_style = Some(*s),
        Property::BorderColor(c) => {
            pending_borders.top_color = Some(*c);
            pending_borders.right_color = Some(*c);
            pending_borders.bottom_color = Some(*c);
            pending_borders.left_color = Some(*c);
        }
        Property::BorderTopColor(c) => pending_borders.top_color = Some(*c),
        Property::BorderRightColor(c) => pending_borders.right_color = Some(*c),
        Property::BorderBottomColor(c) => pending_borders.bottom_color = Some(*c),
        Property::BorderLeftColor(c) => pending_borders.left_color = Some(*c),
        Property::BorderRadius(r) => {
            computed.border_radius = CornerRadii {
                top_left: Pt(r.top_left.resolve(em, rem, em).raw().max(0.0)),
                top_right: Pt(r.top_right.resolve(em, rem, em).raw().max(0.0)),
                bottom_right: Pt(r.bottom_right.resolve(em, rem, em).raw().max(0.0)),
                bottom_left: Pt(r.bottom_left.resolve(em, rem, em).raw().max(0.0)),
            };
        }
        Property::BorderTopLeftRadius(l) => {
            computed.border_radius.top_left = Pt(l.resolve(em, rem, em).raw().max(0.0));
        }
        Property::BorderTopRightRadius(l) => {
            computed.border_radius.top_right = Pt(l.resolve(em, rem, em).raw().max(0.0));
        }
        Property::BorderBottomRightRadius(l) => {
            computed.border_radius.bottom_right = Pt(l.resolve(em, rem, em).raw().max(0.0));
        }
        Property::BorderBottomLeftRadius(l) => {
            computed.border_radius.bottom_left = Pt(l.resolve(em, rem, em).raw().max(0.0));
        }
        Property::BorderCollapse(bc) => computed.border_collapse = *bc,
        Property::BorderSpacing(h, v) => {
            computed.border_spacing = (h.resolve(em, rem, em), v.resolve(em, rem, em));
        }
        Property::TableLayout(tl) => computed.table_layout = *tl,
        Property::CaptionSide(cs) => computed.caption_side = *cs,
        Property::FlexDirection(d) => computed.flex_direction = *d,
        Property::FlexWrap(w) => computed.flex_wrap = *w,
        Property::FlexFlow(d, w) => {
            if let Some(dir) = d {
                computed.flex_direction = *dir;
            }
            if let Some(wrap) = w {
                computed.flex_wrap = *wrap;
            }
        }
        Property::FlexGrow(g) => computed.flex_grow = *g,
        Property::FlexShrink(s) => computed.flex_shrink = *s,
        Property::FlexBasis(b) => computed.flex_basis = resolve_size_len(b, em, rem),
        Property::Flex(sh) => {
            computed.flex_grow = sh.grow;
            computed.flex_shrink = sh.shrink;
            computed.flex_basis = resolve_size_len(&sh.basis, em, rem);
        }
        Property::JustifyContent(jc) => computed.justify_content = *jc,
        Property::AlignItems(ai) => computed.align_items = *ai,
        Property::AlignSelf(aself) => computed.align_self = *aself,
        Property::AlignContent(ac) => computed.align_content = *ac,
        Property::JustifyItems(ji) => computed.justify_items = *ji,
        Property::JustifySelf(js) => computed.justify_self = *js,
        Property::Gap(g) => {
            computed.row_gap = resolve_gap_len(&g.row, em, rem);
            computed.column_gap = resolve_gap_len(&g.column, em, rem);
        }
        Property::RowGap(l) => computed.row_gap = resolve_gap_len(l, em, rem),
        Property::ColumnGap(l) => computed.column_gap = resolve_gap_len(l, em, rem),
        Property::Order(o) => computed.order = *o,
        Property::GridTemplateColumns(entries) => {
            computed.grid_template_columns = entries
                .iter()
                .map(|e| resolve_grid_track_entry(e, em, rem))
                .collect();
        }
        Property::GridTemplateRows(entries) => {
            computed.grid_template_rows = entries
                .iter()
                .map(|e| resolve_grid_track_entry(e, em, rem))
                .collect();
        }
        Property::GridAutoColumns(tracks) => {
            computed.grid_auto_columns = tracks
                .iter()
                .map(|t| resolve_grid_track_size(t, em, rem))
                .collect();
        }
        Property::GridAutoRows(tracks) => {
            computed.grid_auto_rows = tracks
                .iter()
                .map(|t| resolve_grid_track_size(t, em, rem))
                .collect();
        }
        Property::GridAutoFlow(flow) => computed.grid_auto_flow = *flow,
        Property::GridColumn(s, e) => {
            computed.grid_column_start = *s;
            computed.grid_column_end = *e;
        }
        Property::GridColumnStart(s) => computed.grid_column_start = *s,
        Property::GridColumnEnd(e) => computed.grid_column_end = *e,
        Property::GridRow(s, e) => {
            computed.grid_row_start = *s;
            computed.grid_row_end = *e;
        }
        Property::GridRowStart(s) => computed.grid_row_start = *s,
        Property::GridRowEnd(e) => computed.grid_row_end = *e,
        Property::ObjectFit(of) => computed.object_fit = *of,
        Property::Page(name) => computed.page.clone_from(name),
        Property::Position(pos) => computed.position = pos.clone(),
        Property::Top(sz) => computed.top = resolve_inset_len(sz, em, rem),
        Property::Right(sz) => computed.right = resolve_inset_len(sz, em, rem),
        Property::Bottom(sz) => computed.bottom = resolve_inset_len(sz, em, rem),
        Property::Left(sz) => computed.left = resolve_inset_len(sz, em, rem),
        Property::Inset(b) => {
            computed.top = resolve_margin_as_inset(&b.top, em, rem);
            computed.right = resolve_margin_as_inset(&b.right, em, rem);
            computed.bottom = resolve_margin_as_inset(&b.bottom, em, rem);
            computed.left = resolve_margin_as_inset(&b.left, em, rem);
        }
        Property::ZIndex(z) => computed.z_index = *z,
        Property::Float(f) => computed.float_mode = *f,
        Property::Clear(c) => computed.clear = *c,
        Property::StringSet(entries) => computed.string_set.clone_from(entries),
        Property::Content(val) => computed.content = val.clone(),
        Property::BookmarkLevel(lvl) => computed.bookmark_level = *lvl,
        Property::BookmarkLabel(lbl) => computed.bookmark_label.clone_from(lbl),
        Property::BookmarkState(st) => computed.bookmark_state = *st,
        Property::CounterReset(ops) => computed.counter_reset.clone_from(ops),
        Property::CounterIncrement(ops) => computed.counter_increment.clone_from(ops),
        Property::BreakBefore(r) => computed.break_before = *r,
        Property::BreakAfter(r) => computed.break_after = *r,
        Property::BreakInside(r) => computed.break_inside = *r,
        Property::Orphans(n) => computed.orphans = *n,
        Property::Widows(n) => computed.widows = *n,
        Property::ColumnCount(c) => computed.column_count = *c,
        Property::ColumnWidth(w) => computed.column_width = resolve_column_width(w, em, rem),
        Property::Columns(sh) => {
            computed.column_count = sh.count;
            computed.column_width = resolve_column_width(&sh.width, em, rem);
        }
        Property::ColumnRule(sh) => pending_column_rule.set(sh),
        Property::ColumnRuleWidth(l) => pending_column_rule.width = Some(l.clone()),
        Property::ColumnRuleStyle(s) => pending_column_rule.style = Some(*s),
        Property::ColumnRuleColor(c) => pending_column_rule.color = Some(*c),
        Property::ColumnSpan(sp) => computed.column_span = *sp,
        Property::ColumnFill(f) => computed.column_fill = *f,
        Property::Hyphens(h) => computed.hyphens = *h,
        Property::FontFeatureSettings(list) => computed.font_feature_settings.clone_from(list),
        Property::FontVariantNumeric(fvn) => computed.font_variant_numeric = *fvn,
        Property::WordSpacing(l) => computed.word_spacing = l.resolve(em, rem, em),
        Property::BoxDecorationBreak(b) => computed.box_decoration_break = *b,
        Property::TextOverflow(t) => computed.text_overflow = *t,
        Property::Outline(sh) => pending_outline.set(sh),
        Property::OutlineWidth(l) => pending_outline.width = Some(l.clone()),
        Property::OutlineStyle(s) => pending_outline.style = Some(*s),
        Property::OutlineColor(c) => pending_outline.color = Some(*c),
        Property::OutlineOffset(l) => computed.outline_offset = l.resolve(em, rem, em),
        Property::ClipPath(cp) => computed.clip_path = resolve_clip_path(cp, em, rem),
        Property::MixBlendMode(bm) => computed.mix_blend_mode = *bm,
        Property::TextShadow(raw) => {
            computed.text_shadows = raw
                .iter()
                .map(|s| crate::TextShadow {
                    offset_x: s.offset_x.resolve(em, rem, em),
                    offset_y: s.offset_y.resolve(em, rem, em),
                    blur_radius: Pt(s.blur_radius.resolve(em, rem, em).raw().max(0.0)),
                    color: s.color.and_then(|c| match c {
                        ColorValue::CurrentColor => None,
                        other => Some(other.to_srgb(current_color)),
                    }),
                })
                .collect();
        }
        Property::FontVariationSettings(list) => computed.font_variation_settings.clone_from(list),
    });

    let (borders, cmyk_borders) = pending_borders.resolve(current_color, current_cmyk, em, rem);
    computed.borders = borders;
    computed.cmyk_border_colors = cmyk_borders;
    let (outline, outline_cmyk) = pending_outline.resolve(current_color, current_cmyk, em, rem);
    computed.outline = outline;
    computed.cmyk_outline_color = outline_cmyk;
    let (col_rule, col_rule_cmyk) =
        pending_column_rule.resolve(current_color, current_cmyk, em, rem);
    computed.column_rule = col_rule;
    computed.cmyk_column_rule_color = col_rule_cmyk;
    node_vars
}

fn resolve_color_val(c: ColorValue, current_color: Color) -> Color {
    c.to_srgb(current_color)
}

fn resolve_column_width(w: &RawColumnWidth, em: Pt, rem: Pt) -> ColumnWidth {
    match w {
        RawColumnWidth::Auto => ColumnWidth::Auto,
        RawColumnWidth::Length(len) => {
            ColumnWidth::Length(Pt(len.resolve(em, rem, em).raw().max(0.0)))
        }
    }
}

fn resolve_shape_radius(r: &RawShapeRadius, em: Pt, rem: Pt) -> ShapeRadius {
    match r {
        RawShapeRadius::ClosestSide => ShapeRadius::ClosestSide,
        RawShapeRadius::FarthestSide => ShapeRadius::FarthestSide,
        RawShapeRadius::Length(len) => ShapeRadius::Length(resolve_len_or_pct(len, em, rem)),
    }
}

fn resolve_clip_path(raw: &RawClipPath, em: Pt, rem: Pt) -> ClipPath {
    match raw {
        RawClipPath::None => ClipPath::None,
        RawClipPath::Inset {
            top,
            right,
            bottom,
            left,
            round,
        } => ClipPath::Inset {
            top: resolve_len_or_pct(top, em, rem),
            right: resolve_len_or_pct(right, em, rem),
            bottom: resolve_len_or_pct(bottom, em, rem),
            left: resolve_len_or_pct(left, em, rem),
            round: round
                .as_ref()
                .map_or_else(ClipCornerRadii::default, |r| ClipCornerRadii {
                    top_left: resolve_len_or_pct(&r.top_left, em, rem),
                    top_right: resolve_len_or_pct(&r.top_right, em, rem),
                    bottom_right: resolve_len_or_pct(&r.bottom_right, em, rem),
                    bottom_left: resolve_len_or_pct(&r.bottom_left, em, rem),
                }),
        },
        RawClipPath::Circle { radius, center } => ClipPath::Circle {
            radius: resolve_shape_radius(radius, em, rem),
            center: resolve_background_position(center, em, rem),
        },
        RawClipPath::Ellipse { rx, ry, center } => ClipPath::Ellipse {
            rx: resolve_shape_radius(rx, em, rem),
            ry: resolve_shape_radius(ry, em, rem),
            center: resolve_background_position(center, em, rem),
        },
        RawClipPath::Polygon { fill_rule, points } => ClipPath::Polygon {
            fill_rule: *fill_rule,
            points: points
                .iter()
                .map(|(x, y)| {
                    (
                        resolve_len_or_pct(x, em, rem),
                        resolve_len_or_pct(y, em, rem),
                    )
                })
                .collect(),
        },
    }
}

fn resolve_len_or_pct(len: &Length, em: Pt, rem: Pt) -> LengthOrPercent {
    match len {
        Length::Percent(p) => LengthOrPercent::Percent(*p),
        other => LengthOrPercent::Length(other.resolve(em, rem, em)),
    }
}

fn resolve_text_indent(len: &Length, em: Pt, rem: Pt) -> TextIndent {
    match len {
        Length::Percent(p) => TextIndent::Percent(*p),
        Length::Calc(expr) => match expr.to_calc_size(em, rem) {
            CalcSize::Linear {
                percent: 0.0,
                length,
            } => TextIndent::Length(length),
            CalcSize::Linear { percent, length } if length.raw() == 0.0 => {
                TextIndent::Percent(percent)
            }
            other => TextIndent::Calc(Arc::new(other)),
        },
        other => TextIndent::Length(other.resolve(em, rem, em)),
    }
}

fn resolve_decoration_thickness(
    raw: &RawTextDecorationThickness,
    em: Pt,
    rem: Pt,
) -> TextDecorationThickness {
    match raw {
        RawTextDecorationThickness::Auto => TextDecorationThickness::Auto,
        RawTextDecorationThickness::FromFont => TextDecorationThickness::FromFont,
        RawTextDecorationThickness::Length(Length::Percent(p)) => {
            TextDecorationThickness::Percent(*p)
        }
        RawTextDecorationThickness::Length(len) => {
            TextDecorationThickness::Length(Pt(len.resolve(em, rem, em).raw().max(0.0)))
        }
    }
}

fn resolve_background_position(pos: &RawBackgroundPosition, em: Pt, rem: Pt) -> BackgroundPosition {
    BackgroundPosition {
        x: resolve_len_or_pct(&pos.x, em, rem),
        y: resolve_len_or_pct(&pos.y, em, rem),
    }
}

fn resolve_background_size(sz: &RawBackgroundSize, em: Pt, rem: Pt) -> BackgroundSize {
    match sz {
        RawBackgroundSize::Auto => BackgroundSize::Auto,
        RawBackgroundSize::Cover => BackgroundSize::Cover,
        RawBackgroundSize::Contain => BackgroundSize::Contain,
        RawBackgroundSize::Explicit(w, h) => BackgroundSize::Explicit(
            w.as_ref().map(|l| resolve_len_or_pct(l, em, rem)),
            h.as_ref().map(|l| resolve_len_or_pct(l, em, rem)),
        ),
    }
}

fn resolve_gradient_stops(
    stops: &[RawGradientStop],
    current_color: Color,
    em: Pt,
    rem: Pt,
) -> Vec<GradientStop> {
    stops
        .iter()
        .map(|s| GradientStop {
            color: resolve_color_val(s.color, current_color),
            position: s.position.as_ref().map(|l| resolve_len_or_pct(l, em, rem)),
        })
        .collect()
}

fn resolve_background_image(
    raw: &RawBackgroundImage,
    current_color: Color,
    em: Pt,
    rem: Pt,
) -> BackgroundImage {
    match raw {
        RawBackgroundImage::None => BackgroundImage::None,
        RawBackgroundImage::Url(u) => BackgroundImage::Url(u.clone()),
        RawBackgroundImage::LinearGradient {
            direction,
            stops,
            repeating,
        } => BackgroundImage::LinearGradient {
            direction: *direction,
            stops: resolve_gradient_stops(stops, current_color, em, rem),
            repeating: *repeating,
        },
        RawBackgroundImage::RadialGradient {
            shape,
            size,
            position,
            stops,
            repeating,
        } => {
            let resolved_size = match size {
                RawRadialSize::ClosestSide => RadialSize::ClosestSide,
                RawRadialSize::FarthestSide => RadialSize::FarthestSide,
                RawRadialSize::ClosestCorner => RadialSize::ClosestCorner,
                RawRadialSize::FarthestCorner => RadialSize::FarthestCorner,
                RawRadialSize::Explicit(a, b) => RadialSize::Explicit(
                    resolve_len_or_pct(a, em, rem),
                    b.as_ref().map(|l| resolve_len_or_pct(l, em, rem)),
                ),
            };
            BackgroundImage::RadialGradient {
                shape: *shape,
                size: resolved_size,
                position: resolve_background_position(position, em, rem),
                stops: resolve_gradient_stops(stops, current_color, em, rem),
                repeating: *repeating,
            }
        }
        RawBackgroundImage::ConicGradient {
            from_angle,
            position,
            stops,
            repeating,
        } => BackgroundImage::ConicGradient {
            from_angle: *from_angle,
            position: resolve_background_position(position, em, rem),
            stops: resolve_gradient_stops(stops, current_color, em, rem),
            repeating: *repeating,
        },
    }
}

fn resolve_transform_op(op: &RawTransformOp, em: Pt, rem: Pt) -> TransformOp {
    match op {
        RawTransformOp::Translate(tx, ty) => TransformOp::Translate(
            resolve_len_or_pct(tx, em, rem),
            resolve_len_or_pct(ty, em, rem),
        ),
        RawTransformOp::Scale(sx, sy) => TransformOp::Scale(*sx, *sy),
        RawTransformOp::Rotate(rad) => TransformOp::Rotate(*rad),
        RawTransformOp::Skew(ax, ay) => TransformOp::Skew(*ax, *ay),
        RawTransformOp::Matrix(mat) => TransformOp::Matrix(*mat),
    }
}

fn resolve_size_len(sz: &SizeLength, em: Pt, rem: Pt) -> SizeValue {
    match sz {
        SizeLength::Auto => SizeValue::Auto,
        SizeLength::Length(Length::Percent(p)) => SizeValue::Percent(*p),
        SizeLength::Length(Length::Calc(expr)) => simplify_calc_size(expr.to_calc_size(em, rem)),
        SizeLength::Length(len) => SizeValue::Length(len.resolve(em, rem, em)),
    }
}

fn resolve_inset_len(sz: &SizeLength, em: Pt, rem: Pt) -> InsetValue {
    match sz {
        SizeLength::Auto => InsetValue::Auto,
        SizeLength::Length(Length::Percent(p)) => InsetValue::Percent(*p),
        SizeLength::Length(Length::Calc(expr)) => match expr.to_calc_size(em, rem) {
            CalcSize::Linear {
                percent: 0.0,
                length,
            } => InsetValue::Length(length),
            CalcSize::Linear { percent, length } if length.raw() == 0.0 => {
                InsetValue::Percent(percent)
            }
            other => InsetValue::Calc(Arc::new(other)),
        },
        SizeLength::Length(len) => InsetValue::Length(len.resolve(em, rem, em)),
    }
}

fn resolve_margin_as_inset(m: &MarginLength, em: Pt, rem: Pt) -> InsetValue {
    match m {
        MarginLength::Auto => InsetValue::Auto,
        MarginLength::Length(len) => resolve_inset_len(&SizeLength::Length(len.clone()), em, rem),
    }
}

fn simplify_calc_size(calc: CalcSize) -> SizeValue {
    match calc {
        CalcSize::Linear {
            percent: 0.0,
            length,
        } => SizeValue::Length(length),
        CalcSize::Linear { percent, length } if length.raw() == 0.0 => SizeValue::Percent(percent),
        other => SizeValue::Calc(Arc::new(other)),
    }
}

fn resolve_gap_len(len: &Length, em: Pt, rem: Pt) -> SizeValue {
    match len {
        Length::Percent(p) => SizeValue::Percent(*p),
        Length::Calc(expr) => simplify_calc_size(expr.to_calc_size(em, rem)),
        other => SizeValue::Length(Pt(other.resolve(em, rem, em).raw().max(0.0))),
    }
}

fn resolve_grid_breadth(b: &RawGridTrackBreadth, em: Pt, rem: Pt) -> GridTrackBreadth {
    match b {
        RawGridTrackBreadth::Auto => GridTrackBreadth::Auto,
        RawGridTrackBreadth::MinContent => GridTrackBreadth::MinContent,
        RawGridTrackBreadth::MaxContent => GridTrackBreadth::MaxContent,
        RawGridTrackBreadth::Fr(fr) => GridTrackBreadth::Fr(*fr),
        RawGridTrackBreadth::Length(Length::Percent(p)) => GridTrackBreadth::Percent(*p),
        RawGridTrackBreadth::Length(Length::Calc(expr)) => match expr.to_calc_size(em, rem) {
            CalcSize::Linear {
                percent: 0.0,
                length,
            } => GridTrackBreadth::Length(Pt(length.raw().max(0.0))),
            CalcSize::Linear { percent, length } if length.raw() == 0.0 => {
                GridTrackBreadth::Percent(percent.max(0.0))
            }
            other => GridTrackBreadth::Length(Pt(other.evaluate(Pt::ZERO).raw().max(0.0))),
        },
        RawGridTrackBreadth::Length(len) => {
            GridTrackBreadth::Length(Pt(len.resolve(em, rem, em).raw().max(0.0)))
        }
    }
}

fn resolve_grid_track_size(sz: &RawGridTrackSize, em: Pt, rem: Pt) -> GridTrackSize {
    match sz {
        RawGridTrackSize::Single(b) => GridTrackSize::Single(resolve_grid_breadth(b, em, rem)),
        RawGridTrackSize::MinMax(min_b, max_b) => GridTrackSize::MinMax(
            resolve_grid_breadth(min_b, em, rem),
            resolve_grid_breadth(max_b, em, rem),
        ),
    }
}

fn resolve_grid_track_entry(entry: &RawGridTrackEntry, em: Pt, rem: Pt) -> GridTrackEntry {
    match entry {
        RawGridTrackEntry::Single(sz) => {
            GridTrackEntry::Single(resolve_grid_track_size(sz, em, rem))
        }
        RawGridTrackEntry::Repeat(count, tracks) => GridTrackEntry::Repeat(
            *count,
            tracks
                .iter()
                .map(|t| resolve_grid_track_size(t, em, rem))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Display, PageSize, TextAlign};

    #[test]
    fn cascades_specificity_inheritance_inline_and_important() {
        let html = r#"
            <!DOCTYPE html>
            <html>
              <head>
                <style>
                  @page { size: letter; margin: 1in 0.5in; }
                  body { color: #112233; font-family: Georgia, serif; font-size: 10pt; }
                  p { color: red; margin: 8pt 12pt; }
                  .highlight { color: blue; padding: 1em; border-bottom: 2px solid; }
                  #lead { color: green; }
                  .override { color: purple !important; }
                </style>
              </head>
              <body>
                <p id="lead" class="highlight">Lead text</p>
                <p class="highlight override" style="color: orange;">Inline vs important</p>
                <p><span>Inherited</span></p>
              </body>
            </html>
        "#;

        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            crate::parser::parse_stylesheet_into(&css, &mut sheet);
        }
        let tree = resolve_styles(&doc, &sheet, PageStyle::default());

        // @page resolved
        assert_eq!(tree.page.size, PageSize::LETTER);
        assert!((tree.page.margin.top.raw() - 72.0).abs() < 0.01);
        assert!((tree.page.margin.right.raw() - 36.0).abs() < 0.01);

        // <style> is hidden by UA stylesheet
        let style_el = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.tag == "style"))
            .unwrap();
        assert_eq!(tree.get(style_el).display, Display::None);

        // #lead beats .highlight and p; border-bottom uses currentColor (green) & 2px = 1.5pt; padding 1em = 10pt
        let lead = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.id() == Some("lead")))
            .unwrap();
        let lead_style = tree.get(lead);
        assert_eq!(lead_style.color, Color::rgb(0, 128, 0));
        assert_eq!(lead_style.font_family.as_ref(), &["Georgia", "serif"]);
        assert!((lead_style.padding.top.raw() - 10.0).abs() < 0.01);
        assert_eq!(lead_style.borders.bottom.style, BorderStyle::Solid);
        assert!((lead_style.borders.bottom.width.raw() - 1.5).abs() < 0.01);
        assert_eq!(lead_style.borders.bottom.color, Color::rgb(0, 128, 0));

        // Author !important beats inline normal style
        let override_p = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.has_class("override")))
            .unwrap();
        assert_eq!(tree.get(override_p).color, Color::rgb(128, 0, 128));

        // <span> inherits color and font-size from <p> / <body>, does NOT inherit margin
        let span = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.tag == "span"))
            .unwrap();
        let span_style = tree.get(span);
        assert_eq!(span_style.display, Display::Inline);
        assert_eq!(span_style.color, Color::rgb(255, 0, 0));
        assert_eq!(span_style.margin, Edges::default());
        assert_eq!(span_style.text_align, TextAlign::Start);
    }

    #[test]
    fn cascades_table_properties_width_and_auto_margins() {
        let html = r#"
            <style>
              table { width: 42%; margin-left: auto; border-collapse: collapse; table-layout: fixed; caption-side: bottom; }
              td { border-bottom: hidden; vertical-align: bottom; }
              th { text-transform: uppercase; }
              table.sep { border-collapse: separate; border-spacing: 4pt 8pt; }
            </style>
            <table>
              <caption>Summary</caption>
              <thead><tr><th>Item</th></tr></thead>
              <tbody><tr><td>Val</td></tr></tbody>
            </table>
            <table class="sep"><tr><td>A</td></tr></table>
        "#;

        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            crate::parser::parse_stylesheet_into(&css, &mut sheet);
        }
        let tree = resolve_styles(&doc, &sheet, PageStyle::default());

        let tables: Vec<NodeId> = doc
            .descendants(doc.root())
            .filter(|&id| doc.element(id).is_some_and(|e| e.tag == "table"))
            .collect();
        let t1 = tree.get(tables[0]);
        assert_eq!(t1.width, SizeValue::Percent(42.0));
        assert!(t1.margin_left_auto);
        assert!(!t1.margin_right_auto);
        assert_eq!(t1.border_collapse, crate::BorderCollapse::Collapse);
        assert_eq!(t1.table_layout, crate::TableLayout::Fixed);
        assert_eq!(t1.caption_side, crate::CaptionSide::Bottom);

        let thead = doc
            .descendants(tables[0])
            .find(|&id| doc.element(id).is_some_and(|e| e.tag == "thead"))
            .unwrap();
        assert_eq!(tree.get(thead).display, Display::TableHeaderGroup);

        let td = doc
            .descendants(tables[0])
            .find(|&id| doc.element(id).is_some_and(|e| e.tag == "td"))
            .unwrap();
        // `border-collapse` is inherited from `table`.
        assert_eq!(
            tree.get(td).border_collapse,
            crate::BorderCollapse::Collapse
        );
        assert_eq!(tree.get(td).borders.bottom.style, BorderStyle::Hidden);
        assert_eq!(tree.get(td).vertical_align, crate::VerticalAlign::Bottom);

        let t2 = tree.get(tables[1]);
        assert_eq!(t2.border_collapse, crate::BorderCollapse::Separate);
        assert!((t2.border_spacing.0.raw() - 4.0).abs() < 0.01);
        assert!((t2.border_spacing.1.raw() - 8.0).abs() < 0.01);
    }

    #[test]
    fn cascades_flex_grid_sizing_and_border_radius_properties() {
        let html = r#"
            <style>
              .flex { display: flex; flex-flow: row wrap; justify-content: space-between; align-items: center; gap: 6pt 12pt; border-radius: 6pt; }
              .item { flex: 1; order: -1; box-sizing: border-box; max-width: 50%; }
              .grid { display: grid; grid-template-columns: 100pt repeat(2, minmax(40pt, 1fr)); grid-auto-flow: row dense; }
              .span { grid-column: 1 / span 2; grid-row: 2; }
              img { object-fit: cover; aspect-ratio: 16 / 9; }
            </style>
            <div class="flex"><div class="item">A</div></div>
            <div class="grid"><div class="span">B</div><img src="x.png" /></div>
        "#;

        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            crate::parser::parse_stylesheet_into(&css, &mut sheet);
        }
        let tree = resolve_styles(&doc, &sheet, PageStyle::default());

        let flex_id = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.has_class("flex")))
            .unwrap();
        let fs = tree.get(flex_id);
        assert_eq!(fs.display, Display::Flex);
        assert_eq!(fs.flex_direction, crate::FlexDirection::Row);
        assert_eq!(fs.flex_wrap, crate::FlexWrap::Wrap);
        assert_eq!(fs.justify_content, crate::JustifyContent::SpaceBetween);
        assert_eq!(fs.align_items, crate::AlignItems::Center);
        assert_eq!(fs.row_gap, SizeValue::Length(Pt(6.0)));
        assert_eq!(fs.column_gap, SizeValue::Length(Pt(12.0)));
        assert_eq!(fs.border_radius, CornerRadii::uniform(Pt(6.0)));

        let item_id = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.has_class("item")))
            .unwrap();
        let is = tree.get(item_id);
        assert!((is.flex_grow - 1.0).abs() < 1e-4);
        assert!((is.flex_shrink - 1.0).abs() < 1e-4);
        assert_eq!(is.flex_basis, SizeValue::Length(Pt::ZERO));
        assert_eq!(is.order, -1);
        assert_eq!(is.box_sizing, crate::BoxSizing::BorderBox);
        assert_eq!(is.max_width, SizeValue::Percent(50.0));

        let grid_id = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.has_class("grid")))
            .unwrap();
        let gs = tree.get(grid_id);
        assert_eq!(gs.display, Display::Grid);
        assert_eq!(gs.grid_template_columns.len(), 2);
        assert_eq!(gs.grid_auto_flow, crate::GridAutoFlow::RowDense);

        let span_id = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.has_class("span")))
            .unwrap();
        let ss = tree.get(span_id);
        assert_eq!(ss.grid_column_start, crate::GridLinePlacement::Line(1));
        assert_eq!(ss.grid_column_end, crate::GridLinePlacement::Span(2));
        assert_eq!(ss.grid_row_start, crate::GridLinePlacement::Line(2));

        let img_id = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.tag == "img"))
            .unwrap();
        let ims = tree.get(img_id);
        assert_eq!(ims.object_fit, crate::ObjectFit::Cover);
        assert!((ims.aspect_ratio.unwrap() - (16.0 / 9.0)).abs() < 1e-4);
    }

    #[test]
    fn resolves_paged_media_selectors_margin_boxes_and_gcpm_properties() {
        let html = r#"
            <style>
              @page {
                size: A4;
                margin: 20mm;
                @top-left { content: "Doc Header"; font-size: 8pt; }
                @bottom-center { content: "Page " counter(page) " of " counter(pages); }
              }
              @page :first {
                @top-left { content: none; }
              }
              @page :left {
                margin-left: 25mm;
                @top-left { content: string(chapter, first); }
              }
              @page :right {
                margin-right: 25mm;
                @top-right { content: element(running-hdr, last); }
              }
              @page landscape {
                size: A4 landscape;
              }
              .hdr { position: running(running-hdr); }
              h1 { string-set: chapter content(text); bookmark-state: closed; }
              .wide { page: landscape; }
              .no-bm { bookmark-level: none; }
            </style>
            <div class="hdr">Running</div>
            <h1>Chapter One</h1>
            <h2 class="no-bm">Hidden Bookmark</h2>
            <section class="wide"><p>Wide Table</p></section>
        "#;

        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            crate::parser::parse_stylesheet_into(&css, &mut sheet);
        }
        let tree = resolve_styles(&doc, &sheet, PageStyle::default());

        // Page 1 (:first + :right): `:first` (0,1,0) beats `:right` (0,0,1), so `@top-left` is suppressed!
        let p1 = tree.resolve_page(1, None, false);
        assert!(p1.margin_box(MarginBoxKind::TopLeft).is_none());
        assert!(p1.margin_box(MarginBoxKind::TopRight).is_some());
        assert!(p1.margin_box(MarginBoxKind::BottomCenter).is_some());
        assert!((p1.page.margin.right.raw() - Pt::from_mm(25.0).raw()).abs() < 0.01);

        // Page 2 (:left): gets left margin 25mm and `string(chapter, first)` in `@top-left`.
        let p2 = tree.resolve_page(2, None, false);
        assert!((p2.page.margin.left.raw() - Pt::from_mm(25.0).raw()).abs() < 0.01);
        let p2_tl = p2.margin_box(MarginBoxKind::TopLeft).unwrap();
        assert_eq!(
            p2_tl.style.content,
            ContentValue::Items(vec![crate::ContentItem::StringRef {
                name: String::from("chapter"),
                policy: crate::StringPolicy::First,
            }])
        );

        // Named page `landscape` overrides size to A4 landscape.
        let p_land = tree.resolve_page(3, Some("landscape"), false);
        assert_eq!(p_land.page.size, PageSize::A4.landscape());

        // GCPM element properties.
        let hdr = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.has_class("hdr")))
            .unwrap();
        assert_eq!(
            tree.get(hdr).position,
            crate::Position::Running(String::from("running-hdr"))
        );

        let h1 = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.tag == "h1"))
            .unwrap();
        assert_eq!(tree.get(h1).bookmark_level, crate::BookmarkLevel::Level(1));
        assert_eq!(tree.get(h1).bookmark_state, crate::BookmarkState::Closed);
        assert_eq!(tree.get(h1).string_set.len(), 1);
        assert_eq!(tree.get(h1).string_set[0].name, "chapter");

        let h2 = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.has_class("no-bm")))
            .unwrap();
        assert_eq!(tree.get(h2).bookmark_level, crate::BookmarkLevel::None);

        // `page` property is inherited by `<p>` inside `<section class="wide">`.
        let p_wide = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.tag == "p"))
            .unwrap();
        assert_eq!(tree.get(p_wide).page.as_deref(), Some("landscape"));
    }

    #[test]
    fn cascades_positioning_floats_toc_and_footnotes() {
        let html = r##"
            <!DOCTYPE html>
            <html>
              <head>
                <style>
                  @page {
                    size: A4;
                    counter-reset: footnote;
                    @footnote {
                      border-top: 1pt solid #334155;
                      padding-top: 6pt;
                      margin-top: 12pt;
                    }
                  }
                  .rel { position: relative; top: -4pt; left: 10pt; z-index: 3; }
                  .abs { position: absolute; inset: 5pt 10pt auto 15pt; z-index: -2; }
                  .fix { position: fixed; bottom: 0; right: 20%; z-index: 10; }
                  .fl { float: left; clear: right; }
                  .clr { clear: both; }
                  .toc a::after { content: leader(dotted) " " target-counter(attr(href), page, lower-roman); }
                  .fn { float: footnote; }
                  .fn::footnote-call { content: "[" counter(footnote) "]"; vertical-align: super; }
                  .fn::footnote-marker { content: counter(footnote) ") "; }
                </style>
              </head>
              <body>
                <div class="rel"><div class="abs">Abs</div></div>
                <div class="fix">Watermark</div>
                <div class="fl">Float</div>
                <div class="clr">Clear</div>
                <div class="toc"><a href="#ch1">Chapter 1</a></div>
                <p>Body<span class="fn">Note text</span></p>
              </body>
            </html>
        "##;

        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            crate::parser::parse_stylesheet_into(&css, &mut sheet);
        }
        let tree = resolve_styles(&doc, &sheet, PageStyle::default());

        let find_class = |cls: &str| {
            doc.descendants(doc.root())
                .find(|&id| doc.element(id).is_some_and(|e| e.has_class(cls)))
                .unwrap()
        };

        let rel = tree.get(find_class("rel"));
        assert_eq!(rel.position, crate::Position::Relative);
        assert_eq!(rel.top, InsetValue::Length(Pt(-4.0)));
        assert_eq!(rel.left, InsetValue::Length(Pt(10.0)));
        assert_eq!(rel.z_index, crate::ZIndex::Integer(3));

        let abs = tree.get(find_class("abs"));
        assert_eq!(abs.position, crate::Position::Absolute);
        assert_eq!(abs.top, InsetValue::Length(Pt(5.0)));
        assert_eq!(abs.right, InsetValue::Length(Pt(10.0)));
        assert_eq!(abs.bottom, InsetValue::Auto);
        assert_eq!(abs.left, InsetValue::Length(Pt(15.0)));
        assert_eq!(abs.z_index, crate::ZIndex::Integer(-2));

        let fix = tree.get(find_class("fix"));
        assert_eq!(fix.position, crate::Position::Fixed);
        assert_eq!(fix.bottom, InsetValue::Length(Pt::ZERO));
        assert_eq!(fix.right, InsetValue::Percent(20.0));
        assert_eq!(fix.z_index, crate::ZIndex::Integer(10));

        let fl = tree.get(find_class("fl"));
        assert_eq!(fl.float_mode, FloatMode::Left);
        assert_eq!(fl.clear, crate::ClearMode::Right);

        let clr = tree.get(find_class("clr"));
        assert_eq!(clr.clear, crate::ClearMode::Both);

        let toc_a = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.tag == "a"))
            .unwrap();
        let after = tree
            .after_style(toc_a)
            .expect("expected ::after on ToC link");
        assert_eq!(
            after.content,
            ContentValue::Items(vec![
                crate::ContentItem::Leader(crate::LeaderPattern::Dotted),
                crate::ContentItem::Literal(String::from(" ")),
                crate::ContentItem::TargetCounter {
                    target: crate::TargetRef::Attr(String::from("href")),
                    counter: String::from("page"),
                    style: crate::CounterStyle::LowerRoman,
                },
            ])
        );

        let fn_id = find_class("fn");
        assert_eq!(tree.get(fn_id).float_mode, FloatMode::Footnote);
        let call = tree
            .footnote_call_style(fn_id)
            .expect("expected ::footnote-call");
        assert_eq!(call.vertical_align, crate::VerticalAlign::Super);
        assert!(tree.footnote_marker_style(fn_id).is_some());

        let page1 = tree.resolve_page(1, None, false);
        assert_eq!(page1.footnote_counter_reset, Some(0));
        assert_eq!(page1.footnote_area.borders.top.style, BorderStyle::Solid);
        assert!((page1.footnote_area.padding.top.raw() - 6.0).abs() < 0.01);
        assert!((page1.footnote_area.margin.top.raw() - 12.0).abs() < 0.01);
    }

    #[test]
    fn cascades_custom_properties_var_and_calc_including_paged_media() {
        let html = r#"
            <!DOCTYPE html>
            <html>
              <head>
                <style>
                  :root {
                    --brand: #1e40af;
                    --space: 8pt;
                    --page-margin: calc(10mm + 5mm);
                    --cycle-a: var(--cycle-b);
                    --cycle-b: var(--cycle-a);
                  }
                  @page {
                    size: A4;
                    margin: var(--page-margin);
                    @top-left {
                      content: "Report";
                      color: var(--brand);
                      font-size: calc(var(--space) + 1pt);
                    }
                  }
                  .card {
                    --space: 12pt;
                    color: var(--brand);
                    padding: var(--space) calc(var(--space) * 2);
                    border-bottom: 2px solid var(--brand);
                    width: calc(100% - var(--space) * 2);
                    max-width: min(100%, 400pt);
                    font-size: clamp(10pt, 1.5rem, 16pt);
                  }
                  .child {
                    margin-top: var(--space);
                    color: var(--cycle-a, #dc2626);
                  }
                </style>
              </head>
              <body>
                <div class="card">
                  <p class="child" style="padding-left: calc(var(--space) / 2);">Hello</p>
                </div>
              </body>
            </html>
        "#;

        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            crate::parser::parse_stylesheet_into(&css, &mut sheet);
        }
        let tree = resolve_styles(&doc, &sheet, PageStyle::default());

        // @page resolved `var(--page-margin)` = `calc(10mm + 5mm)` = 15mm!
        let p1 = tree.resolve_page(1, None, false);
        assert!((p1.page.margin.top.raw() - Pt::from_mm(15.0).raw()).abs() < 0.05);
        let tl = p1.margin_box(MarginBoxKind::TopLeft).unwrap();
        assert_eq!(tl.style.color, Color::rgb(30, 64, 175));
        assert!(
            (tl.style.font_size.raw() - 9.0).abs() < 0.05,
            "expected 9pt, got {:?}",
            tl.style.font_size
        );

        let card = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.has_class("card")))
            .unwrap();
        let cs = tree.get(card);
        assert_eq!(cs.color, Color::rgb(30, 64, 175));
        assert!((cs.padding.top.raw() - 12.0).abs() < 0.01);
        assert!((cs.padding.right.raw() - 24.0).abs() < 0.01);
        assert_eq!(cs.borders.bottom.color, Color::rgb(30, 64, 175));
        assert!((cs.width.resolve(Pt(500.0)).unwrap().raw() - 476.0).abs() < 0.01);
        assert!((cs.max_width.resolve(Pt(500.0)).unwrap().raw() - 400.0).abs() < 0.01);
        assert!((cs.max_width.resolve(Pt(300.0)).unwrap().raw() - 300.0).abs() < 0.01);
        // clamp(10pt, 1.5 * 12pt = 18pt, 16pt) == 16pt
        assert!((cs.font_size.raw() - 16.0).abs() < 0.01);

        // Child inherits scoped `--space: 12pt`, uses fallback on cyclic var, and evaluates inline `calc(var(--space) / 2)`.
        let child = doc
            .descendants(doc.root())
            .find(|&id| doc.element(id).is_some_and(|e| e.has_class("child")))
            .unwrap();
        let chs = tree.get(child);
        assert!((chs.margin.top.raw() - 12.0).abs() < 0.01);
        assert_eq!(chs.color, Color::rgb(220, 38, 38));
        assert!((chs.padding.left.raw() - 6.0).abs() < 0.01);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn cascades_everyday_css_typography_lists_backgrounds_shadows_and_transforms() {
        use crate::visual::{
            GradientDirection, Overflow, OverflowWrap, RadialShape, Visibility, WhiteSpace,
            WordBreak, compute_transform_matrix,
        };

        let html = r#"
            <html>
              <head>
                <style>
                  :root { --accent: #ef4444; }
                  .typo {
                    text-decoration: underline wavy var(--accent) 2px;
                    white-space: pre-wrap;
                    overflow-wrap: break-word;
                    word-break: break-all;
                    text-indent: 24pt;
                    text-transform: capitalize;
                  }
                  .box {
                    overflow: hidden;
                    opacity: 0.65;
                    visibility: hidden;
                    background: linear-gradient(45deg, #1d4ed8, #9333ea 50%, #ec4899),
                                radial-gradient(circle at center, #fff, transparent);
                    background-size: cover;
                    background-repeat: no-repeat;
                    box-shadow: 0 4pt 12pt -2pt rgba(0, 0, 0, 0.25), inset 0 1pt 2pt #ffffff;
                    transform: translate(10pt, 20%) rotate(90deg) scale(2);
                    transform-origin: left top;
                  }
                  .box .shown { visibility: visible; }
                  .badge::before { content: "[" attr(data-code) "] "; color: var(--accent); }
                  .badge:after { content: "!"; display: block; }
                  .empty-pe::before { content: none; }
                  ul.custom { list-style: square inside; }
                  ol.roman { list-style-type: lower-roman; list-style-position: outside; }
                </style>
              </head>
              <body>
                <p class="typo">hello world</p>
                <div class="box"><span class="shown">Visible child</span></div>
                <div class="badge" data-code="OK">Body</div>
                <div class="empty-pe">No pseudo</div>
                <ul class="custom"><li>One</li></ul>
                <ol class="roman"><li>Two</li></ol>
              </body>
            </html>
        "#;

        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            crate::parser::parse_stylesheet_into(&css, &mut sheet);
        }
        let tree = resolve_styles(&doc, &sheet, PageStyle::default());

        let find_class = |cls: &str| {
            doc.descendants(doc.root())
                .find(|&id| doc.element(id).is_some_and(|e| e.has_class(cls)))
                .unwrap()
        };

        let typo = tree.get(find_class("typo"));
        assert!(typo.text_decoration.line.underline);
        assert!(!typo.text_decoration.line.line_through);
        assert_eq!(typo.text_decoration.style, TextDecorationStyle::Wavy);
        assert_eq!(typo.text_decoration.color, Some(Color::rgb(239, 68, 68)));
        assert_eq!(
            typo.text_decoration.thickness,
            TextDecorationThickness::Length(Pt::from_px(2.0))
        );
        assert_eq!(typo.white_space, WhiteSpace::PreWrap);
        assert_eq!(typo.overflow_wrap, OverflowWrap::BreakWord);
        assert_eq!(typo.word_break, WordBreak::BreakAll);
        assert_eq!(typo.text_indent, TextIndent::Length(Pt(24.0)));
        assert_eq!(typo.text_transform, crate::TextTransform::Capitalize);

        let box_style = tree.get(find_class("box"));
        assert_eq!(box_style.overflow_x, Overflow::Hidden);
        assert_eq!(box_style.overflow_y, Overflow::Hidden);
        assert!((box_style.opacity - 0.65).abs() < 1e-4);
        assert_eq!(box_style.visibility, Visibility::Hidden);
        assert_eq!(box_style.background_images.len(), 2);
        assert!(matches!(
            &box_style.background_images[0],
            BackgroundImage::LinearGradient {
                direction: GradientDirection::Angle(deg),
                stops,
                repeating: false,
            } if (*deg - 45.0).abs() < 1e-3 && stops.len() == 3
        ));
        assert!(matches!(
            &box_style.background_images[1],
            BackgroundImage::RadialGradient {
                shape: RadialShape::Circle,
                ..
            }
        ));
        assert_eq!(box_style.background_size, BackgroundSize::Cover);
        assert_eq!(box_style.background_repeat, BackgroundRepeat::NoRepeat);
        assert_eq!(box_style.box_shadows.len(), 2);
        assert!(!box_style.box_shadows[0].inset);
        assert!(box_style.box_shadows[1].inset);
        assert_eq!(box_style.transform.len(), 3);
        let mat = compute_transform_matrix(
            &box_style.transform,
            box_style.transform_origin,
            0.0,
            0.0,
            100.0,
            50.0,
        );
        // Translate(10, 10) * Rotate(90deg) * Scale(2, 2): maps (1, 0) -> (10, 12), (0, 0) -> (10, 10)
        assert!((mat[4] - 10.0).abs() < 1e-3);
        assert!((mat[5] - 10.0).abs() < 1e-3);

        // Descendant overrides inherited `visibility: hidden` back to `visible`.
        assert_eq!(
            tree.get(find_class("shown")).visibility,
            Visibility::Visible
        );

        // `::before` and `:after` pseudo-elements resolved (with `var(--accent)`!).
        let badge_id = find_class("badge");
        let before = tree.before_style(badge_id).expect("expected ::before");
        assert_eq!(before.display, Display::Inline);
        assert_eq!(before.color, Color::rgb(239, 68, 68));
        let after = tree.after_style(badge_id).expect("expected :after");
        assert_eq!(after.display, Display::Block);
        assert!(tree.before_style(find_class("empty-pe")).is_none());

        // List styles inherit to `<li>`.
        let ul_style = tree.get(find_class("custom"));
        assert_eq!(ul_style.list_style_type, ListStyleType::Square);
        assert_eq!(ul_style.list_style_position, ListStylePosition::Inside);
        let ol_style = tree.get(find_class("roman"));
        assert_eq!(ol_style.list_style_type, ListStyleType::LowerRoman);
        assert_eq!(ol_style.list_style_position, ListStylePosition::Outside);
    }

    #[test]
    fn cascades_layer_precedence_normal_important_nested_and_page() {
        let html = r#"
            <style>
              @layer a, b;
              @layer a.sub {
                .sub-test { color: red; }
                .imp-test { color: green !important; }
              }
              @layer a {
                #high { color: red; }
                .sub-test { color: blue; }
                .imp-test { color: orange !important; }
              }
              @layer b {
                p.low { color: green; }
                .imp-test { color: purple !important; }
                .imp-vs-unlayered { color: cyan !important; }
              }
              @layer {
                .anon { color: magenta; }
              }
              .anon { color: black; }
              .imp-vs-unlayered { color: brown !important; }
              .unlayered-wins { color: teal; }
              @layer b {
                #layered-id { color: red; }
              }
              @layer a {
                @page { size: A5; bleed: 1mm; marks: cross; }
              }
              @layer b {
                @page { size: letter; bleed: 3mm; }
              }
            </style>
            <body>
              <p id="high" class="low">Normal layer beats specificity</p>
              <p class="sub-test">Parent layer beats sub-layer</p>
              <p class="imp-test">Earlier sub-layer !important beats later layers</p>
              <p class="imp-vs-unlayered">Layered !important beats unlayered !important</p>
              <p id="layered-id" class="unlayered-wins">Unlayered beats layered</p>
              <p class="anon">Unlayered beats anonymous layer</p>
            </body>
        "#;

        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            crate::parser::parse_stylesheet_into(&css, &mut sheet);
        }
        let tree = resolve_styles(&doc, &sheet, PageStyle::default());

        let by_id = |id: &str| {
            doc.descendants(doc.root())
                .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
                .unwrap()
        };
        let by_class = |cls: &str| {
            doc.descendants(doc.root())
                .find(|&n| doc.element(n).is_some_and(|e| e.has_class(cls)))
                .unwrap()
        };

        // Layer b `p.low` beats layer a `#high` (normal).
        assert_eq!(tree.get(by_id("high")).color, Color::rgb(0, 128, 0));
        // Layer `a` direct rule beats sub-layer `a.sub`.
        assert_eq!(tree.get(by_class("sub-test")).color, Color::rgb(0, 0, 255));
        // Reversed `!important`: `a.sub` (rank 0) beats `a` (rank 1) and `b` (rank 2).
        assert_eq!(tree.get(by_class("imp-test")).color, Color::rgb(0, 128, 0));
        // Layered `!important` beats unlayered `!important`.
        assert_eq!(
            tree.get(by_class("imp-vs-unlayered")).color,
            Color::rgb(0, 255, 255)
        );
        // Unlayered normal beats layered `#id`.
        assert_eq!(tree.get(by_id("layered-id")).color, Color::rgb(0, 128, 128));
        // Unlayered normal beats anonymous layer.
        assert_eq!(tree.get(by_class("anon")).color, Color::rgb(0, 0, 0));

        // `@page` respects layer order (layer b overrides layer a).
        let p1 = tree.resolve_page(1, None, false);
        assert_eq!(p1.page.size, crate::PageSize::LETTER);
        assert_eq!(p1.bleed, PageBleed::Length(Pt::from_mm(3.0)));
        assert_eq!(
            p1.marks,
            PageMarks {
                crop: false,
                cross: true
            }
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn cascades_nesting_first_letter_first_line_and_all_v030_properties() {
        use crate::modern::{
            BoxDecorationBreak, ClipFillRule, ColumnCount, ColumnFill, ColumnSpan,
            FontFeatureSetting, Hyphens, NumericFigure, NumericSpacing, TextOverflow,
        };

        let html = r#"
            <style>
              :root {
                --bleed: 4mm;
                --ink: device-cmyk(0 1 1 0);
                --gap: 12pt;
              }
              @page {
                size: A4;
                bleed: var(--bleed);
                marks: crop cross;
                background-color: device-cmyk(0 0 0 0.05);
              }
              .article {
                columns: 3 120pt;
                column-gap: calc(var(--gap) + 4pt);
                column-rule: 1pt solid var(--ink);
                column-fill: auto;
                hyphens: auto;
                font-feature-settings: "tnum" 1, "liga" off;
                font-variant-numeric: tabular-nums lining-nums slashed-zero;
                word-spacing: 0.25em;
                color: var(--ink);
                background-color: device-cmyk(0.1 0.2 0.3 0.0 / 0.8);
                border: 2pt solid currentColor;
                outline: 1pt dashed device-cmyk(1 0 0 0);
                outline-offset: -2pt;
                box-decoration-break: clone;
                text-overflow: ellipsis;
                clip-path: polygon(evenodd, 0% 0%, 100% 0%, 100% 100%, 0% 100%);
                > h1 { column-span: all; }
                &::first-letter { font-size: 24pt; color: #000; }
                &::first-line { font-weight: 700; }
                span { font-style: italic; }
              }
              .card, .panel {
                .label { letter-spacing: 1pt; }
              }
              .box-override {
                color: #222;
                background-color: #fff;
              }
            </style>
            <body>
              <article class="article">
                <h1>Title</h1>
                <p class="child"><span>Hello</span></p>
                <p class="box-override">Reset CMYK</p>
              </article>
              <div class="panel"><span class="label">Nested list</span></div>
            </body>
        "#;

        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            crate::parser::parse_stylesheet_into(&css, &mut sheet);
        }
        let tree = resolve_styles(&doc, &sheet, PageStyle::default());

        let by_class = |cls: &str| {
            doc.descendants(doc.root())
                .find(|&n| doc.element(n).is_some_and(|e| e.has_class(cls)))
                .unwrap()
        };
        let by_tag = |tag: &str| {
            doc.descendants(doc.root())
                .find(|&n| doc.element(n).is_some_and(|e| e.tag == tag))
                .unwrap()
        };

        // `@page` bleed/marks/CMYK background via `var()`.
        let p1 = tree.resolve_page(1, None, false);
        assert_eq!(p1.bleed, PageBleed::Length(Pt::from_mm(4.0)));
        assert_eq!(
            p1.marks,
            PageMarks {
                crop: true,
                cross: true
            }
        );
        assert_eq!(
            p1.cmyk_background_color,
            Some(CmykColor::new(0.0, 0.0, 0.0, 0.05))
        );

        let art_id = by_class("article");
        let art = tree.get(art_id);
        assert_eq!(art.column_count, ColumnCount::Count(3));
        assert_eq!(art.column_width, ColumnWidth::Length(Pt(120.0)));
        assert_eq!(art.column_gap, SizeValue::Length(Pt(16.0)));
        assert_eq!(art.column_rule.style, BorderStyle::Solid);
        assert_eq!(art.column_rule.width, Pt(1.0));
        assert_eq!(
            art.cmyk_column_rule_color,
            Some(CmykColor::new(0.0, 1.0, 1.0, 0.0))
        );
        assert_eq!(art.column_fill, ColumnFill::Auto);
        assert_eq!(art.hyphens, Hyphens::Auto);
        assert_eq!(
            art.font_feature_settings,
            vec![
                FontFeatureSetting {
                    tag: *b"tnum",
                    value: 1
                },
                FontFeatureSetting {
                    tag: *b"liga",
                    value: 0
                },
            ]
        );
        assert_eq!(
            art.font_variant_numeric.spacing,
            Some(NumericSpacing::TabularNums)
        );
        assert_eq!(
            art.font_variant_numeric.figure,
            Some(NumericFigure::LiningNums)
        );
        assert!(art.font_variant_numeric.slashed_zero);
        assert!((art.word_spacing.raw() - 3.0).abs() < 1e-3); // 0.25em * 12pt
        assert_eq!(art.cmyk_color, Some(CmykColor::new(0.0, 1.0, 1.0, 0.0)));
        assert_eq!(art.color, Color::rgb(255, 0, 0));
        assert_eq!(
            art.cmyk_background_color,
            Some(CmykColor::with_alpha(0.1, 0.2, 0.3, 0.0, 0.8))
        );
        // `currentColor` propagated CMYK to border.
        assert_eq!(
            art.cmyk_border_colors.top,
            Some(CmykColor::new(0.0, 1.0, 1.0, 0.0))
        );
        assert_eq!(art.outline.style, BorderStyle::Dashed);
        assert_eq!(art.outline.width, Pt(1.0));
        assert_eq!(art.outline_offset, Pt(-2.0));
        assert_eq!(
            art.cmyk_outline_color,
            Some(CmykColor::new(1.0, 0.0, 0.0, 0.0))
        );
        assert_eq!(art.box_decoration_break, BoxDecorationBreak::Clone);
        assert_eq!(art.text_overflow, TextOverflow::Ellipsis);
        assert!(matches!(
            &art.clip_path,
            ClipPath::Polygon {
                fill_rule: ClipFillRule::EvenOdd,
                points,
            } if points.len() == 4
        ));

        // Inheritance of hyphens, font-feature-settings, font-variant-numeric, word-spacing, cmyk_color.
        let child = tree.get(by_class("child"));
        assert_eq!(child.hyphens, Hyphens::Auto);
        assert_eq!(child.font_feature_settings.len(), 2);
        assert!(child.font_variant_numeric.slashed_zero);
        assert!((child.word_spacing.raw() - 3.0).abs() < 1e-3);
        assert_eq!(child.cmyk_color, Some(CmykColor::new(0.0, 1.0, 1.0, 0.0)));

        // Non-CMYK override clears `cmyk_color` and `cmyk_background_color`.
        let reset = tree.get(by_class("box-override"));
        assert_eq!(reset.cmyk_color, None);
        assert_eq!(reset.cmyk_background_color, None);

        // Nested rules & pseudo-elements.
        assert_eq!(tree.get(by_tag("h1")).column_span, ColumnSpan::All);
        assert_eq!(
            tree.get(by_tag("span")).font_style,
            crate::FontStyle::Italic
        );
        assert_eq!(tree.first_letter_style(art_id).unwrap().font_size, Pt(24.0));
        assert_eq!(tree.first_letter_style(art_id).unwrap().cmyk_color, None);
        assert_eq!(tree.first_line_style(art_id).unwrap().font_weight, 700);
        assert_eq!(tree.get(by_class("label")).letter_spacing, Pt(1.0));
    }

    #[test]
    fn page_layers_and_deferred_var_respect_cascade_order() {
        let html = r"
            <style>
              :root { --b: 9mm; }
              @layer base, override;
              @layer override {
                @page { size: letter; bleed: 2mm; }
              }
              @layer base {
                @page { size: A5; bleed: var(--b); }
              }
              @page same {
                bleed: var(--b);
                bleed: 4mm;
              }
            </style>
            <body><p>Hello</p></body>
        ";
        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            crate::parser::parse_stylesheet_into(&css, &mut sheet);
        }
        let tree = resolve_styles(&doc, &sheet, PageStyle::default());

        // Legacy `StyleTree::page` respects `@layer` order (`override` beats `base` even though declared first).
        assert_eq!(tree.page.size, crate::PageSize::LETTER);
        // Cross-rule: later layer literal `bleed: 2mm` beats earlier layer `bleed: var(--b)`.
        assert_eq!(
            tree.resolve_page(1, None, false).bleed,
            PageBleed::Length(Pt::from_mm(2.0))
        );
        // Same-rule: later literal `bleed: 4mm` beats earlier `bleed: var(--b)`.
        assert_eq!(
            tree.resolve_page(1, Some("same"), false).bleed,
            PageBleed::Length(Pt::from_mm(4.0))
        );
    }
}
