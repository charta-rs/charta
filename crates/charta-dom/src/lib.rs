//! Flat, arena-allocated DOM for Charta.
//!
//! Instead of `Rc<RefCell<Node>>` (which scatters heap allocations and slows
//! traversal), every node lives contiguously in a `Vec<Node>` and is referenced
//! by a compact, `Copy` [`NodeId`].

mod parser;

use thiserror::Error;

pub use parser::{parse_html, parse_html_with_max_nodes};

/// A typed index into a [`Document`]'s node arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(pub(crate) u32);

impl NodeId {
    /// Constructs a [`NodeId`] from a zero-based arena index.
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        Self(index as u32)
    }

    /// Returns the raw zero-based index into the arena.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Errors produced while constructing or mutating a [`Document`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum DomError {
    #[error("DOM node budget exceeded (limit: {limit})")]
    NodeBudgetExceeded { limit: usize },
}

/// An HTML attribute (`name="value"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    pub name: String,
    pub value: String,
}

/// Element-specific payload (tag name + attributes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementData {
    pub tag: String,
    pub attrs: Vec<Attribute>,
}

impl ElementData {
    /// Looks up an attribute value by ASCII case-insensitive name.
    #[must_use]
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))
            .map(|a| a.value.as_str())
    }

    /// Returns the element's `id` attribute, if present.
    #[must_use]
    pub fn id(&self) -> Option<&str> {
        self.attr("id")
    }

    /// Returns the element's inline `style` attribute, if present.
    #[must_use]
    pub fn inline_style(&self) -> Option<&str> {
        self.attr("style")
    }

    /// Returns an iterator over whitespace-separated CSS class names.
    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class")
            .into_iter()
            .flat_map(str::split_whitespace)
    }

    /// Returns `true` if the element carries the exact CSS class name.
    #[must_use]
    pub fn has_class(&self, class_name: &str) -> bool {
        self.classes().any(|c| c == class_name)
    }
}

/// Payload carried by a DOM node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeData {
    Document,
    Doctype {
        name: String,
        public_id: String,
        system_id: String,
    },
    DocumentFragment,
    Element(ElementData),
    Text(String),
    Comment(String),
    ProcessingInstruction {
        target: String,
        data: String,
    },
}

/// A stylesheet reference discovered in HTML document order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StyleSource {
    /// Inline `<style>` element CSS text with optional `media` attribute.
    Inline { css: String, media: Option<String> },
    /// External `<link rel="stylesheet" href="...">` reference with optional `media` attribute.
    Link { href: String, media: Option<String> },
}

/// An embedded file attachment declared via `<link rel="attachment" href="...">`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentLink {
    pub href: String,
    pub mime_type: Option<String>,
    pub description: Option<String>,
    pub relationship: Option<String>,
    pub filename: Option<String>,
}

/// A single node stored inside the flat arena.
///
/// Children are stored as an intrusive doubly-linked list via [`NodeId`]s,
/// avoiding a separate `Vec<NodeId>` heap allocation per element.
#[derive(Debug, Clone)]
pub struct Node {
    pub data: NodeData,
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub prev_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
}

/// Arena-backed HTML document.
#[derive(Debug, Clone)]
pub struct Document {
    nodes: Vec<Node>,
    max_nodes: usize,
}

impl Document {
    /// Default defensive limit on DOM nodes per document.
    pub const DEFAULT_MAX_NODES: usize = 500_000;

    /// Creates an empty document containing only the root [`NodeData::Document`] node.
    #[must_use]
    pub fn new() -> Self {
        Self::with_max_nodes(Self::DEFAULT_MAX_NODES)
    }

    /// Creates an empty document with a custom maximum node budget.
    #[must_use]
    pub fn with_max_nodes(max_nodes: usize) -> Self {
        let root = Node {
            data: NodeData::Document,
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
        };
        Self {
            nodes: vec![root],
            max_nodes: max_nodes.max(1),
        }
    }

