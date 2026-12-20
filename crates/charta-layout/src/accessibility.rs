//! Semantic accessibility structure tree & HTML document metadata extraction
//! for Tagged PDF and PDF/UA-1 (ISO 14289-1) export.
//!
//! Built in a single O(N) pass over the flat [`Document`] arena and resolved
//! [`StyleTree`], producing:
//! - A flat-arena [`StructTree`] of logical document structure elements
//!   (`H1`–`H6`, `P`, `Table`/`THead`/`TBody`/`TFoot`/`TR`/`TH`/`TD`,
//!   `L`/`LI`/`Lbl`/`LBody`, `Figure`, `Link`, `BlockQuote`, `Code`, `Span`, etc.).
//! - A read-only [`DomTagMap`] indexed by [`NodeId`] so layout (including
//!   Rayon-parallel table row building) can tag every emitted [`Fragment`] and
//!   [`ShapedGlyphRun`] with zero lock contention.

use std::collections::HashMap;

use charta_css::{Display, ListStyleType, Position, StyleTree};
use charta_dom::{Document, ElementData, NodeData, NodeId};

use crate::paged::collapse_ws;

/// Typed index into a [`StructTree`]'s flat node arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StructNodeId(pub u32);

impl StructNodeId {
    /// Returns the zero-based arena index.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Classification of non-structural PDF pagination/layout artifacts (ISO 14289-1 §7.1 / §7.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArtifactKind {
    /// Running page header (`@top-*` margin box or repeated `<thead>` on continuation pages).
    Header,
    /// Running page footer (`@bottom-*` margin box or repeated `<tfoot>` on non-final pages).
    Footer,
    /// Page numbering artifact.
    PageNumber,
    /// Other pagination artifacts (`@left-*` / `@right-*` margin boxes).
    PaginationOther,
    /// Purely cosmetic layout/typographical rules, borders, or decorative (`alt=""`) images.
    Layout,
    /// Page or box background fill.
    Background,
}

/// Semantic tag attached to every laid-out [`Fragment`] and paint [`DrawCommand`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FragmentTag {
    /// Real document content belonging to a logical structure element in [`StructTree`].
    Struct(StructNodeId),
    /// Non-structural pagination or visual artifact excluded from the logical structure tree.
    Artifact(ArtifactKind),
    /// Untagged (default when accessibility tagging is disabled).
    #[default]
    None,
}

/// Scope of a PDF/UA table header cell (`<th scope="...">`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TableHeaderScope {
    Row,
    Column,
    Both,
}

/// Numbering / marker style of a PDF/UA list (`<ul>`, `<ol>`, `<dl>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListNumbering {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
    LowerRoman,
    UpperRoman,
    LowerAlpha,
    UpperAlpha,
}

/// Logical structure role for a [`StructNode`] in [`StructTree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructRole {
    Document,
    Part,
    Article,
    Section,
    Div,
    Heading {
        level: u8,
        title: String,
    },
    Paragraph,
    BlockQuote,
    Caption,
    List {
        numbering: ListNumbering,
    },
    ListItem,
    ListLabel,
    ListBody,
    Table {
        summary: Option<String>,
    },
    THead,
    TBody,
    TFoot,
    TR,
    TH {
        scope: TableHeaderScope,
        col_span: u32,
        row_span: u32,
        headers: Vec<String>,
    },
    TD {
        col_span: u32,
        row_span: u32,
        headers: Vec<String>,
    },
    Figure,
    Code,
    InlineQuote,
    Strong,
    Em,
    Span,
    Link {
        href: String,
        alt_text: String,
    },
}

/// A single logical structure element inside [`StructTree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructNode {
    pub parent: Option<StructNodeId>,
    pub children: Vec<StructNodeId>,
    pub role: StructRole,
    pub id: Option<String>,
    pub lang: Option<String>,
    pub alt_text: Option<String>,
    pub expanded: Option<String>,
    pub actual_text: Option<String>,
}

