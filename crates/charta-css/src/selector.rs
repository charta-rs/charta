//! CSS selector AST, `cssparser`-based parser, specificity, and DOM matching.

use charta_dom::{Document, ElementData, NodeData, NodeId};
use cssparser::{Parser, Token, parse_nth};

use crate::CssParseError;

/// Maximum nesting depth for `:is()`, `:where()`, and `:not()` selector lists.
const MAX_SELECTOR_DEPTH: usize = 32;

/// CSS selector specificity `(id_count, class_and_attr_count, tag_count)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Specificity(pub u16, pub u16, pub u16);

impl Specificity {
    /// Specificity of an inline `style="..."` attribute (higher than any selector).
    pub const INLINE: Self = Self(u16::MAX, u16::MAX, u16::MAX);

    #[must_use]
    const fn add_saturating(self, other: Self) -> Self {
        Self(
            self.0.saturating_add(other.0),
            self.1.saturating_add(other.1),
            self.2.saturating_add(other.2),
        )
    }
}

/// Combinator linking two compound selectors in a complex selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    /// `A B`
    Descendant,
    /// `A > B`
    Child,
    /// `A + B`
    NextSibling,
    /// `A ~ B`
    SubsequentSibling,
}

/// Supported pseudo-elements (`::before`, `::after`, `::footnote-call`, `::footnote-marker`, `::first-letter`, `::first-line`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PseudoElement {
    Before,
    After,
    FootnoteCall,
    FootnoteMarker,
    FirstLetter,
    FirstLine,
}

/// Supported structural and functional pseudo-classes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PseudoClass {
    Root,
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
    Empty,
    NthChild(i32, i32),
    NthLastChild(i32, i32),
    NthOfType(i32, i32),
    NthLastOfType(i32, i32),
    Not(Vec<Selector>),
    Is(Vec<Selector>),
    Where(Vec<Selector>),
}

impl PseudoClass {
    /// Returns this pseudo-class's W3C Selectors Level 4 specificity contribution.
    #[must_use]
    pub fn specificity(&self) -> Specificity {
        match self {
            Self::Where(_) => Specificity(0, 0, 0),
            Self::Is(list) | Self::Not(list) => list
                .iter()
                .map(|sel| sel.specificity)
                .max()
                .unwrap_or_default(),
            Self::Root
            | Self::FirstChild
            | Self::LastChild
            | Self::OnlyChild
            | Self::FirstOfType
            | Self::LastOfType
            | Self::OnlyOfType
            | Self::Empty
            | Self::NthChild(_, _)
            | Self::NthLastChild(_, _)
            | Self::NthOfType(_, _)
            | Self::NthLastOfType(_, _) => Specificity(0, 1, 0),
        }
    }
}

/// Simple attribute selector (`[attr]` or `[attr="value"]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttrSelector {
    pub name: String,
    pub value: Option<String>,
}

/// Precomputed O(1) element sibling links and 1-based child/type indices for fast
/// structural pseudo-class and sibling combinator (`+`, `~`) matching.
#[derive(Debug)]
pub(crate) struct DomIndex {
    elem_child_index: Vec<i32>,
    elem_child_index_from_last: Vec<i32>,
    type_index: Vec<i32>,
    type_index_from_last: Vec<i32>,
    prev_elem_sibling: Vec<Option<NodeId>>,
    next_elem_sibling: Vec<Option<NodeId>>,
}

impl DomIndex {
    #[must_use]
    pub(crate) fn build(doc: &Document) -> Self {
        let len = doc.len();
        let mut elem_child_index = vec![0_i32; len];
        let mut elem_child_index_from_last = vec![0_i32; len];
        let mut type_index = vec![0_i32; len];
        let mut type_index_from_last = vec![0_i32; len];
        let mut prev_elem_sibling = vec![None; len];
        let mut next_elem_sibling = vec![None; len];
        let mut elem_children: Vec<NodeId> = Vec::new();
        let mut tag_counts: std::collections::HashMap<String, i32> =
            std::collections::HashMap::new();

        for parent_idx in 0..len {
            let parent_id = NodeId::from_index(parent_idx);
            elem_children.clear();
            tag_counts.clear();
            let mut last_elem: Option<NodeId> = None;

            for child_id in doc.children(parent_id) {
                if let Some(el) = doc.element(child_id) {
                    elem_children.push(child_id);
                    let ci = child_id.index();
                    elem_child_index[ci] = i32::try_from(elem_children.len()).unwrap_or(i32::MAX);
                    let key = el.tag.to_ascii_lowercase();
                    let entry = tag_counts.entry(key).or_insert(0);
                    *entry = entry.saturating_add(1);
                    type_index[ci] = *entry;

                    prev_elem_sibling[ci] = last_elem;
                    if let Some(prev) = last_elem {
                        next_elem_sibling[prev.index()] = Some(child_id);
                    }
                    last_elem = Some(child_id);
                }
            }

            let total_elems = i32::try_from(elem_children.len()).unwrap_or(i32::MAX);
            for &child_id in &elem_children {
                let ci = child_id.index();
                elem_child_index_from_last[ci] = total_elems
                    .saturating_sub(elem_child_index[ci])
                    .saturating_add(1);
                if let Some(el) = doc.element(child_id) {
                    let total_of_type = tag_counts
                        .get(&el.tag.to_ascii_lowercase())
                        .copied()
                        .unwrap_or(0);
                    type_index_from_last[ci] = total_of_type
                        .saturating_sub(type_index[ci])
                        .saturating_add(1);
                }
            }
        }

        Self {
            elem_child_index,
            elem_child_index_from_last,
            type_index,
            type_index_from_last,
            prev_elem_sibling,
            next_elem_sibling,
        }
    }
}