    /// Parses an HTML5 document string into a flat arena [`Document`] using `html5ever`.
    ///
    /// # Errors
    /// Returns [`DomError::NodeBudgetExceeded`] if the document exceeds [`Self::DEFAULT_MAX_NODES`].
    pub fn parse_html(html: &str) -> Result<Self, DomError> {
        parse_html(html)
    }

    /// Parses an HTML5 document string with a custom node budget.
    ///
    /// # Errors
    /// Returns [`DomError::NodeBudgetExceeded`] if the document exceeds `max_nodes`.
    pub fn parse_html_with_max_nodes(html: &str, max_nodes: usize) -> Result<Self, DomError> {
        parse_html_with_max_nodes(html, max_nodes)
    }

    /// Returns the [`NodeId`] of the root document node.
    #[must_use]
    pub const fn root(&self) -> NodeId {
        NodeId(0)
    }

    /// Returns the configured maximum node budget for this document.
    #[must_use]
    pub const fn max_nodes(&self) -> usize {
        self.max_nodes
    }

    /// Returns the total number of allocated nodes (including the root).
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Computes the maximum tree nesting depth iteratively (heap-allocated stack,
    /// immune to call-stack overflow on adversarially nested HTML).
    #[must_use]
    pub fn max_depth(&self) -> usize {
        let mut best = 0_usize;
        let mut stack = vec![(self.root(), 0_usize)];
        while let Some((node_id, depth)) = stack.pop() {
            best = best.max(depth);
            for child in self.children(node_id) {
                stack.push((child, depth + 1));
            }
        }
        best
    }

    /// Returns `true` if the document contains only the root node.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.len() <= 1
    }

    /// Retrieves a node by its [`NodeId`].
    #[must_use]
    pub fn get(&self, id: NodeId) -> &Node {
        &self.nodes[id.index()]
    }

    /// Retrieves a mutable reference to a node by its [`NodeId`].
    pub fn get_mut(&mut self, id: NodeId) -> &mut Node {
        &mut self.nodes[id.index()]
    }

    /// Returns the [`ElementData`] if `id` is an element node.
    #[must_use]
    pub fn element(&self, id: NodeId) -> Option<&ElementData> {
        match &self.get(id).data {
            NodeData::Element(el) => Some(el),
            _ => None,
        }
    }

    /// Returns an iterator over every allocated [`NodeId`] in arena order.
    pub fn node_ids(&self) -> impl Iterator<Item = NodeId> {
        (0..self.nodes.len()).map(|i| NodeId(i as u32))
    }

    /// Allocates a detached node in the arena.
    ///
    /// # Errors
    /// Returns [`DomError::NodeBudgetExceeded`] if adding the node exceeds `max_nodes`.
    pub fn alloc(&mut self, data: NodeData) -> Result<NodeId, DomError> {
        if self.nodes.len() >= self.max_nodes {
            return Err(DomError::NodeBudgetExceeded {
                limit: self.max_nodes,
            });
        }
        let id = NodeId(self.nodes.len() as u32);
        self.nodes.push(Node {
            data,
            parent: None,
            first_child: None,
            last_child: None,
            prev_sibling: None,
            next_sibling: None,
        });
        Ok(id)
    }

    /// Detaches `node` from its current parent and siblings, if any.
    pub fn remove_from_parent(&mut self, node: NodeId) {
        let Some(parent) = self.nodes[node.index()].parent.take() else {
            return;
        };
        let prev = self.nodes[node.index()].prev_sibling.take();
        let next = self.nodes[node.index()].next_sibling.take();

        if let Some(prev_id) = prev {
            self.nodes[prev_id.index()].next_sibling = next;
        } else {
            self.nodes[parent.index()].first_child = next;
        }

        if let Some(next_id) = next {
            self.nodes[next_id.index()].prev_sibling = prev;
        } else {
            self.nodes[parent.index()].last_child = prev;
        }
    }