/// Flat-arena logical structure tree produced alongside paginated layout.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StructTree {
    pub nodes: Vec<StructNode>,
    /// Primary natural language of the document (`<html lang="...">`), if declared.
    pub lang: Option<String>,
}

impl StructTree {
    /// Returns `true` if no structure nodes were generated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns the root `Document` structure node ID, if present.
    #[must_use]
    pub fn root(&self) -> Option<StructNodeId> {
        (!self.nodes.is_empty()).then_some(StructNodeId(0))
    }

    /// Looks up a structure node by its [`StructNodeId`].
    #[must_use]
    pub fn get(&self, id: StructNodeId) -> Option<&StructNode> {
        self.nodes.get(id.index())
    }

    fn alloc(&mut self, parent: Option<StructNodeId>, role: StructRole) -> StructNodeId {
        let id = StructNodeId(u32::try_from(self.nodes.len()).unwrap_or(u32::MAX));
        self.nodes.push(StructNode {
            parent,
            children: Vec::new(),
            role,
            id: None,
            lang: None,
            alt_text: None,
            expanded: None,
            actual_text: None,
        });
        if let Some(p) = parent
            && let Some(parent_node) = self.nodes.get_mut(p.index())
        {
            parent_node.children.push(id);
        }
        id
    }
}

/// Document-level text reading direction extracted from `<html dir="...">`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextDirection {
    LeftToRight,
    RightToLeft,
}

/// Document-level PDF & XMP metadata extracted from HTML `<head>` and `<html>`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DocumentMetadata {
    pub title: Option<String>,
    pub description: Option<String>,
    pub authors: Vec<String>,
    pub keywords: Vec<String>,
    pub language: Option<String>,
    pub creator: Option<String>,
    pub text_direction: Option<TextDirection>,
}

/// Extracts document-level metadata (`<title>`, `<html lang dir>`, `<meta>` tags)
/// from a parsed HTML [`Document`].
#[must_use]
pub fn extract_document_metadata(doc: &Document) -> DocumentMetadata {
    let mut meta = DocumentMetadata::default();

    for id in doc.descendants(doc.root()) {
        let Some(el) = doc.element(id) else {
            continue;
        };
        if el.tag.eq_ignore_ascii_case("html") {
            if meta.language.is_none() {
                meta.language = extract_lang(el);
            }
            if meta.text_direction.is_none()
                && let Some(dir) = el.attr("dir")
            {
                let trimmed = dir.trim();
                if trimmed.eq_ignore_ascii_case("rtl") {
                    meta.text_direction = Some(TextDirection::RightToLeft);
                } else if trimmed.eq_ignore_ascii_case("ltr") {
                    meta.text_direction = Some(TextDirection::LeftToRight);
                }
            }
        } else if el.tag.eq_ignore_ascii_case("title") && meta.title.is_none() {
            // Only pick `<title>` outside `<svg>` (HTML document title, not inline SVG title).
            if !is_inside_svg(doc, id) {
                let text = collapse_ws(&doc.text_content(id));
                if !text.is_empty() {
                    meta.title = Some(text);
                }
            }
        } else if el.tag.eq_ignore_ascii_case("meta") {
            let Some(name) = el.attr("name").map(str::trim) else {
                continue;
            };
            let Some(content) = el.attr("content").map(str::trim) else {
                continue;
            };
            if content.is_empty() {
                continue;
            }
            if (name.eq_ignore_ascii_case("description") || name.eq_ignore_ascii_case("subject"))
                && meta.description.is_none()
            {
                meta.description = Some(content.to_owned());
            } else if name.eq_ignore_ascii_case("author") {
                meta.authors.push(content.to_owned());
            } else if name.eq_ignore_ascii_case("keywords") {
                for kw in content.split(',') {
                    let k = kw.trim();
                    if !k.is_empty() {
                        meta.keywords.push(k.to_owned());
                    }
                }
            } else if name.eq_ignore_ascii_case("generator") && meta.creator.is_none() {
                meta.creator = Some(content.to_owned());
            }
        }
    }

    meta
}