/// A compound selector such as `div.card.primary#hero`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompoundSelector {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attrs: Vec<AttrSelector>,
    pub pseudos: Vec<PseudoClass>,
}

impl CompoundSelector {
    fn is_empty(&self, saw_universal: bool) -> bool {
        !saw_universal
            && self.tag.is_none()
            && self.id.is_none()
            && self.classes.is_empty()
            && self.attrs.is_empty()
            && self.pseudos.is_empty()
    }

    #[must_use]
    pub fn specificity(&self) -> Specificity {
        let mut spec = Specificity(
            u16::from(self.id.is_some()),
            (self.classes.len() + self.attrs.len())
                .try_into()
                .unwrap_or(u16::MAX),
            u16::from(self.tag.is_some()),
        );
        for pseudo in &self.pseudos {
            spec = spec.add_saturating(pseudo.specificity());
        }
        spec
    }

    #[must_use]
    pub fn matches(&self, doc: &Document, node_id: NodeId, el: &ElementData) -> bool {
        self.matches_opt_index(doc, node_id, el, None)
    }

    pub(crate) fn matches_indexed(
        &self,
        doc: &Document,
        node_id: NodeId,
        el: &ElementData,
        dom_index: &DomIndex,
    ) -> bool {
        self.matches_opt_index(doc, node_id, el, Some(dom_index))
    }

    #[allow(clippy::too_many_lines)]
    fn matches_opt_index(
        &self,
        doc: &Document,
        node_id: NodeId,
        el: &ElementData,
        dom_index: Option<&DomIndex>,
    ) -> bool {
        if let Some(tag) = &self.tag
            && !el.tag.eq_ignore_ascii_case(tag)
        {
            return false;
        }
        if let Some(id) = &self.id
            && el.id() != Some(id.as_str())
        {
            return false;
        }
        if !self.classes.iter().all(|c| el.has_class(c)) {
            return false;
        }
        for attr in &self.attrs {
            match (el.attr(&attr.name), &attr.value) {
                (Some(actual), Some(expected)) if actual == expected => {}
                (Some(_), None) => {}
                _ => return false,
            }
        }
        for pseudo in &self.pseudos {
            match pseudo {
                PseudoClass::Root => {
                    if doc.get(node_id).parent != Some(doc.root()) {
                        return false;
                    }
                }
                PseudoClass::FirstChild => {
                    if has_prev_elem_sibling(doc, node_id, dom_index) {
                        return false;
                    }
                }
                PseudoClass::LastChild => {
                    if has_next_elem_sibling(doc, node_id, dom_index) {
                        return false;
                    }
                }
                PseudoClass::OnlyChild => {
                    if has_prev_elem_sibling(doc, node_id, dom_index)
                        || has_next_elem_sibling(doc, node_id, dom_index)
                    {
                        return false;
                    }
                }
                PseudoClass::FirstOfType => {
                    let idx = dom_index.map_or_else(
                        || element_type_index(doc, node_id, &el.tag),
                        |i| i.type_index[node_id.index()],
                    );
                    if idx != 1 {
                        return false;
                    }
                }
                PseudoClass::LastOfType => {
                    let idx = dom_index.map_or_else(
                        || element_type_index_from_last(doc, node_id, &el.tag),
                        |i| i.type_index_from_last[node_id.index()],
                    );
                    if idx != 1 {
                        return false;
                    }
                }
                PseudoClass::OnlyOfType => {
                    let from_start = dom_index.map_or_else(
                        || element_type_index(doc, node_id, &el.tag),
                        |i| i.type_index[node_id.index()],
                    );
                    if from_start != 1 {
                        return false;
                    }
                    let from_end = dom_index.map_or_else(
                        || element_type_index_from_last(doc, node_id, &el.tag),
                        |i| i.type_index_from_last[node_id.index()],
                    );
                    if from_end != 1 {
                        return false;
                    }
                }
                PseudoClass::Empty => {
                    let is_empty =
                        doc.children(node_id)
                            .all(|child_id| match &doc.get(child_id).data {
                                NodeData::Element(_) => false,
                                NodeData::Text(t) => t.is_empty(),
                                _ => true,
                            });
                    if !is_empty {
                        return false;
                    }
                }
                PseudoClass::NthChild(a, b) => {
                    let index = dom_index.map_or_else(
                        || element_child_index(doc, node_id),
                        |idx| idx.elem_child_index[node_id.index()],
                    );
                    if !matches_an_plus_b(*a, *b, index) {
                        return false;
                    }
                }
                PseudoClass::NthLastChild(a, b) => {
                    let index = dom_index.map_or_else(
                        || element_child_index_from_last(doc, node_id),
                        |idx| idx.elem_child_index_from_last[node_id.index()],
                    );
                    if !matches_an_plus_b(*a, *b, index) {
                        return false;
                    }
                }
                PseudoClass::NthOfType(a, b) => {
                    let index = dom_index.map_or_else(
                        || element_type_index(doc, node_id, &el.tag),
                        |idx| idx.type_index[node_id.index()],
                    );
                    if !matches_an_plus_b(*a, *b, index) {
                        return false;
                    }
                }
                PseudoClass::NthLastOfType(a, b) => {
                    let index = dom_index.map_or_else(
                        || element_type_index_from_last(doc, node_id, &el.tag),
                        |idx| idx.type_index_from_last[node_id.index()],
                    );
                    if !matches_an_plus_b(*a, *b, index) {
                        return false;
                    }
                }
                PseudoClass::Not(list) => {
                    if list
                        .iter()
                        .any(|sel| sel.matches_opt_index(doc, node_id, dom_index))
                    {
                        return false;
                    }
                }
                PseudoClass::Is(list) | PseudoClass::Where(list) => {
                    if !list
                        .iter()
                        .any(|sel| sel.matches_opt_index(doc, node_id, dom_index))
                    {
                        return false;
                    }
                }
            }
        }
        true
    }
}

