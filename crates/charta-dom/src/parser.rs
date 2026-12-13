//! `html5ever` `TreeSink` implementation targeting Charta's flat arena [`Document`].

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{
    Attribute as HtmlAttribute, LocalName, Namespace, ParseOpts, QualName, parse_document,
};

use crate::{Attribute, Document, DomError, ElementData, NodeData, NodeId};

const CHUNK_BYTES: usize = 4096;

/// Parses an HTML5 document into a flat arena [`Document`] using [`Document::DEFAULT_MAX_NODES`].
///
/// # Errors
/// Returns [`DomError::NodeBudgetExceeded`] if the document exceeds [`Document::DEFAULT_MAX_NODES`].
pub fn parse_html(html: &str) -> Result<Document, DomError> {
    parse_html_with_max_nodes(html, Document::DEFAULT_MAX_NODES)
}

/// Parses an HTML5 document into a flat arena [`Document`] with an explicit node budget.
///
/// Feeds input incrementally in bounded chunks so oversized inputs abort promptly
/// once the node budget is exceeded.
///
/// # Errors
/// Returns [`DomError::NodeBudgetExceeded`] if parsing exceeds `max_nodes`.
pub fn parse_html_with_max_nodes(html: &str, max_nodes: usize) -> Result<Document, DomError> {
    let limit = max_nodes.max(1);
    let budget_flag = Rc::new(Cell::new(false));
    let sink = ArenaSink::new(limit, Rc::clone(&budget_flag));
    let mut parser = parse_document(sink, ParseOpts::default());

    let mut rest = html;
    while !rest.is_empty() {
        let mut split = rest.len().min(CHUNK_BYTES);
        while split > 0 && !rest.is_char_boundary(split) {
            split -= 1;
        }
        let (chunk, tail) = rest.split_at(split);
        rest = tail;

        parser.process(StrTendril::from(chunk));
        if budget_flag.get() {
            return Err(DomError::NodeBudgetExceeded { limit });
        }
    }

    parser.finish()
}

#[derive(Debug, Clone)]
struct OwnedElemName(QualName);

impl ElemName for OwnedElemName {
    fn ns(&self) -> &Namespace {
        &self.0.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.0.local
    }
}

struct SinkState {
    doc: Document,
    /// Parallel table of `html5ever` `QualName`s indexed by `NodeId::index()`,
    /// dropped automatically when parsing finishes.
    qual_names: Vec<Option<QualName>>,
    /// Tracks `QualName`s for overflow elements created during the final 4 KiB chunk after
    /// the budget trips so `html5ever` invariants (`head_elem`, active formatting elements,
    /// open elements stack) remain valid until chunk abort drops `SinkState`.
    overflow_qual_names: HashMap<NodeId, QualName>,
    /// Maps `<template>` element `NodeId` to its content `DocumentFragment` `NodeId`.
    template_contents: HashMap<NodeId, NodeId>,
    /// Tracks `MathML` `annotation-xml` HTML integration points.
    mathml_integration_points: Vec<NodeId>,
    /// Shared flag checked between input chunks to abort promptly.
    budget_flag: Rc<Cell<bool>>,
    /// Synthetic non-colliding IDs handed out after the budget trips.
    next_overflow_id: u32,
}

impl SinkState {
    fn new(max_nodes: usize, budget_flag: Rc<Cell<bool>>) -> Self {
        let doc = Document::with_max_nodes(max_nodes);
        let limit = doc.max_nodes();
        Self {
            doc,
            qual_names: vec![None],
            overflow_qual_names: HashMap::new(),
            template_contents: HashMap::new(),
            mathml_integration_points: Vec::new(),
            budget_flag,
            next_overflow_id: limit.try_into().unwrap_or(u32::MAX),
        }
    }

    fn budget_exceeded(&self) -> bool {
        self.budget_flag.get()
    }

    fn overflow_handle(&mut self, qual_name: Option<QualName>) -> NodeId {
        self.budget_flag.set(true);
        let id = NodeId(self.next_overflow_id);
        self.next_overflow_id = self.next_overflow_id.saturating_add(1);
        if let Some(qn) = qual_name {
            self.overflow_qual_names.insert(id, qn);
        }
        id
    }

    fn alloc_node(&mut self, data: NodeData, qual_name: Option<QualName>) -> NodeId {
        if self.budget_exceeded() {
            return self.overflow_handle(qual_name);
        }
        match self.doc.alloc(data) {
            Ok(id) => {
                self.qual_names.push(qual_name);
                id
            }
            Err(DomError::NodeBudgetExceeded { .. }) => self.overflow_handle(qual_name),
        }
    }

    fn is_live(&self, id: NodeId) -> bool {
        !self.budget_exceeded() && id.index() < self.doc.len()
    }
}

struct ArenaSink {
    state: RefCell<SinkState>,
}

impl ArenaSink {
    fn new(max_nodes: usize, budget_flag: Rc<Cell<bool>>) -> Self {
        Self {
            state: RefCell::new(SinkState::new(max_nodes, budget_flag)),
        }
    }
}

impl TreeSink for ArenaSink {
    type Handle = NodeId;
    type Output = Result<Document, DomError>;
    type ElemName<'a>
        = OwnedElemName
    where
        Self: 'a;

