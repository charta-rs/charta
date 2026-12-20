//! CSS Cascade, inheritance, `@page` resolution, and flat-arena [`StyleTree`].

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use charta_dom::{Document, NodeData, NodeId};
use cssparser::{Parser, ParserInput};
#[cfg(feature = "parallel")]
use rayon::prelude::*;

use crate::parser::{
    Declaration, FontFaceRule, PageRule, Property, Stylesheet, parse_inline_declarations,
    parse_property_from_str, parse_stylesheet,
};
use crate::selector::{DomIndex, Specificity};
use crate::values::{
    BorderShorthand, ColorValue, FontSizeValue, Length, LineHeightValue, MarginLength,
    RawGridTrackBreadth, RawGridTrackEntry, RawGridTrackSize, SizeLength, parse_box_shorthand,
    parse_length, parse_page_size,
};
use crate::vars::substitute_vars;
use crate::{
    BorderSide, BorderStyle, Borders, CalcSize, Color, ComputedStyle, ContentValue, CornerRadii,
    Edges, GridTrackBreadth, GridTrackEntry, GridTrackSize, MarginBoxKind, PageStyle, Pt,
    SizeValue,
};

/// Minimal built-in User-Agent stylesheet providing print-sane HTML defaults.
const UA_STYLESHEET_CSS: &str = r"
head, style, script, title, meta, link, template { display: none; }
html, body, div, p, h1, h2, h3, h4, h5, h6, ul, ol, blockquote, pre, hr,
section, article, header, footer, main, nav, aside, figure, figcaption { display: block; }
li { display: list-item; }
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
span, a, strong, b, em, i, small, code, br, u, s, sub, sup, label { display: inline; }
body { margin: 0; font-size: 12pt; line-height: 1.4; }
a { color: #1d4ed8; }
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
code, pre { font-family: monospace; }
";

/// Pre-indexed stylesheet buckets keyed by rightmost selector tag name.
struct RuleIndex {
    /// Rules whose selector has an explicit rightmost tag (lowercased ASCII).
    by_tag: HashMap<String, Vec<(usize, usize)>>,
    /// Rules whose selector has no rightmost tag (universal / class-only / id-only / attr-only).
    universal: Vec<(usize, usize)>,
}

impl RuleIndex {
    fn build(sheet: &Stylesheet) -> Self {
        let mut by_tag: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
        let mut universal: Vec<(usize, usize)> = Vec::new();

        for (rule_order, rule) in sheet.rules.iter().enumerate() {
            for (sel_idx, selector) in rule.selectors.iter().enumerate() {
                if let Some(tag) = selector.rightmost_tag() {
                    by_tag
                        .entry(tag.to_ascii_lowercase())
                        .or_default()
                        .push((rule_order, sel_idx));
                } else {
                    universal.push((rule_order, sel_idx));
                }
            }
        }
        Self { by_tag, universal }
    }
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

/// Fully cascaded `@page` properties for one physical page, including active margin boxes.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPageStyle {
    pub page: PageStyle,
    pub background_color: Color,
    pub page_counter_reset: Option<i32>,
    pub margin_boxes: Vec<MarginBoxStyle>,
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
    font_faces: Vec<FontFaceRule>,
    root_font_size: Pt,
    page_base_style: ComputedStyle,
    page_custom_vars: Option<Arc<HashMap<String, String>>>,
    styles: Vec<ComputedStyle>,
}

impl StyleTree {
    /// Returns the resolved [`ComputedStyle`] for `node_id`.
    #[must_use]
    pub fn get(&self, node_id: NodeId) -> &ComputedStyle {
        &self.styles[node_id.index()]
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

    /// Resolves `@page` geometry, page-context styling, `counter-reset: page`, and all
    /// generated margin boxes for a physical page `(page_number, page_name, is_blank)`.
    #[must_use]
    pub fn resolve_page(
        &self,
        page_number: usize,
        page_name: Option<&str>,
        is_blank: bool,
    ) -> ResolvedPageStyle {
        resolve_page_for(
            &self.page_rules,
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
pub fn resolve_styles(
    doc: &Document,
    author_sheet: &Stylesheet,
    default_page: PageStyle,
) -> StyleTree {
    let ua = ua_stylesheet();
    let author_index = RuleIndex::build(author_sheet);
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
        default_page,
        page_custom_vars.as_ref(),
        root_font_size,
    );

    StyleTree {
        page,
        first_page,
        default_page,
        page_rules: author_sheet.page_rules.clone(),
        font_faces: author_sheet.font_faces.clone(),
        root_font_size,
        page_base_style,
        page_custom_vars,
        styles,
    }
}

fn resolve_page_styles(
    page_rules: &[PageRule],
    default_page: PageStyle,
    base_vars: Option<&Arc<HashMap<String, String>>>,
    root_font_size: Pt,
) -> (PageStyle, Option<PageStyle>) {
    let mut base = default_page;
    for rule in page_rules {
        if rule
            .selectors
            .iter()
            .any(|s| s.name.is_none() && s.pseudos.is_empty())
        {
            apply_page_rule(&mut base, rule);
            if let Some(vars) = base_vars {
                apply_page_deferred_vars(&mut base, &rule.declarations, vars);
            }
        }
    }

    let first_resolved = resolve_page_for(
        page_rules,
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
    default_page: PageStyle,
    base_doc_style: &ComputedStyle,
    base_vars: Option<&Arc<HashMap<String, String>>>,
    root_font_size: Pt,
    page_number: usize,
    page_name: Option<&str>,
    is_blank: bool,
) -> ResolvedPageStyle {
    // Collect matching `@page` rules sorted by (specificity, rule_order) per CSS Paged Media §6.2.
    let mut matching: Vec<((u16, u16, u16), usize, &PageRule)> = Vec::new();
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
            matching.push((spec, rule_order, rule));
        }
    }
    matching.sort_by_key(|&(spec, order, _)| (spec, order));

    let mut page = default_page;
    let mut page_ordered_decls: Vec<OrderedDecl<'_>> = Vec::new();
    for &(spec, rule_order, rule) in &matching {
        apply_page_rule(&mut page, rule);
        let mapped_spec = Specificity(spec.0, spec.1, spec.2);
        for (decl_order, decl) in rule.declarations.iter().enumerate() {
            let origin = if decl.important {
                CascadeOrigin::AuthorImportant
            } else {
                CascadeOrigin::AuthorNormal
            };
            page_ordered_decls.push(OrderedDecl {
                key: CascadeKey {
                    origin,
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
    if let Some(vars) = page_vars.as_deref() {
        for &(_, _, rule) in &matching {
            apply_page_deferred_vars(&mut page, &rule.declarations, vars);
        }
    }

    let page_counter_reset = page_ctx_style
        .counter_reset
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case("page"))
        .map(|(_, val)| *val);

    // Resolve each of the 16 margin boxes that has at least one matching rule.
    let mut margin_boxes = Vec::new();
    for kind in MarginBoxKind::ALL {
        let mut box_decls: Vec<OrderedDecl<'_>> = Vec::new();
        for &(spec, rule_order, rule) in &matching {
            let mapped_spec = Specificity(spec.0, spec.1, spec.2);
            for (mb_idx, mb_rule) in rule.margin_boxes.iter().enumerate() {
                if mb_rule.kind != kind {
                    continue;
                }
                for (decl_order, decl) in mb_rule.declarations.iter().enumerate() {
                    let origin = if decl.important {
                        CascadeOrigin::AuthorImportant
                    } else {
                        CascadeOrigin::AuthorNormal
                    };
                    box_decls.push(OrderedDecl {
                        key: CascadeKey {
                            origin,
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
        page_counter_reset,
        margin_boxes,
    }
}

fn apply_page_rule(page: &mut PageStyle, rule: &PageRule) {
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
}

fn apply_page_deferred_vars(
    page: &mut PageStyle,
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

/// Creates a fresh [`ComputedStyle`] copying inherited properties from `parent`
/// and resetting non-inherited properties to their CSS initial values.
fn inherit_from(parent: &ComputedStyle) -> ComputedStyle {
    ComputedStyle {
        color: parent.color,
        font_family: Arc::clone(&parent.font_family),
        font_size: parent.font_size,
        font_weight: parent.font_weight,
        font_style: parent.font_style,
        line_height: parent.line_height,
        letter_spacing: parent.letter_spacing,
        text_align: parent.text_align,
        text_transform: parent.text_transform,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CascadeKey {
    origin: CascadeOrigin,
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
    dom_index: &DomIndex,
) -> Vec<OrderedDecl<'a>> {
    let mut matched: Vec<OrderedDecl<'a>> = Vec::new();

    collect_sheet(
        doc,
        node_id,
        tag,
        ua_sheet,
        ua_index,
        dom_index,
        true,
        &mut matched,
    );
    collect_sheet(
        doc,
        node_id,
        tag,
        author_sheet,
        author_index,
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
    index: &RuleIndex,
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
        for (decl_order, decl) in rule.declarations.iter().enumerate() {
            let origin = match (is_ua, decl.important) {
                (true, false) => CascadeOrigin::UaNormal,
                (true, true) => CascadeOrigin::UaImportant,
                (false, false) => CascadeOrigin::AuthorNormal,
                (false, true) => CascadeOrigin::AuthorImportant,
            };
            let entry = MatchedDeclaration {
                key: CascadeKey {
                    origin,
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

    fn resolve(self, current_color: Color, em: Pt, rem: Pt) -> Borders {
        let resolve_side = |w: Option<Length>, s: Option<BorderStyle>, c: Option<ColorValue>| {
            let style = s.unwrap_or(BorderStyle::None);
            let width = match style {
                BorderStyle::None | BorderStyle::Hidden => Pt::ZERO,
                _ => w.map_or(Pt::from_px(3.0), |len| len.resolve(em, rem, em)),
            };
            let color = match c.unwrap_or(ColorValue::CurrentColor) {
                ColorValue::Color(col) => col,
                ColorValue::CurrentColor => current_color,
            };
            BorderSide {
                width,
                style,
                color,
            }
        };

        Borders {
            top: resolve_side(self.top_width, self.top_style, self.top_color),
            right: resolve_side(self.right_width, self.right_style, self.right_color),
            bottom: resolve_side(self.bottom_width, self.bottom_style, self.bottom_color),
            left: resolve_side(self.left_width, self.left_style, self.left_color),
        }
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

    // Pass 1: resolve `font-size` and `color` first so `em` and `currentColor` resolve accurately.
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
        }
        _ => {}
    });

    let em = computed.font_size;
    let rem = root_font_size;
    let current_color = computed.color;
    let mut pending_borders = PendingBorders::default();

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
        | Property::Custom { .. }
        | Property::DeferredVar { .. } => {}
        Property::BackgroundColor(c) => {
            computed.background_color = match *c {
                ColorValue::Color(col) => col,
                ColorValue::CurrentColor => current_color,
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
        Property::MarginTop(l) => match l {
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
        Property::MarginBottom(l) => match l {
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
        Property::Padding(b) => {
            computed.padding = Edges {
                top: b.top.resolve(em, rem, em),
                right: b.right.resolve(em, rem, em),
                bottom: b.bottom.resolve(em, rem, em),
                left: b.left.resolve(em, rem, em),
            };
        }
        Property::PaddingTop(l) => computed.padding.top = l.resolve(em, rem, em),
        Property::PaddingRight(l) => computed.padding.right = l.resolve(em, rem, em),
        Property::PaddingBottom(l) => computed.padding.bottom = l.resolve(em, rem, em),
        Property::PaddingLeft(l) => computed.padding.left = l.resolve(em, rem, em),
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
    });

    computed.borders = pending_borders.resolve(current_color, em, rem);
    node_vars
}

fn resolve_size_len(sz: &SizeLength, em: Pt, rem: Pt) -> SizeValue {
    match sz {
        SizeLength::Auto => SizeValue::Auto,
        SizeLength::Length(Length::Percent(p)) => SizeValue::Percent(*p),
        SizeLength::Length(Length::Calc(expr)) => simplify_calc_size(expr.to_calc_size(em, rem)),
        SizeLength::Length(len) => SizeValue::Length(len.resolve(em, rem, em)),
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
        assert_eq!(span_style.text_align, TextAlign::Left);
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
}