    /// Appends `child` as the last child of `parent`, detaching it from any old parent first.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        if self.nodes[child.index()].parent.is_some() {
            self.remove_from_parent(child);
        }

        let prev_last = self.nodes[parent.index()].last_child;
        self.nodes[child.index()].parent = Some(parent);
        self.nodes[child.index()].prev_sibling = prev_last;
        self.nodes[child.index()].next_sibling = None;

        if let Some(prev) = prev_last {
            self.nodes[prev.index()].next_sibling = Some(child);
        } else {
            self.nodes[parent.index()].first_child = Some(child);
        }
        self.nodes[parent.index()].last_child = Some(child);
    }

    /// Inserts `new_node` immediately before `sibling` under `sibling`'s parent.
    ///
    /// If `sibling` has no parent, this is a no-op.
    pub fn insert_before(&mut self, sibling: NodeId, new_node: NodeId) {
        if sibling == new_node {
            return;
        }
        let Some(parent) = self.nodes[sibling.index()].parent else {
            return;
        };
        if self.nodes[new_node.index()].parent.is_some() {
            self.remove_from_parent(new_node);
        }

        let prev = self.nodes[sibling.index()].prev_sibling;
        self.nodes[new_node.index()].parent = Some(parent);
        self.nodes[new_node.index()].prev_sibling = prev;
        self.nodes[new_node.index()].next_sibling = Some(sibling);
        self.nodes[sibling.index()].prev_sibling = Some(new_node);

        if let Some(prev_id) = prev {
            self.nodes[prev_id.index()].next_sibling = Some(new_node);
        } else {
            self.nodes[parent.index()].first_child = Some(new_node);
        }
    }

    /// Moves all direct children of `old_parent` to the end of `new_parent`.
    pub fn reparent_children(&mut self, old_parent: NodeId, new_parent: NodeId) {
        if old_parent == new_parent {
            return;
        }
        while let Some(child) = self.nodes[old_parent.index()].first_child {
            self.append_child(new_parent, child);
        }
    }

    /// Appends text to `parent`, coalescing into the last child if it is already a text node.
    ///
    /// # Errors
    /// Returns [`DomError::NodeBudgetExceeded`] if a new text node must be allocated and exceeds `max_nodes`.
    pub fn append_text(&mut self, parent: NodeId, text: &str) -> Result<NodeId, DomError> {
        if let Some(last) = self.nodes[parent.index()].last_child
            && let NodeData::Text(existing) = &mut self.nodes[last.index()].data
        {
            existing.push_str(text);
            return Ok(last);
        }
        let id = self.alloc(NodeData::Text(text.to_owned()))?;
        self.append_child(parent, id);
        Ok(id)
    }

    /// Inserts text immediately before `sibling`, coalescing into the previous sibling if it is a text node.
    ///
    /// # Errors
    /// Returns [`DomError::NodeBudgetExceeded`] if a new text node must be allocated and exceeds `max_nodes`.
    pub fn insert_text_before(
        &mut self,
        sibling: NodeId,
        text: &str,
    ) -> Result<Option<NodeId>, DomError> {
        if self.nodes[sibling.index()].parent.is_none() {
            return Ok(None);
        }
        if let Some(prev) = self.nodes[sibling.index()].prev_sibling
            && let NodeData::Text(existing) = &mut self.nodes[prev.index()].data
        {
            existing.push_str(text);
            return Ok(Some(prev));
        }
        let id = self.alloc(NodeData::Text(text.to_owned()))?;
        self.insert_before(sibling, id);
        Ok(Some(id))
    }

    /// Iterates over the direct children of `parent`.
    #[must_use]
    pub fn children(&self, parent: NodeId) -> ChildrenIter<'_> {
        ChildrenIter {
            doc: self,
            next: self.get(parent).first_child,
        }
    }

    /// Iterates over all descendants of `root` (including `root` itself) in pre-order.
    ///
    /// Traversal is iterative using arena links, avoiding recursion stack overflow
    /// on deeply nested HTML documents.
    #[must_use]
    pub const fn descendants(&self, root: NodeId) -> DescendantsIter<'_> {
        DescendantsIter {
            doc: self,
            root,
            next: Some(root),
        }
    }

    /// Returns the first `<body>` element in the document, if present.
    #[must_use]
    pub fn body(&self) -> Option<NodeId> {
        self.descendants(self.root()).find(|&id| {
            self.element(id)
                .is_some_and(|el| el.tag.eq_ignore_ascii_case("body"))
        })
    }

    /// Concatenates all descendant text node contents beneath `root`.
    #[must_use]
    pub fn text_content(&self, root: NodeId) -> String {
        let mut out = String::new();
        for id in self.descendants(root) {
            if let NodeData::Text(text) = &self.get(id).data {
                out.push_str(text);
            }
        }
        out
    }

    /// Extracts the CSS text of all `<style>` elements in document order.
    #[must_use]
    pub fn style_sheets(&self) -> Vec<String> {
        let mut sheets = Vec::new();
        for id in self.descendants(self.root()) {
            if self
                .element(id)
                .is_some_and(|el| el.tag.eq_ignore_ascii_case("style"))
            {
                let css = self.text_content(id);
                if !css.trim().is_empty() {
                    sheets.push(css);
                }
            }
        }
        sheets
    }

    /// Extracts all `<style>` elements and active `<link rel="stylesheet" href="...">` references
    /// in exact HTML document order.
    ///
    /// Follows HTML link-type rules: `rel` is matched as an ASCII case-insensitive whitespace-separated
    /// token list containing `"stylesheet"` and excluding `"alternate"` (alternate stylesheets are
    /// inactive by default).
    #[must_use]
    pub fn style_sources(&self) -> Vec<StyleSource> {
        let mut sources = Vec::new();
        for id in self.descendants(self.root()) {
            let Some(el) = self.element(id) else {
                continue;
            };
            if el.tag.eq_ignore_ascii_case("style") {
                let css = self.text_content(id);
                if !css.trim().is_empty() {
                    let media = el
                        .attr("media")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    sources.push(StyleSource::Inline { css, media });
                }
            } else if el.tag.eq_ignore_ascii_case("link")
                && let Some(rel) = el.attr("rel")
            {
                let mut is_stylesheet = false;
                let mut is_alternate = false;
                for token in rel.split_ascii_whitespace() {
                    if token.eq_ignore_ascii_case("stylesheet") {
                        is_stylesheet = true;
                    } else if token.eq_ignore_ascii_case("alternate") {
                        is_alternate = true;
                    }
                }
                if is_stylesheet
                    && !is_alternate
                    && let Some(href) = el.attr("href").map(str::trim).filter(|s| !s.is_empty())
                {
                    let media = el
                        .attr("media")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    sources.push(StyleSource::Link {
                        href: href.to_owned(),
                        media,
                    });
                }
            }
        }
        sources
    }

    /// Extracts all `<link rel="attachment" href="...">` elements in document order.
    ///
    /// Supports optional `type` (MIME type), `title` (human-readable description),
    /// `download` (embedded filename override), and `data-relationship` (PDF `/AFRelationship`
    /// such as `source`, `data`, `alternative`, `supplement`, or `unspecified`).
    #[must_use]
    pub fn attachment_links(&self) -> Vec<AttachmentLink> {
        let mut links = Vec::new();
        for id in self.descendants(self.root()) {
            let Some(el) = self.element(id) else {
                continue;
            };
            if el.tag.eq_ignore_ascii_case("link")
                && let Some(rel) = el.attr("rel")
                && rel
                    .split_ascii_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("attachment"))
                && let Some(href) = el.attr("href").map(str::trim).filter(|s| !s.is_empty())
            {
                links.push(AttachmentLink {
                    href: href.to_owned(),
                    mime_type: el
                        .attr("type")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned),
                    description: el
                        .attr("title")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned),
                    relationship: el
                        .attr("data-relationship")
                        .or_else(|| el.attr("relationship"))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned),
                    filename: el
                        .attr("download")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned),
                });
            }
        }
        links
    }

    /// Serializes an inline `<svg>` element subtree into standalone XML bytes suitable for
    /// SVG parsers such as `usvg`.
    ///
    /// Automatically injects `xmlns="http://www.w3.org/2000/svg"` on the root `<svg>` element
    /// if missing, and optionally sets a fallback `font-family` attribute on the root when none
    /// is declared on the element.
    #[must_use]
    pub fn serialize_svg(&self, svg_id: NodeId, default_font_family: Option<&str>) -> String {
        let mut out = String::new();
        self.write_xml_node(svg_id, true, default_font_family, &mut out);
        out
    }

    fn write_xml_node(
        &self,
        node_id: NodeId,
        is_svg_root: bool,
        default_font_family: Option<&str>,
        out: &mut String,
    ) {
        match &self.get(node_id).data {
            NodeData::Element(el) => {
                out.push('<');
                out.push_str(&el.tag);

                let mut has_xmlns = false;
                let mut has_font_family = false;
                for attr in &el.attrs {
                    if attr.name.eq_ignore_ascii_case("xmlns") {
                        has_xmlns = true;
                    }
                    if attr.name.eq_ignore_ascii_case("font-family") {
                        has_font_family = true;
                    }
                    out.push(' ');
                    out.push_str(&attr.name);
                    out.push_str("=\"");
                    push_xml_attr_escaped(&attr.value, out);
                    out.push('"');
                }
                if is_svg_root && !has_xmlns {
                    out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
                }
                if is_svg_root
                    && !has_font_family
                    && let Some(family) = default_font_family
                    && !family.is_empty()
                {
                    out.push_str(" font-family=\"");
                    push_xml_attr_escaped(family, out);
                    out.push('"');
                }

                if self.get(node_id).first_child.is_none() {
                    out.push_str("/>");
                } else {
                    out.push('>');
                    for child_id in self.children(node_id) {
                        self.write_xml_node(child_id, false, None, out);
                    }
                    out.push_str("</");
                    out.push_str(&el.tag);
                    out.push('>');
                }
            }
            NodeData::Text(text) => {
                push_xml_text_escaped(text, out);
            }
            _ => {}
        }
    }
}

