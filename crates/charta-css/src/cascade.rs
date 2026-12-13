//! CSS Cascade, inheritance, `@page` resolution, and flat-arena [`StyleTree`].

use std::sync::OnceLock;

use charta_dom::{Document, NodeData, NodeId};

use crate::parser::{
    Declaration, PagePseudo, Property, Stylesheet, parse_inline_declarations, parse_stylesheet,
};
use crate::selector::Specificity;
use crate::values::{
    BorderShorthand, ColorValue, FontSizeValue, Length, LineHeightValue, MarginLength, SizeLength,
};
use crate::{
    BorderSide, BorderStyle, Borders, Color, ComputedStyle, Edges, PageStyle, Pt, SizeValue,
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
span, a, strong, b, em, i, small, code, br, u, s, sub, sup, label { display: inline; }
body { margin: 0; font-size: 12pt; line-height: 1.4; }
h1 { font-size: 24pt; font-weight: 700; margin: 12pt 0; break-after: avoid; }
h2 { font-size: 18pt; font-weight: 700; margin: 10pt 0; break-after: avoid; }
h3 { font-size: 14pt; font-weight: 700; margin: 8pt 0; break-after: avoid; }
h4 { font-size: 12pt; font-weight: 700; margin: 6pt 0; break-after: avoid; }
h5 { font-size: 10pt; font-weight: 700; margin: 4pt 0; break-after: avoid; }
h6 { font-size: 9pt; font-weight: 700; margin: 4pt 0; break-after: avoid; }
p { margin: 6pt 0; }
strong, b, th { font-weight: 700; }
th { text-align: center; }
em, i { font-style: italic; }
small { font-size: 0.833em; }
code, pre { font-family: monospace; }
";

fn ua_stylesheet() -> &'static Stylesheet {
    static UA: OnceLock<Stylesheet> = OnceLock::new();
    UA.get_or_init(|| parse_stylesheet(UA_STYLESHEET_CSS))
}

/// Resolved styles for an entire [`Document`], stored flat and indexed by [`NodeId::index()`].
#[derive(Debug, Clone, PartialEq)]
pub struct StyleTree {
    pub page: PageStyle,
    pub first_page: Option<PageStyle>,
    styles: Vec<ComputedStyle>,
}