/// A complex CSS selector consisting of one or more compound selectors joined by combinators.
///
/// Stored left-to-right: `first` followed by zero or more `(combinator, compound)` pairs,
/// with an optional trailing [`PseudoElement`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    pub first: CompoundSelector,
    pub rest: Vec<(Combinator, CompoundSelector)>,
    pub pseudo_element: Option<PseudoElement>,
    pub specificity: Specificity,
}

impl Selector {
    #[must_use]
    pub fn new(first: CompoundSelector, rest: Vec<(Combinator, CompoundSelector)>) -> Self {
        Self::with_pseudo_element(first, rest, None)
    }

    #[must_use]
    pub fn with_pseudo_element(
        first: CompoundSelector,
        rest: Vec<(Combinator, CompoundSelector)>,
        pseudo_element: Option<PseudoElement>,
    ) -> Self {
        let mut spec = first.specificity();
        for (_, compound) in &rest {
            spec = spec.add_saturating(compound.specificity());
        }
        if pseudo_element.is_some() {
            spec.2 = spec.2.saturating_add(1);
        }
        Self {
            first,
            rest,
            pseudo_element,
            specificity: spec,
        }
    }

    /// Returns the rightmost compound selector's tag filter, if any (for rule bucketing).
    #[must_use]
    pub(crate) fn rightmost_tag(&self) -> Option<&str> {
        let compound = self.rest.last().map_or(&self.first, |(_, c)| c);
        compound.tag.as_deref()
    }

    /// Returns `true` if this selector matches `node_id` inside `doc`.
    #[must_use]
    pub fn matches(&self, doc: &Document, node_id: NodeId) -> bool {
        self.matches_opt_index(doc, node_id, None)
    }

    pub(crate) fn matches_indexed(
        &self,
        doc: &Document,
        node_id: NodeId,
        dom_index: &DomIndex,
    ) -> bool {
        self.matches_opt_index(doc, node_id, Some(dom_index))
    }

    fn matches_opt_index(
        &self,
        doc: &Document,
        node_id: NodeId,
        dom_index: Option<&DomIndex>,
    ) -> bool {
        let Some(el) = doc.element(node_id) else {
            return false;
        };

        if self.rest.is_empty() {
            return match dom_index {
                Some(idx) => self.first.matches_indexed(doc, node_id, el, idx),
                None => self.first.matches(doc, node_id, el),
            };
        }

        let last_idx = self.rest.len() - 1;
        let last_ok = match dom_index {
            Some(idx) => self.rest[last_idx].1.matches_indexed(doc, node_id, el, idx),
            None => self.rest[last_idx].1.matches(doc, node_id, el),
        };
        if !last_ok {
            return false;
        }
        self.matches_prefix(doc, node_id, last_idx, dom_index)
    }