/// Read-only mapping from DOM [`NodeId`] to semantic structure tags, safe to share
/// across Rayon worker threads during parallel table construction.
#[derive(Debug, Default)]
pub(crate) struct DomTagMap {
    enabled: bool,
    node_tags: Vec<FragmentTag>,
    link_nodes: Vec<Option<StructNodeId>>,
    list_label_nodes: HashMap<NodeId, StructNodeId>,
}

impl DomTagMap {
    /// Returns a zero-allocation disabled tag map (used when tagging is off).
    #[must_use]
    pub(crate) fn disabled() -> Self {
        Self::default()
    }

    /// Looks up the [`FragmentTag`] for a DOM node.
    #[must_use]
    pub(crate) fn tag_for(&self, id: NodeId) -> FragmentTag {
        if !self.enabled {
            return FragmentTag::None;
        }
        self.node_tags
            .get(id.index())
            .copied()
            .unwrap_or(FragmentTag::None)
    }

    /// Looks up the enclosing `StructRole::Link` node ID for a DOM node, if inside `<a href="...">`.
    #[must_use]
    pub(crate) fn link_node_for(&self, id: NodeId) -> Option<StructNodeId> {
        if !self.enabled {
            return None;
        }
        self.link_nodes.get(id.index()).copied().flatten()
    }

    /// Looks up the `StructRole::ListLabel` node ID for a `display: list-item` element.
    #[must_use]
    pub(crate) fn list_label_for(&self, id: NodeId) -> Option<StructNodeId> {
        if !self.enabled {
            return None;
        }
        self.list_label_nodes.get(&id).copied()
    }
}

/// Builds the logical [`StructTree`] and read-only [`DomTagMap`] in a single pre-order pass.
pub(crate) fn build_struct_tree(
    doc: &Document,
    style_tree: &StyleTree,
    doc_lang: Option<&str>,
) -> (StructTree, DomTagMap) {
    let node_count = doc.len();
    let mut tree = StructTree {
        nodes: Vec::with_capacity(node_count / 2 + 1),
        lang: doc_lang.map(ToOwned::to_owned),
    };
    let root_struct = tree.alloc(None, StructRole::Document);

    let mut map = DomTagMap {
        enabled: true,
        node_tags: vec![FragmentTag::None; node_count],
        link_nodes: vec![None; node_count],
        list_label_nodes: HashMap::new(),
    };

    let start = doc.body().unwrap_or_else(|| doc.root());
    map.node_tags[start.index()] = FragmentTag::Struct(root_struct);

    let ctx = WalkCtx {
        parent_struct: root_struct,
        active_link: None,
        in_artifact: false,
        in_thead: false,
        active_lang: doc_lang.map(ToOwned::to_owned),
    };

    for child in doc.children(start) {
        walk_node(doc, style_tree, child, &ctx, &mut tree, &mut map);
    }

    (tree, map)
}

#[derive(Clone)]
struct WalkCtx {
    parent_struct: StructNodeId,
    active_link: Option<StructNodeId>,
    in_artifact: bool,
    in_thead: bool,
    active_lang: Option<String>,
}

