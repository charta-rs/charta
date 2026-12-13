//! CSS selector AST, `cssparser`-based parser, specificity, and DOM matching.

use charta_dom::{Document, ElementData, NodeId};
use cssparser::{Parser, Token};

use crate::CssParseError;

/// CSS selector specificity `(id_count, class_and_attr_count, tag_count)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Specificity(pub u16, pub u16, pub u16);

impl Specificity {
    /// Specificity of an inline `style="..."` attribute (higher than any selector).
    pub const INLINE: Self = Self(u16::MAX, u16::MAX, u16::MAX);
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

/// Supported structural pseudo-classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PseudoClass {
    Root,
    FirstChild,
    LastChild,
}

/// Simple attribute selector (`[attr]` or `[attr="value"]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttrSelector {
    pub name: String,
    pub value: Option<String>,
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
        let ids = u16::from(self.id.is_some());
        let classes = (self.classes.len() + self.attrs.len() + self.pseudos.len())
            .try_into()
            .unwrap_or(u16::MAX);
        let tags = u16::from(self.tag.is_some());
        Specificity(ids, classes, tags)
    }

    #[must_use]
    pub fn matches(&self, doc: &Document, node_id: NodeId, el: &ElementData) -> bool {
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
                    if prev_element_sibling(doc, node_id).is_some() {
                        return false;
                    }
                }
                PseudoClass::LastChild => {
                    if next_element_sibling(doc, node_id).is_some() {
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
/// Stored left-to-right: `first` followed by zero or more `(combinator, compound)` pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    pub first: CompoundSelector,
    pub rest: Vec<(Combinator, CompoundSelector)>,
    pub specificity: Specificity,
}

impl Selector {
    #[must_use]
    pub fn new(first: CompoundSelector, rest: Vec<(Combinator, CompoundSelector)>) -> Self {
        let mut spec = first.specificity();
        for (_, compound) in &rest {
            let s = compound.specificity();
            spec.0 = spec.0.saturating_add(s.0);
            spec.1 = spec.1.saturating_add(s.1);
            spec.2 = spec.2.saturating_add(s.2);
        }
        Self {
            first,
            rest,
            specificity: spec,
        }
    }

    /// Returns `true` if this selector matches `node_id` inside `doc`.
    #[must_use]
    pub fn matches(&self, doc: &Document, node_id: NodeId) -> bool {
        let Some(el) = doc.element(node_id) else {
            return false;
        };

        if self.rest.is_empty() {
            return self.first.matches(doc, node_id, el);
        }

        let last_idx = self.rest.len() - 1;
        if !self.rest[last_idx].1.matches(doc, node_id, el) {
            return false;
        }
        self.matches_prefix(doc, node_id, last_idx)
    }

    fn matches_prefix(&self, doc: &Document, node_id: NodeId, rest_idx: usize) -> bool {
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
            if !target_compound.matches(doc, candidate, el) {
                return false;
            }
            if rest_idx == 0 {
                true
            } else {
                self.matches_prefix(doc, candidate, rest_idx - 1)
            }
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
            Combinator::NextSibling => prev_element_sibling(doc, node_id).is_some_and(check_candidate),
            Combinator::SubsequentSibling => {
                let mut cursor = prev_element_sibling(doc, node_id);
                while let Some(sib) = cursor {
                    if check_candidate(sib) {
                        return true;
                    }
                    cursor = prev_element_sibling(doc, sib);
                }
                false
            }
        }
    }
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

/// Parses a comma-separated CSS selector list from a `cssparser::Parser`.
///
/// # Errors
/// Returns [`CssParseError`] if the selector list is empty or contains unsupported/malformed syntax.
pub fn parse_selector_list(input: &mut Parser<'_, '_>) -> Result<Vec<Selector>, CssParseError> {
    let mut selectors = Vec::new();
    loop {
        let selector = parse_complex_selector(input)?;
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

fn parse_complex_selector(input: &mut Parser<'_, '_>) -> Result<Selector, CssParseError> {
    input.skip_whitespace();
    let first = parse_compound_selector(input)?;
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
                Err(_) => return Ok(Selector::new(first, rest)),
            }
        }

        let state = input.state();
        let combinator = match input.next_including_whitespace() {
            Ok(Token::Comma) => {
                input.reset(&state);
                return Ok(Selector::new(first, rest));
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

        let next_compound = parse_compound_selector(input)?;
        rest.push((combinator, next_compound));
    }
}

fn parse_compound_selector(input: &mut Parser<'_, '_>) -> Result<CompoundSelector, CssParseError> {
    let mut compound = CompoundSelector::default();
    let mut saw_universal = false;

    loop {
        let state = input.state();
        let Ok(token) = input.next_including_whitespace() else {
            break;
        };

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
            Token::Colon => {
                let Ok(Token::Ident(pseudo)) = input.next_including_whitespace() else {
                    return Err(CssParseError);
                };
                if pseudo.eq_ignore_ascii_case("root") {
                    compound.pseudos.push(PseudoClass::Root);
                } else if pseudo.eq_ignore_ascii_case("first-child") {
                    compound.pseudos.push(PseudoClass::FirstChild);
                } else if pseudo.eq_ignore_ascii_case("last-child") {
                    compound.pseudos.push(PseudoClass::LastChild);
                } else {
                    return Err(CssParseError);
                }
            }
            _ => return Err(CssParseError),
        }
    }

    if compound.is_empty(saw_universal) {
        return Err(CssParseError);
    }
    Ok(compound)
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
}