    fn matches_prefix(
        &self,
        doc: &Document,
        node_id: NodeId,
        rest_idx: usize,
        dom_index: Option<&DomIndex>,
    ) -> bool {
        let (combinator, _) = &self.rest[rest_idx];
        let target_compound = if rest_idx == 0 {
            &self.first
        } else {
            &self.rest[rest_idx - 1].1
        };

        let check_candidate = |candidate: NodeId| -> bool {
            let Some(el) = doc.element(candidate) else {
                return false;
            };
            let ok = match dom_index {
                Some(idx) => target_compound.matches_indexed(doc, candidate, el, idx),
                None => target_compound.matches(doc, candidate, el),
            };
            if !ok {
                return false;
            }
            if rest_idx == 0 {
                true
            } else {
                self.matches_prefix(doc, candidate, rest_idx - 1, dom_index)
            }
        };

        let prev_sib = |id: NodeId| -> Option<NodeId> {
            dom_index.map_or_else(
                || prev_element_sibling(doc, id),
                |idx| idx.prev_elem_sibling[id.index()],
            )
        };

        match combinator {
            Combinator::Child => doc.get(node_id).parent.is_some_and(check_candidate),
            Combinator::Descendant => {
                let mut cursor = doc.get(node_id).parent;
                while let Some(ancestor) = cursor {
                    if check_candidate(ancestor) {
                        return true;
                    }
                    cursor = doc.get(ancestor).parent;
                }
                false
            }
            Combinator::NextSibling => prev_sib(node_id).is_some_and(check_candidate),
            Combinator::SubsequentSibling => {
                let mut cursor = prev_sib(node_id);
                while let Some(sib) = cursor {
                    if check_candidate(sib) {
                        return true;
                    }
                    cursor = prev_sib(sib);
                }
                false
            }
        }
    }
}

fn has_prev_elem_sibling(doc: &Document, node_id: NodeId, dom_index: Option<&DomIndex>) -> bool {
    dom_index.map_or_else(
        || prev_element_sibling(doc, node_id).is_some(),
        |idx| idx.prev_elem_sibling[node_id.index()].is_some(),
    )
}

fn has_next_elem_sibling(doc: &Document, node_id: NodeId, dom_index: Option<&DomIndex>) -> bool {
    dom_index.map_or_else(
        || next_element_sibling(doc, node_id).is_some(),
        |idx| idx.next_elem_sibling[node_id.index()].is_some(),
    )
}

fn prev_element_sibling(doc: &Document, node_id: NodeId) -> Option<NodeId> {
    let mut cursor = doc.get(node_id).prev_sibling;
    while let Some(id) = cursor {
        if doc.element(id).is_some() {
            return Some(id);
        }
        cursor = doc.get(id).prev_sibling;
    }
    None
}

fn next_element_sibling(doc: &Document, node_id: NodeId) -> Option<NodeId> {
    let mut cursor = doc.get(node_id).next_sibling;
    while let Some(id) = cursor {
        if doc.element(id).is_some() {
            return Some(id);
        }
        cursor = doc.get(id).next_sibling;
    }
    None
}

/// Returns the 1-based element index of `node_id` among its parent's element children.
fn element_child_index(doc: &Document, node_id: NodeId) -> i32 {
    let mut index = 1_i32;
    let mut cursor = doc.get(node_id).prev_sibling;
    while let Some(id) = cursor {
        if doc.element(id).is_some() {
            index = index.saturating_add(1);
        }
        cursor = doc.get(id).prev_sibling;
    }
    index
}

fn element_child_index_from_last(doc: &Document, node_id: NodeId) -> i32 {
    let mut index = 1_i32;
    let mut cursor = doc.get(node_id).next_sibling;
    while let Some(id) = cursor {
        if doc.element(id).is_some() {
            index = index.saturating_add(1);
        }
        cursor = doc.get(id).next_sibling;
    }
    index
}

fn element_type_index(doc: &Document, node_id: NodeId, tag: &str) -> i32 {
    let mut index = 1_i32;
    let mut cursor = doc.get(node_id).prev_sibling;
    while let Some(id) = cursor {
        if doc
            .element(id)
            .is_some_and(|el| el.tag.eq_ignore_ascii_case(tag))
        {
            index = index.saturating_add(1);
        }
        cursor = doc.get(id).prev_sibling;
    }
    index
}

fn element_type_index_from_last(doc: &Document, node_id: NodeId, tag: &str) -> i32 {
    let mut index = 1_i32;
    let mut cursor = doc.get(node_id).next_sibling;
    while let Some(id) = cursor {
        if doc
            .element(id)
            .is_some_and(|el| el.tag.eq_ignore_ascii_case(tag))
        {
            index = index.saturating_add(1);
        }
        cursor = doc.get(id).next_sibling;
    }
    index
}

fn matches_an_plus_b(a: i32, b: i32, index: i32) -> bool {
    let a64 = i64::from(a);
    let b64 = i64::from(b);
    let idx = i64::from(index);
    match a64.cmp(&0) {
        std::cmp::Ordering::Equal => idx == b64,
        std::cmp::Ordering::Greater => idx >= b64 && (idx - b64) % a64 == 0,
        std::cmp::Ordering::Less => idx <= b64 && (b64 - idx) % (-a64) == 0,
    }
}