    fn finish(self) -> Self::Output {
        let state = self.state.into_inner();
        if state.budget_exceeded() {
            Err(DomError::NodeBudgetExceeded {
                limit: state.doc.max_nodes(),
            })
        } else {
            Ok(state.doc)
        }
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {
        // HTML5 parsing is intentionally forgiving; errors are non-fatal.
    }

    fn get_document(&self) -> Self::Handle {
        self.state.borrow().doc.root()
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> Self::ElemName<'a> {
        let state = self.state.borrow();
        let qual_name = state
            .qual_names
            .get(target.index())
            .and_then(Clone::clone)
            .or_else(|| state.overflow_qual_names.get(target).cloned())
            .unwrap_or_else(|| QualName::new(None, Namespace::default(), LocalName::default()));
        OwnedElemName(qual_name)
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<HtmlAttribute>,
        flags: ElementFlags,
    ) -> Self::Handle {
        let mut state = self.state.borrow_mut();
        let converted_attrs = attrs
            .into_iter()
            .map(|a| {
                let attr_name = match &a.name.prefix {
                    Some(prefix) if !prefix.is_empty() => format!("{prefix}:{}", a.name.local),
                    _ => a.name.local.to_string(),
                };
                Attribute {
                    name: attr_name,
                    value: a.value.to_string(),
                }
            })
            .collect();
        let tag = name.local.to_string();
        let id = state.alloc_node(
            NodeData::Element(ElementData {
                tag,
                attrs: converted_attrs,
            }),
            Some(name),
        );

        if flags.template && state.is_live(id) {
            let frag = state.alloc_node(NodeData::DocumentFragment, None);
            state.template_contents.insert(id, frag);
        }
        if flags.mathml_annotation_xml_integration_point && state.is_live(id) {
            state.mathml_integration_points.push(id);
        }

        id
    }

    fn create_comment(&self, text: StrTendril) -> Self::Handle {
        self.state
            .borrow_mut()
            .alloc_node(NodeData::Comment(text.to_string()), None)
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> Self::Handle {
        self.state.borrow_mut().alloc_node(
            NodeData::ProcessingInstruction {
                target: target.to_string(),
                data: data.to_string(),
            },
            None,
        )
    }

    fn append(&self, parent: &Self::Handle, child: NodeOrText<Self::Handle>) {
        let mut state = self.state.borrow_mut();
        if !state.is_live(*parent) {
            return;
        }
        match child {
            NodeOrText::AppendNode(node) => {
                if state.is_live(node) {
                    state.doc.append_child(*parent, node);
                }
            }
            NodeOrText::AppendText(text) => {
                let prev_len = state.doc.len();
                match state.doc.append_text(*parent, &text) {
                    Ok(_) => {
                        if state.doc.len() > prev_len {
                            state.qual_names.push(None);
                        }
                    }
                    Err(DomError::NodeBudgetExceeded { .. }) => {
                        state.budget_flag.set(true);
                    }
                }
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: NodeOrText<Self::Handle>,
    ) {
        let has_parent = {
            let state = self.state.borrow();
            state.is_live(*element) && state.doc.get(*element).parent.is_some()
        };
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        public_id: StrTendril,
        system_id: StrTendril,
    ) {
        let mut state = self.state.borrow_mut();
        let root = state.doc.root();
        let id = state.alloc_node(
            NodeData::Doctype {
                name: name.to_string(),
                public_id: public_id.to_string(),
                system_id: system_id.to_string(),
            },
            None,
        );
        if state.is_live(id) {
            state.doc.append_child(root, id);
        }
    }

    fn pop(&self, _node: &Self::Handle) {
        // Keep `overflow_qual_names` intact until the current 4 KiB chunk finishes and
        // `SinkState` is dropped: `html5ever` still queries `elem_name` on popped handles
        // such as `head_elem` and active formatting elements.
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        let mut state = self.state.borrow_mut();
        if let Some(&frag) = state.template_contents.get(target) {
            frag
        } else {
            let frag = state.alloc_node(NodeData::DocumentFragment, None);
            state.template_contents.insert(*target, frag);
            frag
        }
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Self::Handle, new_node: NodeOrText<Self::Handle>) {
        let mut state = self.state.borrow_mut();
        if !state.is_live(*sibling) {
            return;
        }
        match new_node {
            NodeOrText::AppendNode(node) => {
                if state.is_live(node) {
                    state.doc.insert_before(*sibling, node);
                }
            }
            NodeOrText::AppendText(text) => {
                let prev_len = state.doc.len();
                match state.doc.insert_text_before(*sibling, &text) {
                    Ok(_) => {
                        if state.doc.len() > prev_len {
                            state.qual_names.push(None);
                        }
                    }
                    Err(DomError::NodeBudgetExceeded { .. }) => {
                        state.budget_flag.set(true);
                    }
                }
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<HtmlAttribute>) {
        let mut state = self.state.borrow_mut();
        if !state.is_live(*target) {
            return;
        }
        if let NodeData::Element(el) = &mut state.doc.get_mut(*target).data {
            for attr in attrs {
                let name = attr.name.local.to_string();
                if !el.attrs.iter().any(|existing| existing.name == name) {
                    el.attrs.push(Attribute {
                        name,
                        value: attr.value.to_string(),
                    });
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        let mut state = self.state.borrow_mut();
        if state.is_live(*target) {
            state.doc.remove_from_parent(*target);
        }
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        let mut state = self.state.borrow_mut();
        if state.is_live(*node) && state.is_live(*new_parent) {
            state.doc.reparent_children(*node, *new_parent);
        }
    }

    fn is_mathml_annotation_xml_integration_point(&self, handle: &Self::Handle) -> bool {
        self.state
            .borrow()
            .mathml_integration_points
            .contains(handle)
    }
}