#[allow(clippy::too_many_lines)]
fn walk_node(
    doc: &Document,
    style_tree: &StyleTree,
    node_id: NodeId,
    ctx: &WalkCtx,
    tree: &mut StructTree,
    map: &mut DomTagMap,
) {
    if ctx.in_artifact {
        map.node_tags[node_id.index()] = FragmentTag::Artifact(ArtifactKind::Layout);
        for child in doc.children(node_id) {
            walk_node(doc, style_tree, child, ctx, tree, map);
        }
        return;
    }

    let style = style_tree.get(node_id);

    match &doc.get(node_id).data {
        NodeData::Text(_) => {
            map.node_tags[node_id.index()] = FragmentTag::Struct(ctx.parent_struct);
            map.link_nodes[node_id.index()] = ctx.active_link;
        }
        NodeData::Element(el) => {
            if style.display == Display::None || matches!(style.position, Position::Running(_)) {
                return;
            }

            if is_decorative_or_hidden(el) {
                let art_ctx = WalkCtx {
                    in_artifact: true,
                    ..ctx.clone()
                };
                map.node_tags[node_id.index()] = FragmentTag::Artifact(ArtifactKind::Layout);
                for child in doc.children(node_id) {
                    walk_node(doc, style_tree, child, &art_ctx, tree, map);
                }
                return;
            }

            let tag_lower = el.tag.to_ascii_lowercase();
            let elem_lang =
                extract_lang(el).filter(|l| ctx.active_lang.as_deref() != Some(l.as_str()));
            let next_lang = elem_lang.clone().or_else(|| ctx.active_lang.clone());

            // Decorative `<hr>` rule -> layout artifact.
            if tag_lower == "hr" {
                map.node_tags[node_id.index()] = FragmentTag::Artifact(ArtifactKind::Layout);
                return;
            }

            // Replaced `<img>` or inline `<svg>` -> `Figure` (or `Artifact` if decorative `alt=""`).
            if tag_lower == "img" || tag_lower == "svg" {
                if tag_lower == "img" && is_decorative_img(el) {
                    map.node_tags[node_id.index()] = FragmentTag::Artifact(ArtifactKind::Layout);
                    return;
                }
                let alt = if tag_lower == "img" {
                    extract_img_alt(el)
                } else {
                    extract_svg_alt(doc, node_id, el)
                };
                let fig_id = tree.alloc(Some(ctx.parent_struct), StructRole::Figure);
                let node = &mut tree.nodes[fig_id.index()];
                node.alt_text = alt;
                node.lang = elem_lang;
                node.id = el.id().map(ToOwned::to_owned);
                map.node_tags[node_id.index()] = FragmentTag::Struct(fig_id);
                map.link_nodes[node_id.index()] = ctx.active_link;
                return;
            }

            // `<br>` inherits parent tag.
            if tag_lower == "br" {
                map.node_tags[node_id.index()] = FragmentTag::Struct(ctx.parent_struct);
                map.link_nodes[node_id.index()] = ctx.active_link;
                return;
            }

            // List items (`<li>` or `display: list-item`): create `LI -> [Lbl, LBody]`.
            if tag_lower == "li" || style.display == Display::ListItem {
                let li_id = tree.alloc(Some(ctx.parent_struct), StructRole::ListItem);
                tree.nodes[li_id.index()].lang = elem_lang;
                tree.nodes[li_id.index()].id = el.id().map(ToOwned::to_owned);
                let lbl_id = tree.alloc(Some(li_id), StructRole::ListLabel);
                let body_id = tree.alloc(Some(li_id), StructRole::ListBody);

                map.list_label_nodes.insert(node_id, lbl_id);
                map.node_tags[node_id.index()] = FragmentTag::Struct(body_id);
                map.link_nodes[node_id.index()] = ctx.active_link;

                let child_ctx = WalkCtx {
                    parent_struct: body_id,
                    active_lang: next_lang,
                    ..ctx.clone()
                };
                for child in doc.children(node_id) {
                    walk_node(doc, style_tree, child, &child_ctx, tree, map);
                }
                return;
            }

            // Hyperlink `<a href="...">` -> `Link` node.
            if tag_lower == "a"
                && let Some(href) = el.attr("href").map(str::trim).filter(|h| !h.is_empty())
            {
                let alt_text = extract_link_alt(doc, node_id, el, href);
                let link_id = tree.alloc(
                    Some(ctx.parent_struct),
                    StructRole::Link {
                        href: href.to_owned(),
                        alt_text,
                    },
                );
                let node = &mut tree.nodes[link_id.index()];
                node.lang = elem_lang;
                node.id = el.id().map(ToOwned::to_owned);
                map.node_tags[node_id.index()] = FragmentTag::Struct(link_id);
                map.link_nodes[node_id.index()] = Some(link_id);

                let child_ctx = WalkCtx {
                    parent_struct: link_id,
                    active_link: Some(link_id),
                    active_lang: next_lang,
                    ..ctx.clone()
                };
                for child in doc.children(node_id) {
                    walk_node(doc, style_tree, child, &child_ctx, tree, map);
                }
                return;
            }

            // Classify semantic role for all other elements.
            let maybe_role = classify_element_role(
                doc,
                style_tree,
                node_id,
                el,
                &tag_lower,
                ctx.in_thead,
                elem_lang.is_some(),
            );

            let (struct_id, next_in_thead) = if let Some(role) = maybe_role {
                let is_thead = matches!(role, StructRole::THead);
                let is_tbody_or_tfoot = matches!(role, StructRole::TBody | StructRole::TFoot);
                let sid = tree.alloc(Some(ctx.parent_struct), role);
                let node = &mut tree.nodes[sid.index()];
                node.lang = elem_lang;
                node.id = el.id().map(ToOwned::to_owned);
                if tag_lower == "abbr" || tag_lower == "acronym" {
                    node.expanded = el
                        .attr("title")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                }
                if let Some(aria_label) = el
                    .attr("aria-label")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    node.alt_text = Some(aria_label.to_owned());
                }
                let next_thead = if is_thead {
                    true
                } else if is_tbody_or_tfoot {
                    false
                } else {
                    ctx.in_thead
                };
                (sid, next_thead)
            } else {
                (ctx.parent_struct, ctx.in_thead)
            };

            map.node_tags[node_id.index()] = FragmentTag::Struct(struct_id);
            map.link_nodes[node_id.index()] = ctx.active_link;

            let child_ctx = WalkCtx {
                parent_struct: struct_id,
                active_link: ctx.active_link,
                in_artifact: false,
                in_thead: next_in_thead,
                active_lang: next_lang,
            };
            for child in doc.children(node_id) {
                walk_node(doc, style_tree, child, &child_ctx, tree, map);
            }
        }
        NodeData::Document | NodeData::DocumentFragment => {
            map.node_tags[node_id.index()] = FragmentTag::Struct(ctx.parent_struct);
            map.link_nodes[node_id.index()] = ctx.active_link;
            for child in doc.children(node_id) {
                walk_node(doc, style_tree, child, ctx, tree, map);
            }
        }
        NodeData::Doctype { .. }
        | NodeData::Comment(_)
        | NodeData::ProcessingInstruction { .. } => {}
    }
}