/// Parses a comma-separated CSS selector list from a `cssparser::Parser`.
///
/// # Errors
/// Returns [`CssParseError`] if the selector list is empty or contains unsupported/malformed syntax.
pub fn parse_selector_list(input: &mut Parser<'_, '_>) -> Result<Vec<Selector>, CssParseError> {
    parse_selector_list_depth(input, 0)
}

fn parse_selector_list_depth(
    input: &mut Parser<'_, '_>,
    depth: usize,
) -> Result<Vec<Selector>, CssParseError> {
    if depth >= MAX_SELECTOR_DEPTH {
        return Err(CssParseError);
    }
    let mut selectors = Vec::new();
    loop {
        let selector = parse_complex_selector(input, depth)?;
        selectors.push(selector);

        input.skip_whitespace();
        if input.is_exhausted() {
            break;
        }
        if input.expect_comma().is_err() {
            return Err(CssParseError);
        }
    }

    if selectors.is_empty() {
        return Err(CssParseError);
    }
    Ok(selectors)
}

/// Parses a forgiving selector list for `:is()` and `:where()`, skipping invalid
/// or pseudo-element-bearing entries while rejecting nesting beyond `MAX_SELECTOR_DEPTH`.
fn parse_forgiving_selector_list(
    input: &mut Parser<'_, '_>,
    depth: usize,
) -> Result<Vec<Selector>, CssParseError> {
    if depth >= MAX_SELECTOR_DEPTH {
        return Err(CssParseError);
    }
    let mut valid = Vec::new();
    loop {
        input.skip_whitespace();
        if input.is_exhausted() {
            break;
        }
        let start = input.position();
        // Scan up to the next top-level comma (respecting nested blocks via `cssparser`).
        while let Ok(token) = input.next() {
            if matches!(token, Token::Comma) {
                break;
            }
        }
        let raw_end = input.position();
        let slice = input.slice(start..raw_end);
        let trimmed = slice.trim_end_matches(',').trim();
        if !trimmed.is_empty() {
            let mut item_input = cssparser::ParserInput::new(trimmed);
            let mut item_parser = Parser::new(&mut item_input);
            if let Ok(sel) = parse_complex_selector(&mut item_parser, depth) {
                item_parser.skip_whitespace();
                if item_parser.is_exhausted() && sel.pseudo_element.is_none() {
                    valid.push(sel);
                }
            }
        }
    }
    Ok(valid)
}

fn parse_complex_selector(
    input: &mut Parser<'_, '_>,
    depth: usize,
) -> Result<Selector, CssParseError> {
    if depth >= MAX_SELECTOR_DEPTH {
        return Err(CssParseError);
    }
    input.skip_whitespace();
    let (first, mut trailing_pseudo) = parse_compound_selector(input, depth)?;
    let mut rest = Vec::new();

    loop {
        let mut saw_whitespace = false;
        loop {
            let state = input.state();
            match input.next_including_whitespace() {
                Ok(Token::WhiteSpace(_)) => saw_whitespace = true,
                Ok(_) => {
                    input.reset(&state);
                    break;
                }
                Err(_) => return Ok(Selector::with_pseudo_element(first, rest, trailing_pseudo)),
            }
        }

        let state = input.state();
        let combinator = match input.next_including_whitespace() {
            Ok(Token::Comma) => {
                input.reset(&state);
                return Ok(Selector::with_pseudo_element(first, rest, trailing_pseudo));
            }
            Ok(Token::Delim('>')) => {
                input.skip_whitespace();
                Combinator::Child
            }
            Ok(Token::Delim('+')) => {
                input.skip_whitespace();
                Combinator::NextSibling
            }
            Ok(Token::Delim('~')) => {
                input.skip_whitespace();
                Combinator::SubsequentSibling
            }
            Ok(_) if saw_whitespace => {
                input.reset(&state);
                Combinator::Descendant
            }
            _ => return Err(CssParseError),
        };

        // A pseudo-element is only valid at the very end of a complex selector.
        if trailing_pseudo.is_some() {
            return Err(CssParseError);
        }

        let (next_compound, next_pseudo) = parse_compound_selector(input, depth)?;
        trailing_pseudo = next_pseudo;
        rest.push((combinator, next_compound));
    }
}

fn parse_pseudo_element_name(name: &str) -> Option<PseudoElement> {
    if name.eq_ignore_ascii_case("before") {
        Some(PseudoElement::Before)
    } else if name.eq_ignore_ascii_case("after") {
        Some(PseudoElement::After)
    } else if name.eq_ignore_ascii_case("footnote-call") {
        Some(PseudoElement::FootnoteCall)
    } else if name.eq_ignore_ascii_case("footnote-marker") {
        Some(PseudoElement::FootnoteMarker)
    } else if name.eq_ignore_ascii_case("first-letter") {
        Some(PseudoElement::FirstLetter)
    } else if name.eq_ignore_ascii_case("first-line") {
        Some(PseudoElement::FirstLine)
    } else {
        None
    }
}