fn push_xml_text_escaped(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn push_xml_attr_escaped(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

/// Iterator over a node's direct children.
pub struct ChildrenIter<'a> {
    doc: &'a Document,
    next: Option<NodeId>,
}

impl Iterator for ChildrenIter<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<Self::Item> {
        let current = self.next?;
        self.next = self.doc.get(current).next_sibling;
        Some(current)
    }
}

/// Non-recursive pre-order iterator over a subtree starting at `root`.
pub struct DescendantsIter<'a> {
    doc: &'a Document,
    root: NodeId,
    next: Option<NodeId>,
}

impl Iterator for DescendantsIter<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<Self::Item> {
        let current = self.next?;
        let node = self.doc.get(current);
        if let Some(first_child) = node.first_child {
            self.next = Some(first_child);
        } else {
            let mut cursor = current;
            loop {
                if cursor == self.root {
                    self.next = None;
                    break;
                }
                if let Some(sibling) = self.doc.get(cursor).next_sibling {
                    self.next = Some(sibling);
                    break;
                }
                if let Some(parent) = self.doc.get(cursor).parent {
                    cursor = parent;
                } else {
                    self.next = None;
                    break;
                }
            }
        }
        Some(current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arena_tree_appends_and_iterates_children() {
        let mut doc = Document::new();
        let root = doc.root();

        let div = doc
            .alloc(NodeData::Element(ElementData {
                tag: "div".into(),
                attrs: vec![Attribute {
                    name: "class".into(),
                    value: "card primary".into(),
                }],
            }))
            .unwrap();
        let text = doc.alloc(NodeData::Text("Hello Charta".into())).unwrap();

        doc.append_child(root, div);
        doc.append_child(div, text);

        assert_eq!(doc.children(root).collect::<Vec<_>>(), vec![div]);
        assert_eq!(doc.children(div).collect::<Vec<_>>(), vec![text]);

        if let NodeData::Element(el) = &doc.get(div).data {
            assert_eq!(el.classes().collect::<Vec<_>>(), vec!["card", "primary"]);
            assert!(el.has_class("primary"));
            assert!(!el.has_class("secondary"));
        } else {
            panic!("expected element node");
        }
    }

    #[test]
    fn enforces_node_budget() {
        let mut doc = Document::with_max_nodes(2);
        assert!(doc.alloc(NodeData::Text("ok".into())).is_ok());
        assert_eq!(
            doc.alloc(NodeData::Text("too many".into())),
            Err(DomError::NodeBudgetExceeded { limit: 2 })
        );
    }

    #[test]
    fn parses_html5_document_with_styles_and_entities() {
        let html = r#"<!DOCTYPE html>
            <html>
              <head>
                <style>@page { size: A4; } h1 { color: #112233; }</style>
              </head>
              <body>
                <h1 id="title" class="hero main">Hello &amp; Welcome</h1>
                <p>Unclosed paragraph
                <p>Second paragraph</p>
              </body>
            </html>"#;

        let doc = Document::parse_html(html).unwrap();
        let styles = doc.style_sheets();
        assert_eq!(styles.len(), 1);
        assert!(styles[0].contains("@page { size: A4; }"));

        let body = doc.body().expect("body element should exist");
        let body_children: Vec<NodeId> = doc
            .children(body)
            .filter(|&id| doc.element(id).is_some())
            .collect();
        assert_eq!(body_children.len(), 3);

        let h1 = doc.element(body_children[0]).unwrap();
        assert_eq!(h1.tag, "h1");
        assert_eq!(h1.id(), Some("title"));
        assert!(h1.has_class("hero"));
        assert_eq!(doc.text_content(body_children[0]), "Hello & Welcome");

        // HTML5 parser auto-closes the first <p> when the second <p> opens.
        assert_eq!(doc.element(body_children[1]).unwrap().tag, "p");
        assert_eq!(doc.element(body_children[2]).unwrap().tag, "p");
        assert_eq!(doc.text_content(body_children[2]), "Second paragraph");
    }

    #[test]
    fn handles_foster_parenting_and_malformed_markup() {
        // Text directly inside <table> triggers HTML5 foster parenting (`append_based_on_parent_node`).
        let html = "<table>oops<tr><td>cell</td></tr></table>";
        let doc = Document::parse_html(html).unwrap();
        let body = doc.body().unwrap();
        let text = doc.text_content(body);
        assert!(text.contains("oops"));
        assert!(text.contains("cell"));
    }

    #[test]
    fn html5_parser_enforces_node_budget() {
        let html = "<div><span>a</span><span>b</span><span>c</span><span>d</span></div>";
        for limit in 1..=8 {
            let err = Document::parse_html_with_max_nodes(html, limit).unwrap_err();
            assert_eq!(err, DomError::NodeBudgetExceeded { limit });
        }

        // Regression test: complex HTML with <head>, <style>, <strong>, <a>, <svg>, and <table>
        // must never panic inside html5ever regardless of which node trips the budget.
        let complex = r##"<!DOCTYPE html><html><head><title>T</title><style>a{color:red}</style></head>
            <body><h1>H</h1><div><strong>R</strong><a href="#d">L</a></div>
            <svg width="10" height="10"><rect /><text>X</text></svg>
            <table><thead><tr><th>A</th></tr></thead><tbody><tr><td>B</td></tr></tbody></table>
            </body></html>"##;
        for limit in 1..=25 {
            let err = Document::parse_html_with_max_nodes(complex, limit).unwrap_err();
            assert_eq!(err, DomError::NodeBudgetExceeded { limit });
        }
    }
}