impl StyleTree {
    /// Returns the resolved [`ComputedStyle`] for `node_id`.
    #[must_use]
    pub fn get(&self, node_id: NodeId) -> &ComputedStyle {
        &self.styles[node_id.index()]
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
}

/// Resolves `@page` styles and cascaded [`ComputedStyle`]s for every node in `doc`.
#[must_use]
pub fn resolve_styles(
    doc: &Document,
    author_sheet: &Stylesheet,
    default_page: PageStyle,
) -> StyleTree {
    let (page, first_page) = resolve_page_styles(author_sheet, default_page);
    let ua_sheet = ua_stylesheet();

    let mut styles = vec![ComputedStyle::default(); doc.len()];
    let mut root_font_size = Pt(12.0);

    // Pre-order traversal guarantees parents are always resolved before children.
    for node_id in doc.descendants(doc.root()) {
        let parent_style = doc
            .get(node_id)
            .parent
            .map(|p| styles[p.index()].clone())
            .unwrap_or_default();

        match &doc.get(node_id).data {
            NodeData::Element(el) => {
                let mut computed = inherit_from(&parent_style);
                let matched = collect_matched_declarations(doc, node_id, el.inline_style(), ua_sheet, author_sheet);
                apply_declarations(&mut computed, &matched, parent_style.font_size, root_font_size);

                if el.tag.eq_ignore_ascii_case("html") {
                    root_font_size = computed.font_size;
                }
                styles[node_id.index()] = computed;
            }
            NodeData::Text(_) => {
                styles[node_id.index()] = inherit_from(&parent_style);
            }
            _ => {
                styles[node_id.index()] = parent_style;
            }
        }
    }

    StyleTree {
        page,
        first_page,
        styles,
    }
}

fn resolve_page_styles(sheet: &Stylesheet, default_page: PageStyle) -> (PageStyle, Option<PageStyle>) {
    let mut base = default_page;
    for rule in &sheet.page_rules {
        if rule.pseudo.is_none() {
            apply_page_rule(&mut base, rule);
        }
    }

    let mut first: Option<PageStyle> = None;
    for rule in &sheet.page_rules {
        if rule.pseudo == Some(PagePseudo::First) {
            let target = first.get_or_insert(base);
            apply_page_rule(target, rule);
        }
    }

    (base, first)
}

fn apply_page_rule(page: &mut PageStyle, rule: &crate::parser::PageRule) {
    if let Some(size) = rule.size {
        page.size = size;
    }
    if let Some(len) = rule.margin_top.and_then(Length::resolve_absolute) {
        page.margin.top = len;
    }
    if let Some(len) = rule.margin_right.and_then(Length::resolve_absolute) {
        page.margin.right = len;
    }
    if let Some(len) = rule.margin_bottom.and_then(Length::resolve_absolute) {
        page.margin.bottom = len;
    }
    if let Some(len) = rule.margin_left.and_then(Length::resolve_absolute) {
        page.margin.left = len;
    }
}

/// Creates a fresh [`ComputedStyle`] copying inherited properties from `parent`
/// and resetting non-inherited properties to their CSS initial values.
fn inherit_from(parent: &ComputedStyle) -> ComputedStyle {
    ComputedStyle {
        color: parent.color,
        font_family: parent.font_family.clone(),
        font_size: parent.font_size,
        font_weight: parent.font_weight,
        font_style: parent.font_style,
        line_height: parent.line_height,
        text_align: parent.text_align,
        text_transform: parent.text_transform,
        border_collapse: parent.border_collapse,
        border_spacing: parent.border_spacing,
        caption_side: parent.caption_side,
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

fn collect_matched_declarations<'a>(
    doc: &Document,
    node_id: NodeId,
    inline_style: Option<&str>,
    ua_sheet: &'a Stylesheet,
    author_sheet: &'a Stylesheet,
) -> Vec<OrderedDecl<'a>> {
    let mut matched: Vec<OrderedDecl<'a>> = Vec::new();

    collect_sheet(doc, node_id, ua_sheet, true, &mut matched);
    collect_sheet(doc, node_id, author_sheet, false, &mut matched);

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

fn collect_sheet<'a>(
    doc: &Document,
    node_id: NodeId,
    sheet: &'a Stylesheet,
    is_ua: bool,
    out: &mut Vec<OrderedDecl<'a>>,
) {
    for (rule_order, rule) in sheet.rules.iter().enumerate() {
        let mut best_spec: Option<Specificity> = None;
        for selector in &rule.selectors {
            if selector.matches(doc, node_id) {
                best_spec = Some(match best_spec {
                    Some(prev) => prev.max(selector.specificity),
                    None => selector.specificity,
                });
            }
        }
        let Some(specificity) = best_spec else {
            continue;
        };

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
    fn set_side(&mut self, side: BorderSideSlot, sh: BorderShorthand) {
        match side {
            BorderSideSlot::Top => {
                self.top_width = Some(sh.width);
                self.top_style = Some(sh.style);
                self.top_color = Some(sh.color);
            }
            BorderSideSlot::Right => {
                self.right_width = Some(sh.width);
                self.right_style = Some(sh.style);
                self.right_color = Some(sh.color);
            }
            BorderSideSlot::Bottom => {
                self.bottom_width = Some(sh.width);
                self.bottom_style = Some(sh.style);
                self.bottom_color = Some(sh.color);
            }
            BorderSideSlot::Left => {
                self.left_width = Some(sh.width);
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
) {
    // Pass 1: resolve `font-size` and `color` first so `em` and `currentColor` resolve accurately.
    for entry in decls {
        match entry.property.as_ref() {
            Property::FontSize(val) => {
                computed.font_size = match *val {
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
        }
    }

    let em = computed.font_size;
    let rem = root_font_size;
    let current_color = computed.color;
    let mut pending_borders = PendingBorders::default();

    // Pass 2: apply all remaining properties in cascade order.
    for entry in decls {
        match entry.property.as_ref() {
            Property::Display(d) => computed.display = *d,
            Property::Width(sz) => {
                computed.width = match *sz {
                    SizeLength::Auto => SizeValue::Auto,
                    SizeLength::Length(Length::Percent(p)) => SizeValue::Percent(p),
                    SizeLength::Length(len) => SizeValue::Length(len.resolve(em, rem, em)),
                };
            }
            Property::Color(_) | Property::FontSize(_) => {}
            Property::BackgroundColor(c) => {
                computed.background_color = match *c {
                    ColorValue::Color(col) => col,
                    ColorValue::CurrentColor => current_color,
                };
            }
            Property::FontFamily(f) => computed.font_family.clone_from(f),
            Property::FontWeight(w) => computed.font_weight = *w,
            Property::FontStyle(s) => computed.font_style = *s,
            Property::LineHeight(lh) => {
                computed.line_height = match *lh {
                    LineHeightValue::Normal => 1.2,
                    LineHeightValue::Number(n) => n,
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
            Property::TextAlign(a) => computed.text_align = *a,
            Property::TextTransform(t) => computed.text_transform = *t,
            Property::VerticalAlign(v) => computed.vertical_align = *v,
            Property::Margin(b) => {
                computed.margin.top = resolve_margin_len(b.top, em, rem);
                computed.margin.bottom = resolve_margin_len(b.bottom, em, rem);
                match b.right {
                    MarginLength::Auto => {
                        computed.margin.right = Pt::ZERO;
                        computed.margin_right_auto = true;
                    }
                    MarginLength::Length(l) => {
                        computed.margin.right = l.resolve(em, rem, em);
                        computed.margin_right_auto = false;
                    }
                }
                match b.left {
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
            Property::MarginTop(l) => computed.margin.top = resolve_margin_len(*l, em, rem),
            Property::MarginRight(l) => match *l {
                MarginLength::Auto => {
                    computed.margin.right = Pt::ZERO;
                    computed.margin_right_auto = true;
                }
                MarginLength::Length(len) => {
                    computed.margin.right = len.resolve(em, rem, em);
                    computed.margin_right_auto = false;
                }
            },
            Property::MarginBottom(l) => computed.margin.bottom = resolve_margin_len(*l, em, rem),
            Property::MarginLeft(l) => match *l {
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
                pending_borders.set_side(BorderSideSlot::Top, *sh);
                pending_borders.set_side(BorderSideSlot::Right, *sh);
                pending_borders.set_side(BorderSideSlot::Bottom, *sh);
                pending_borders.set_side(BorderSideSlot::Left, *sh);
            }
            Property::BorderTop(sh) => pending_borders.set_side(BorderSideSlot::Top, *sh),
            Property::BorderRight(sh) => pending_borders.set_side(BorderSideSlot::Right, *sh),
            Property::BorderBottom(sh) => pending_borders.set_side(BorderSideSlot::Bottom, *sh),
            Property::BorderLeft(sh) => pending_borders.set_side(BorderSideSlot::Left, *sh),
            Property::BorderWidth(b) => {
                pending_borders.top_width = Some(b.top);
                pending_borders.right_width = Some(b.right);
                pending_borders.bottom_width = Some(b.bottom);
                pending_borders.left_width = Some(b.left);
            }
            Property::BorderTopWidth(l) => pending_borders.top_width = Some(*l),
            Property::BorderRightWidth(l) => pending_borders.right_width = Some(*l),
            Property::BorderBottomWidth(l) => pending_borders.bottom_width = Some(*l),
            Property::BorderLeftWidth(l) => pending_borders.left_width = Some(*l),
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
            Property::BorderCollapse(bc) => computed.border_collapse = *bc,
            Property::BorderSpacing(h, v) => {
                computed.border_spacing = (h.resolve(em, rem, em), v.resolve(em, rem, em));
            }
            Property::TableLayout(tl) => computed.table_layout = *tl,
            Property::CaptionSide(cs) => computed.caption_side = *cs,
            Property::BreakBefore(r) => computed.break_before = *r,
            Property::BreakAfter(r) => computed.break_after = *r,
            Property::BreakInside(r) => computed.break_inside = *r,
            Property::Orphans(n) => computed.orphans = *n,
            Property::Widows(n) => computed.widows = *n,
        }
    }

    computed.borders = pending_borders.resolve(current_color, em, rem);
}

fn resolve_margin_len(ml: MarginLength, em: Pt, rem: Pt) -> Pt {
    match ml {
        MarginLength::Auto => Pt::ZERO,
        MarginLength::Length(len) => len.resolve(em, rem, em),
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
        assert_eq!(lead_style.font_family, vec!["Georgia", "serif"]);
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
        assert_eq!(tree.get(td).border_collapse, crate::BorderCollapse::Collapse);
        assert_eq!(tree.get(td).borders.bottom.style, BorderStyle::Hidden);
        assert_eq!(tree.get(td).vertical_align, crate::VerticalAlign::Bottom);

        let t2 = tree.get(tables[1]);
        assert_eq!(t2.border_collapse, crate::BorderCollapse::Separate);
        assert!((t2.border_spacing.0.raw() - 4.0).abs() < 0.01);
        assert!((t2.border_spacing.1.raw() - 8.0).abs() < 0.01);
    }
}