fn parse_simple_pseudo_class(name: &str) -> Option<PseudoClass> {
    if name.eq_ignore_ascii_case("root") {
        Some(PseudoClass::Root)
    } else if name.eq_ignore_ascii_case("first-child") {
        Some(PseudoClass::FirstChild)
    } else if name.eq_ignore_ascii_case("last-child") {
        Some(PseudoClass::LastChild)
    } else if name.eq_ignore_ascii_case("only-child") {
        Some(PseudoClass::OnlyChild)
    } else if name.eq_ignore_ascii_case("first-of-type") {
        Some(PseudoClass::FirstOfType)
    } else if name.eq_ignore_ascii_case("last-of-type") {
        Some(PseudoClass::LastOfType)
    } else if name.eq_ignore_ascii_case("only-of-type") {
        Some(PseudoClass::OnlyOfType)
    } else if name.eq_ignore_ascii_case("empty") {
        Some(PseudoClass::Empty)
    } else {
        None
    }
}

#[allow(clippy::too_many_lines)]
fn parse_compound_selector(
    input: &mut Parser<'_, '_>,
    depth: usize,
) -> Result<(CompoundSelector, Option<PseudoElement>), CssParseError> {
    let mut compound = CompoundSelector::default();
    let mut saw_universal = false;
    let mut pseudo_element: Option<PseudoElement> = None;

    loop {
        let state = input.state();
        let Ok(token) = input.next_including_whitespace() else {
            break;
        };

        if pseudo_element.is_some() {
            match token {
                Token::WhiteSpace(_) | Token::Comma => {
                    input.reset(&state);
                    break;
                }
                _ => return Err(CssParseError),
            }
        }

        match token {
            Token::WhiteSpace(_) | Token::Comma | Token::Delim('>' | '+' | '~') => {
                input.reset(&state);
                break;
            }
            Token::Delim('*') => {
                if saw_universal || compound.tag.is_some() {
                    return Err(CssParseError);
                }
                saw_universal = true;
            }
            Token::Ident(tag) => {
                if saw_universal || compound.tag.is_some() {
                    return Err(CssParseError);
                }
                compound.tag = Some(tag.to_ascii_lowercase());
            }
            Token::IDHash(id) => {
                compound.id = Some(id.to_string());
            }
            Token::Delim('.') => {
                let Ok(Token::Ident(class_name)) = input.next_including_whitespace() else {
                    return Err(CssParseError);
                };
                compound.classes.push(class_name.to_string());
            }
            Token::SquareBracketBlock => {
                let attr = input
                    .parse_nested_block(|nested| {
                        nested.skip_whitespace();
                        let name = nested.expect_ident()?.to_ascii_lowercase();
                        nested.skip_whitespace();
                        if nested.is_exhausted() {
                            return Ok(AttrSelector { name, value: None });
                        }
                        nested.expect_delim('=')?;
                        nested.skip_whitespace();
                        let value = match nested.next()? {
                            Token::QuotedString(s) | Token::Ident(s) => s.to_string(),
                            _ => return Err(nested.new_custom_error(())),
                        };
                        nested.skip_whitespace();
                        if !nested.is_exhausted() {
                            return Err(nested.new_custom_error(()));
                        }
                        Ok(AttrSelector {
                            name,
                            value: Some(value),
                        })
                    })
                    .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?;
                compound.attrs.push(attr);
            }
            Token::Colon => match input.next_including_whitespace() {
                Ok(Token::Colon) => match input.next_including_whitespace() {
                    Ok(Token::Ident(pe)) => {
                        pseudo_element = Some(parse_pseudo_element_name(pe).ok_or(CssParseError)?);
                    }
                    _ => return Err(CssParseError),
                },
                Ok(Token::Ident(pseudo)) => {
                    if let Some(pc) = parse_simple_pseudo_class(pseudo) {
                        compound.pseudos.push(pc);
                    } else if let Some(pe) = parse_pseudo_element_name(pseudo) {
                        pseudo_element = Some(pe);
                    } else {
                        return Err(CssParseError);
                    }
                }
                Ok(Token::Function(func)) => {
                    let fname = func.to_ascii_lowercase();
                    match fname.as_str() {
                        "nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type" => {
                            let (a, b) = input
                                .parse_nested_block(|nested| {
                                    let res = parse_nth(nested)?;
                                    nested.skip_whitespace();
                                    if !nested.is_exhausted() {
                                        return Err(nested.new_custom_error(()));
                                    }
                                    Ok(res)
                                })
                                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?;
                            let pc = match fname.as_str() {
                                "nth-child" => PseudoClass::NthChild(a, b),
                                "nth-last-child" => PseudoClass::NthLastChild(a, b),
                                "nth-of-type" => PseudoClass::NthOfType(a, b),
                                "nth-last-of-type" => PseudoClass::NthLastOfType(a, b),
                                _ => unreachable!(),
                            };
                            compound.pseudos.push(pc);
                        }
                        "not" => {
                            let list = input
                                .parse_nested_block(|nested| {
                                    let sels = parse_selector_list_depth(nested, depth + 1)
                                        .map_err(|_| nested.new_custom_error(()))?;
                                    if sels.iter().any(|s| s.pseudo_element.is_some()) {
                                        return Err(nested.new_custom_error(()));
                                    }
                                    Ok(sels)
                                })
                                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?;
                            compound.pseudos.push(PseudoClass::Not(list));
                        }
                        "is" | "where" => {
                            let list = input
                                .parse_nested_block(|nested| {
                                    parse_forgiving_selector_list(nested, depth + 1)
                                        .map_err(|_| nested.new_custom_error(()))
                                })
                                .map_err(|_: cssparser::ParseError<'_, ()>| CssParseError)?;
                            let pc = if fname == "is" {
                                PseudoClass::Is(list)
                            } else {
                                PseudoClass::Where(list)
                            };
                            compound.pseudos.push(pc);
                        }
                        _ => return Err(CssParseError),
                    }
                }
                _ => return Err(CssParseError),
            },
            _ => return Err(CssParseError),
        }
    }

    if compound.is_empty(saw_universal) && pseudo_element.is_none() {
        return Err(CssParseError);
    }
    Ok((compound, pseudo_element))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cssparser::ParserInput;

    fn parse(css: &str) -> Vec<Selector> {
        let mut input = ParserInput::new(css);
        let mut parser = Parser::new(&mut input);
        parse_selector_list(&mut parser).unwrap()
    }

    #[test]
    fn parses_specificity_and_combinators() {
        let list = parse("div, .card, #hero, .totals .grand > td.num");
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].specificity, Specificity(0, 0, 1));
        assert_eq!(list[1].specificity, Specificity(0, 1, 0));
        assert_eq!(list[2].specificity, Specificity(1, 0, 0));
        assert_eq!(list[3].specificity, Specificity(0, 3, 1));
        assert_eq!(list[3].rest.len(), 2);
        assert_eq!(list[3].rest[0].0, Combinator::Descendant);
        assert_eq!(list[3].rest[1].0, Combinator::Child);
    }

    #[test]
    fn matches_against_arena_dom() {
        let doc = Document::parse_html(
            r#"<table class="totals"><tr class="grand"><td id="total" class="num" data-kind="sum">$100</td><td>USD</td></tr></table>"#,
        )
        .unwrap();
        let tds: Vec<NodeId> = doc
            .descendants(doc.root())
            .filter(|&id| doc.element(id).is_some_and(|el| el.tag == "td"))
            .collect();
        assert_eq!(tds.len(), 2);

        assert!(parse("td.num")[0].matches(&doc, tds[0]));
        assert!(parse("#total")[0].matches(&doc, tds[0]));
        assert!(parse(".totals td")[0].matches(&doc, tds[0]));
        assert!(parse(".grand > td.num")[0].matches(&doc, tds[0]));
        assert!(parse("td[data-kind=\"sum\"]")[0].matches(&doc, tds[0]));
        assert!(parse("td:first-child")[0].matches(&doc, tds[0]));
        assert!(!parse("td:last-child")[0].matches(&doc, tds[0]));
        assert!(parse("td.num + td")[0].matches(&doc, tds[1]));
        assert!(parse("td:last-child")[0].matches(&doc, tds[1]));
        assert!(!parse(".other td")[0].matches(&doc, tds[0]));
    }

    #[test]
    fn matches_nth_child_selectors() {
        let doc = Document::parse_html(
            "<table><tbody><tr><td>1</td></tr><tr><td>2</td></tr><tr><td>3</td></tr><tr><td>4</td></tr></tbody></table>",
        )
        .unwrap();
        let trs: Vec<NodeId> = doc
            .descendants(doc.root())
            .filter(|&id| doc.element(id).is_some_and(|el| el.tag == "tr"))
            .collect();
        assert_eq!(trs.len(), 4);

        let even = &parse("tbody tr:nth-child(even)")[0];
        let odd = &parse("tr:nth-child(odd)")[0];
        let third = &parse("tr:nth-child(3)")[0];
        let first_two = &parse("tr:nth-child(-n+2)")[0];

        assert!(!even.matches(&doc, trs[0]));
        assert!(even.matches(&doc, trs[1]));
        assert!(!even.matches(&doc, trs[2]));
        assert!(even.matches(&doc, trs[3]));

        assert!(odd.matches(&doc, trs[0]));
        assert!(!odd.matches(&doc, trs[1]));
        assert!(odd.matches(&doc, trs[2]));

        assert!(!third.matches(&doc, trs[1]));
        assert!(third.matches(&doc, trs[2]));
        assert!(!third.matches(&doc, trs[3]));

        assert!(first_two.matches(&doc, trs[0]));
        assert!(first_two.matches(&doc, trs[1]));
        assert!(!first_two.matches(&doc, trs[2]));
    }

    #[test]
    fn modern_functional_pseudo_class_specificity_and_nesting() {
        assert_eq!(
            parse(":where(#hero, .card, div)")[0].specificity,
            Specificity(0, 0, 0)
        );
        assert_eq!(
            parse(":is(div, .card, #hero)")[0].specificity,
            Specificity(1, 0, 0)
        );
        assert_eq!(parse(":not(.a, #b)")[0].specificity, Specificity(1, 0, 0));
        assert_eq!(
            parse("p:is(:where(#hero), .lead)")[0].specificity,
            Specificity(0, 1, 1)
        );
        assert_eq!(
            parse(":is(.a, :not(#b, .c))")[0].specificity,
            Specificity(1, 0, 0)
        );
        // Forgiving list inside :is() and :where() drops invalid entries.
        let forgiving = parse(":is(:unknown-pseudo, .card)")[0].clone();
        assert_eq!(forgiving.specificity, Specificity(0, 1, 0));
        // Unforgiving :not() rejects invalid pseudo-classes and pseudo-elements.
        let mut bad_not = ParserInput::new(":not(:unknown-pseudo)");
        assert!(parse_selector_list(&mut Parser::new(&mut bad_not)).is_err());
        let mut pe_not = ParserInput::new(":not(::before)");
        assert!(parse_selector_list(&mut Parser::new(&mut pe_not)).is_err());
        // ::first-letter and ::first-line (single- and double-colon syntax).
        assert_eq!(
            parse("p::first-letter")[0].pseudo_element,
            Some(PseudoElement::FirstLetter)
        );
        assert_eq!(
            parse("p:first-line")[0].pseudo_element,
            Some(PseudoElement::FirstLine)
        );
        assert_eq!(
            parse("p::first-letter")[0].specificity,
            Specificity(0, 0, 2)
        );
    }

    #[test]
    fn matches_structural_and_functional_pseudo_classes_indexed_and_unindexed() {
        let html = r#"
            <html><body>
              <div id="wrap">
                <h2 class="title">H</h2>
                <p class="first">One</p>
                <span>S</span>
                <p class="second">Two</p>
                <p class="third"></p>
              </div>
              <div id="solo"><em id="only">Solo</em></div>
              <div id="cmt"><!-- comment --></div>
              <div id="ws">   </div>
            </body></html>
        "#;
        let doc = Document::parse_html(html).unwrap();
        let idx = DomIndex::build(&doc);

        let by_id = |id: &str| {
            doc.descendants(doc.root())
                .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
                .unwrap()
        };
        let wrap = by_id("wrap");
        let ps: Vec<NodeId> = doc
            .children(wrap)
            .filter(|&n| doc.element(n).is_some_and(|e| e.tag == "p"))
            .collect();
        let span = doc
            .children(wrap)
            .find(|&n| doc.element(n).is_some_and(|e| e.tag == "span"))
            .unwrap();
        let html_el = doc
            .children(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.tag == "html"))
            .unwrap();

        let check = |sel_str: &str, node: NodeId, expected: bool| {
            let sel = &parse(sel_str)[0];
            assert_eq!(
                sel.matches(&doc, node),
                expected,
                "unindexed {sel_str} mismatch"
            );
            assert_eq!(
                sel.matches_indexed(&doc, node, &idx),
                expected,
                "indexed {sel_str} mismatch"
            );
        };

        check(":root", html_el, true);
        check(":root", wrap, false);
        check("p:first-of-type", ps[0], true);
        check("p:first-of-type", ps[1], false);
        check("p:last-of-type", ps[2], true);
        check("p:last-of-type", ps[1], false);
        check("p:nth-of-type(2)", ps[1], true);
        check("p:nth-last-of-type(2)", ps[1], true);
        check("p:nth-last-child(1)", ps[2], true);
        check("p:nth-last-child(2)", ps[1], true);
        check("span:only-of-type", span, true);
        check("p:only-of-type", ps[0], false);
        check("em:only-child", by_id("only"), true);
        check("p:only-child", ps[0], false);
        check(":empty", ps[2], true);
        check(":empty", ps[0], false);
        check(":empty", by_id("cmt"), true);
        check(":empty", by_id("ws"), false);
        check(":is(span, p.second)", span, true);
        check(":is(span, p.second)", ps[1], true);
        check(":is(span, p.second)", ps[0], false);
        check(":where(#wrap > p):not(.first, .third)", ps[1], true);
        check(":where(#wrap > p):not(.first, .third)", ps[0], false);
        check(":is(:unknown, p.first)", ps[0], true);
    }

    #[test]
    fn matches_an_plus_b_handles_extreme_i32_without_overflow() {
        assert!(!matches_an_plus_b(i32::MIN, 0, 1));
        assert!(!matches_an_plus_b(2, i32::MIN, 1));
        assert!(matches_an_plus_b(i32::MIN, 1, 1));
        assert!(!matches_an_plus_b(1, i32::MAX, 1));
    }
}