#[allow(clippy::too_many_lines)]
fn classify_element_role(
    doc: &Document,
    style_tree: &StyleTree,
    node_id: NodeId,
    el: &ElementData,
    tag_lower: &str,
    in_thead: bool,
    has_lang_change: bool,
) -> Option<StructRole> {
    // Explicit ARIA role overrides first where applicable.
    if let Some(aria_role) = el.attr("role").map(str::trim) {
        if aria_role.eq_ignore_ascii_case("heading") {
            let level = el
                .attr("aria-level")
                .and_then(|v| v.trim().parse::<u8>().ok())
                .unwrap_or(2)
                .clamp(1, 6);
            let title = extract_heading_title(doc, node_id, el);
            return Some(StructRole::Heading { level, title });
        }
        if aria_role.eq_ignore_ascii_case("article") {
            return Some(StructRole::Article);
        }
        if aria_role.eq_ignore_ascii_case("region")
            || aria_role.eq_ignore_ascii_case("main")
            || aria_role.eq_ignore_ascii_case("navigation")
            || aria_role.eq_ignore_ascii_case("complementary")
        {
            return Some(StructRole::Section);
        }
        if aria_role.eq_ignore_ascii_case("list") {
            return Some(StructRole::List {
                numbering: ListNumbering::None,
            });
        }
        if aria_role.eq_ignore_ascii_case("blockquote") {
            return Some(StructRole::BlockQuote);
        }
    }

    match tag_lower {
        "h1" => Some(StructRole::Heading {
            level: 1,
            title: extract_heading_title(doc, node_id, el),
        }),
        "h2" => Some(StructRole::Heading {
            level: 2,
            title: extract_heading_title(doc, node_id, el),
        }),
        "h3" => Some(StructRole::Heading {
            level: 3,
            title: extract_heading_title(doc, node_id, el),
        }),
        "h4" => Some(StructRole::Heading {
            level: 4,
            title: extract_heading_title(doc, node_id, el),
        }),
        "h5" => Some(StructRole::Heading {
            level: 5,
            title: extract_heading_title(doc, node_id, el),
        }),
        "h6" => Some(StructRole::Heading {
            level: 6,
            title: extract_heading_title(doc, node_id, el),
        }),
        "p" => Some(StructRole::Paragraph),
        "article" => Some(StructRole::Article),
        "section" | "main" | "nav" | "aside" | "header" | "footer" => Some(StructRole::Section),
        "blockquote" => Some(StructRole::BlockQuote),
        "caption" | "figcaption" => Some(StructRole::Caption),
        "figure" => Some(StructRole::Div),
        "ul" => Some(StructRole::List {
            numbering: parse_ul_numbering(el, &style_tree.get(node_id).list_style_type),
        }),
        "ol" => Some(StructRole::List {
            numbering: parse_ol_numbering(el, &style_tree.get(node_id).list_style_type),
        }),
        "dl" => Some(StructRole::List {
            numbering: ListNumbering::None,
        }),
        "dt" => Some(StructRole::ListLabel),
        "dd" => Some(StructRole::ListBody),
        "table" => {
            let summary = el
                .attr("summary")
                .or_else(|| el.attr("aria-description"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            Some(StructRole::Table { summary })
        }
        "thead" => Some(StructRole::THead),
        "tbody" => Some(StructRole::TBody),
        "tfoot" => Some(StructRole::TFoot),
        "tr" => Some(StructRole::TR),
        "th" => {
            let scope = infer_th_scope(doc, node_id, el, in_thead);
            let col_span = parse_span_attr(el, "colspan");
            let row_span = parse_span_attr(el, "rowspan");
            let headers = parse_headers_attr(el);
            Some(StructRole::TH {
                scope,
                col_span,
                row_span,
                headers,
            })
        }
        "td" => {
            let col_span = parse_span_attr(el, "colspan");
            let row_span = parse_span_attr(el, "rowspan");
            let headers = parse_headers_attr(el);
            Some(StructRole::TD {
                col_span,
                row_span,
                headers,
            })
        }
        "pre" | "code" | "kbd" | "samp" => Some(StructRole::Code),
        "q" => Some(StructRole::InlineQuote),
        "strong" | "b" => Some(StructRole::Strong),
        "em" | "i" => Some(StructRole::Em),
        "abbr" | "acronym" => {
            let has_title = el.attr("title").is_some_and(|t| !t.trim().is_empty());
            if has_title || has_lang_change {
                Some(StructRole::Span)
            } else {
                None
            }
        }
        "colgroup" | "col" => None,
        _ => {
            let display = style_tree.get(node_id).display;
            if display == Display::Table {
                Some(StructRole::Table { summary: None })
            } else if display == Display::TableHeaderGroup {
                Some(StructRole::THead)
            } else if display == Display::TableRowGroup {
                Some(StructRole::TBody)
            } else if display == Display::TableFooterGroup {
                Some(StructRole::TFoot)
            } else if display == Display::TableRow {
                Some(StructRole::TR)
            } else if display == Display::TableCell {
                Some(StructRole::TD {
                    col_span: 1,
                    row_span: 1,
                    headers: Vec::new(),
                })
            } else if display == Display::TableCaption {
                Some(StructRole::Caption)
            } else if has_lang_change {
                if display == Display::Inline {
                    Some(StructRole::Span)
                } else {
                    Some(StructRole::Div)
                }
            } else if display != Display::Inline && has_direct_non_empty_text(doc, node_id) {
                // Group bare text inside block `<div>`s so it does not sit loose under `Document`.
                Some(StructRole::Div)
            } else {
                None
            }
        }
    }
}

fn is_decorative_or_hidden(el: &ElementData) -> bool {
    if el
        .attr("aria-hidden")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    {
        return true;
    }
    if let Some(role) = el.attr("role").map(str::trim)
        && (role.eq_ignore_ascii_case("presentation") || role.eq_ignore_ascii_case("none"))
    {
        return true;
    }
    false
}

fn is_decorative_img(el: &ElementData) -> bool {
    // Per HTML/WCAG/PDF/UA-1, explicit `alt=""` with no `aria-label` marks a decorative image.
    el.attr("alt").is_some_and(|a| a.trim().is_empty())
        && el.attr("aria-label").is_none_or(|a| a.trim().is_empty())
}

fn extract_img_alt(el: &ElementData) -> Option<String> {
    for attr in ["alt", "aria-label", "title"] {
        if let Some(val) = el.attr(attr).map(str::trim)
            && !val.is_empty()
        {
            return Some(val.to_owned());
        }
    }
    None
}

fn extract_svg_alt(doc: &Document, svg_id: NodeId, el: &ElementData) -> Option<String> {
    if let Some(val) = el.attr("aria-label").map(str::trim)
        && !val.is_empty()
    {
        return Some(val.to_owned());
    }
    for child in doc.children(svg_id) {
        if doc
            .element(child)
            .is_some_and(|c| c.tag.eq_ignore_ascii_case("title"))
        {
            let text = collapse_ws(&doc.text_content(child));
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    if let Some(val) = el.attr("title").map(str::trim)
        && !val.is_empty()
    {
        return Some(val.to_owned());
    }
    None
}

fn extract_link_alt(doc: &Document, link_id: NodeId, el: &ElementData, href: &str) -> String {
    for attr in ["aria-label", "title"] {
        if let Some(val) = el.attr(attr).map(str::trim)
            && !val.is_empty()
        {
            return val.to_owned();
        }
    }
    let text = collapse_ws(&doc.text_content(link_id));
    if !text.is_empty() {
        return text;
    }
    // Fall back to descendant `<img alt="...">` if link wraps an image.
    for desc in doc.descendants(link_id) {
        if desc != link_id
            && let Some(desc_el) = doc.element(desc)
            && let Some(alt) = extract_img_alt(desc_el)
        {
            return alt;
        }
    }
    href.to_owned()
}

fn extract_heading_title(doc: &Document, node_id: NodeId, el: &ElementData) -> String {
    let text = collapse_ws(&doc.text_content(node_id));
    if !text.is_empty() {
        return text;
    }
    if let Some(label) = el.attr("aria-label").map(str::trim)
        && !label.is_empty()
    {
        return label.to_owned();
    }
    String::from("Heading")
}

fn extract_lang(el: &ElementData) -> Option<String> {
    el.attr("lang")
        .or_else(|| el.attr("xml:lang"))
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToOwned::to_owned)
}

fn map_css_list_type(ty: &ListStyleType) -> ListNumbering {
    match ty {
        ListStyleType::None | ListStyleType::Custom(_) => ListNumbering::None,
        ListStyleType::Disc => ListNumbering::Disc,
        ListStyleType::Circle => ListNumbering::Circle,
        ListStyleType::Square => ListNumbering::Square,
        ListStyleType::Decimal | ListStyleType::DecimalLeadingZero => ListNumbering::Decimal,
        ListStyleType::LowerRoman => ListNumbering::LowerRoman,
        ListStyleType::UpperRoman => ListNumbering::UpperRoman,
        ListStyleType::LowerAlpha => ListNumbering::LowerAlpha,
        ListStyleType::UpperAlpha => ListNumbering::UpperAlpha,
    }
}

fn parse_ul_numbering(el: &ElementData, css_type: &ListStyleType) -> ListNumbering {
    if let Some(attr_type) = el.attr("type").map(|t| t.trim().to_ascii_lowercase()) {
        return match attr_type.as_str() {
            "circle" => ListNumbering::Circle,
            "square" => ListNumbering::Square,
            "none" => ListNumbering::None,
            _ => ListNumbering::Disc,
        };
    }
    map_css_list_type(css_type)
}

fn parse_ol_numbering(el: &ElementData, css_type: &ListStyleType) -> ListNumbering {
    if let Some(attr_type) = el.attr("type").map(str::trim) {
        return match attr_type {
            "a" => ListNumbering::LowerAlpha,
            "A" => ListNumbering::UpperAlpha,
            "i" => ListNumbering::LowerRoman,
            "I" => ListNumbering::UpperRoman,
            _ => ListNumbering::Decimal,
        };
    }
    map_css_list_type(css_type)
}

fn infer_th_scope(
    doc: &Document,
    th_id: NodeId,
    el: &ElementData,
    in_thead: bool,
) -> TableHeaderScope {
    if let Some(scope) = el.attr("scope").map(str::trim) {
        if scope.eq_ignore_ascii_case("row") || scope.eq_ignore_ascii_case("rowgroup") {
            return TableHeaderScope::Row;
        }
        if scope.eq_ignore_ascii_case("col") || scope.eq_ignore_ascii_case("colgroup") {
            return TableHeaderScope::Column;
        }
        if scope.eq_ignore_ascii_case("both") {
            return TableHeaderScope::Both;
        }
    }
    if in_thead {
        return TableHeaderScope::Column;
    }
    // If the enclosing `<tr>` contains any `<td>` sibling, treat this `<th>` as a row header.
    if let Some(parent_id) = doc.get(th_id).parent {
        let mut has_td_sibling = false;
        for sib in doc.children(parent_id) {
            if doc
                .element(sib)
                .is_some_and(|s| s.tag.eq_ignore_ascii_case("td"))
            {
                has_td_sibling = true;
                break;
            }
        }
        if has_td_sibling {
            return TableHeaderScope::Row;
        }
    }
    TableHeaderScope::Column
}

fn parse_span_attr(el: &ElementData, name: &str) -> u32 {
    el.attr(name)
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(1)
}

fn parse_headers_attr(el: &ElementData) -> Vec<String> {
    el.attr("headers")
        .map(|s| {
            s.split_whitespace()
                .filter(|tok| !tok.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn has_direct_non_empty_text(doc: &Document, node_id: NodeId) -> bool {
    for child in doc.children(node_id) {
        if let NodeData::Text(t) = &doc.get(child).data
            && !t.trim().is_empty()
        {
            return true;
        }
    }
    false
}

fn is_inside_svg(doc: &Document, mut id: NodeId) -> bool {
    while let Some(parent) = doc.get(id).parent {
        if doc
            .element(parent)
            .is_some_and(|el| el.tag.eq_ignore_ascii_case("svg"))
        {
            return true;
        }
        id = parent;
    }
    false
}

/// Rewrites every fragment (and text run) inside `fragments` to carry an explicit
/// [`ArtifactKind`] tag, used for `@page` margin boxes and repeated `<thead>`/`<tfoot>`.
pub(crate) fn mark_fragments_as_artifact(fragments: &mut [crate::Fragment], kind: ArtifactKind) {
    for frag in fragments {
        frag.tag = FragmentTag::Artifact(kind);
        if let crate::FragmentKind::TextLine { runs, .. } = &mut frag.kind {
            for run in runs {
                run.struct_node = None;
                run.link_struct_node = None;
            }
        }
    }
}
