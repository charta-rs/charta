//! Flat, arena-allocated DOM for Charta.
//!
//! Instead of `Rc<RefCell<Node>>` (which scatters heap allocations and slows
//! traversal), every node lives contiguously in a `Vec<Node>` and is referenced
//! by a compact, `Copy` [`NodeId`].

use thiserror::Error;

/// A typed index into a [`Document`]'s node arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(u32);

impl NodeId {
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

    /// Returns an iterator over whitespace-separated CSS class names.
    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class")
            .into_iter()
            .flat_map(str::split_whitespace)
    }
}

/// Payload carried by a DOM node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeData {
    Document,
    Element(ElementData),
    Text(String),
    Comment(String),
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

    /// Returns the [`NodeId`] of the root document node.
    #[must_use]
    pub const fn root(&self) -> NodeId {
        NodeId(0)
    }

    /// Returns the total number of allocated nodes (including the root).
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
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

    /// Appends `child` as the last child of `parent`.
    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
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

    /// Iterates over the direct children of `parent`.
    #[must_use]
    pub fn children(&self, parent: NodeId) -> ChildrenIter<'_> {
        ChildrenIter {
            doc: self,
            next: self.get(parent).first_child,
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
}
