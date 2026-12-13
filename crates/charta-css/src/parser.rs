//! `cssparser`-based stylesheet, `@page`, `@media`, and inline declaration parser.

use cssparser::{
    AtRuleParser, BasicParseErrorKind, CowRcStr, DeclarationParser, ParseError, Parser,
    ParserInput, ParserState, QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser,
    StyleSheetParser, Token, parse_important,
};

use crate::selector::{Selector, parse_selector_list};
use crate::values::{
    BorderRadiusLengths, BorderShorthand, BoxLengths, ColorValue, FlexShorthand, FontSizeValue,
    GapLengths, Length, LineHeightValue, MarginBoxLengths, MarginLength, RawGridTrackEntry,
    RawGridTrackSize, SizeLength, parse_align_content, parse_align_items, parse_align_self,
    parse_aspect_ratio, parse_border_collapse, parse_border_radius, parse_border_shorthand,
    parse_border_spacing, parse_border_style, parse_border_width, parse_box_shorthand,
    parse_box_sizing, parse_break_rule, parse_caption_side, parse_color, parse_display,
    parse_flex_direction, parse_flex_flow, parse_flex_shorthand, parse_flex_wrap,
    parse_font_family, parse_font_size, parse_font_style, parse_font_weight, parse_gap,
    parse_gap_single, parse_grid_auto_flow, parse_grid_auto_tracks, parse_grid_line_placement,
    parse_grid_line_shorthand, parse_grid_template_tracks, parse_i32, parse_justify_content,
    parse_justify_items, parse_justify_self, parse_length, parse_letter_spacing,
    parse_line_height, parse_margin_box_shorthand, parse_margin_length, parse_non_negative_f32,
    parse_object_fit, parse_page_size, parse_positive_u16, parse_size_length,
    parse_size_length_or_none, parse_table_layout, parse_text_align, parse_text_transform,
    parse_vertical_align,
};
use crate::{
    AlignContent, AlignItems, AlignSelf, BorderCollapse, BorderStyle, BoxSizing, BreakRule,
    CaptionSide, Display, FlexDirection, FlexWrap, FontStyle, GridAutoFlow, GridLinePlacement,
    JustifyContent, JustifyItems, JustifySelf, ObjectFit, PageSize, TableLayout, TextAlign,
    TextTransform, VerticalAlign,
};

/// A parsed CSS stylesheet containing style rules and `@page` rules in source order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stylesheet {
    pub rules: Vec<StyleRule>,
    pub page_rules: Vec<PageRule>,
}

/// A qualified CSS style rule (`selector, ... { declarations }`).
#[derive(Debug, Clone, PartialEq)]
pub struct StyleRule {
    pub selectors: Vec<Selector>,
    pub declarations: Vec<Declaration>,
}

/// Optional `@page` pseudo-class selector (`:first`, `:left`, `:right`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PagePseudo {
    First,
    Left,
    Right,
}

/// A parsed `@page` rule.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageRule {
    pub pseudo: Option<PagePseudo>,
    pub size: Option<PageSize>,
    pub margin_top: Option<Length>,
    pub margin_right: Option<Length>,
    pub margin_bottom: Option<Length>,
    pub margin_left: Option<Length>,
}

/// A parsed CSS property declaration with its `!important` flag.
#[derive(Debug, Clone, PartialEq)]
pub struct Declaration {
    pub property: Property,
    pub important: bool,
}

/// Supported CSS properties.
#[derive(Debug, Clone, PartialEq)]
pub enum Property {
    Display(Display),
    BoxSizing(BoxSizing),
    Width(SizeLength),
    Height(SizeLength),
    MinWidth(SizeLength),
    MaxWidth(SizeLength),
    MinHeight(SizeLength),
    MaxHeight(SizeLength),
    AspectRatio(Option<f32>),
    Color(ColorValue),
    BackgroundColor(ColorValue),
    FontFamily(Vec<String>),
    FontSize(FontSizeValue),
    FontWeight(u16),
    FontStyle(FontStyle),
    LineHeight(LineHeightValue),
    LetterSpacing(Length),
    TextAlign(TextAlign),
    TextTransform(TextTransform),
    VerticalAlign(VerticalAlign),
    Margin(MarginBoxLengths),
    MarginTop(MarginLength),
    MarginRight(MarginLength),
    MarginBottom(MarginLength),
    MarginLeft(MarginLength),
    Padding(BoxLengths),
    PaddingTop(Length),
    PaddingRight(Length),
    PaddingBottom(Length),
    PaddingLeft(Length),
    Border(BorderShorthand),
    BorderTop(BorderShorthand),
    BorderRight(BorderShorthand),
    BorderBottom(BorderShorthand),
    BorderLeft(BorderShorthand),
    BorderWidth(BoxLengths),
    BorderTopWidth(Length),
    BorderRightWidth(Length),
    BorderBottomWidth(Length),
    BorderLeftWidth(Length),
    BorderStyle(BorderStyle),
    BorderTopStyle(BorderStyle),
    BorderRightStyle(BorderStyle),
    BorderBottomStyle(BorderStyle),
    BorderLeftStyle(BorderStyle),
    BorderColor(ColorValue),
    BorderTopColor(ColorValue),
    BorderRightColor(ColorValue),
    BorderBottomColor(ColorValue),
    BorderLeftColor(ColorValue),
    BorderRadius(BorderRadiusLengths),
    BorderTopLeftRadius(Length),
    BorderTopRightRadius(Length),
    BorderBottomRightRadius(Length),
    BorderBottomLeftRadius(Length),
    BorderCollapse(BorderCollapse),
    BorderSpacing(Length, Length),
    TableLayout(TableLayout),
    CaptionSide(CaptionSide),
    FlexDirection(FlexDirection),
    FlexWrap(FlexWrap),
    FlexFlow(Option<FlexDirection>, Option<FlexWrap>),
    FlexGrow(f32),
    FlexShrink(f32),
    FlexBasis(SizeLength),
    Flex(FlexShorthand),
    JustifyContent(JustifyContent),
    AlignItems(AlignItems),
    AlignSelf(AlignSelf),
    AlignContent(AlignContent),
    JustifyItems(JustifyItems),
    JustifySelf(JustifySelf),
    Gap(GapLengths),
    RowGap(Length),
    ColumnGap(Length),
    Order(i32),
    GridTemplateColumns(Vec<RawGridTrackEntry>),
    GridTemplateRows(Vec<RawGridTrackEntry>),
    GridAutoColumns(Vec<RawGridTrackSize>),
    GridAutoRows(Vec<RawGridTrackSize>),
    GridAutoFlow(GridAutoFlow),
    GridColumn(GridLinePlacement, GridLinePlacement),
    GridColumnStart(GridLinePlacement),
    GridColumnEnd(GridLinePlacement),
    GridRow(GridLinePlacement, GridLinePlacement),
    GridRowStart(GridLinePlacement),
    GridRowEnd(GridLinePlacement),
    ObjectFit(ObjectFit),
    BreakBefore(BreakRule),
    BreakAfter(BreakRule),
    BreakInside(BreakRule),
    Orphans(u16),
    Widows(u16),
}

/// Parses a CSS stylesheet string into a [`Stylesheet`], tolerating unknown rules/properties
/// per CSS Syntax Module Level 3 error recovery.
#[must_use]
pub fn parse_stylesheet(css: &str) -> Stylesheet {
    let mut sheet = Stylesheet::default();
    parse_stylesheet_into(css, &mut sheet);
    sheet
}

/// Appends parsed rules from `css` into an existing [`Stylesheet`].
pub fn parse_stylesheet_into(css: &str, sheet: &mut Stylesheet) {
    let mut input = ParserInput::new(css);
    let mut parser = Parser::new(&mut input);
    parse_top_level_rules(&mut parser, sheet);
}

/// Parses an HTML inline `style="..."` attribute into a list of [`Declaration`]s.
#[must_use]
pub fn parse_inline_declarations(style_attr: &str) -> Vec<Declaration> {
    let mut input = ParserInput::new(style_attr);
    let mut parser = Parser::new(&mut input);
    parse_declaration_block(&mut parser)
}

fn parse_top_level_rules(parser: &mut Parser<'_, '_>, sheet: &mut Stylesheet) {
    let mut rule_parser = TopLevelRuleParser;
    let iter = StyleSheetParser::new(parser, &mut rule_parser);
    for parsed in iter.flatten() {
        match parsed {
            TopLevelRule::Style(rule) => sheet.rules.push(rule),
            TopLevelRule::Page(page) => sheet.page_rules.push(page),
            TopLevelRule::Media(nested) => {
                sheet.rules.extend(nested.rules);
                sheet.page_rules.extend(nested.page_rules);
            }
        }
    }
}

enum TopLevelRule {
    Style(StyleRule),
    Page(PageRule),
    Media(Stylesheet),
}

enum AtRulePrelude {
    Page(Option<PagePseudo>),
    Media { matches_print: bool },
}

struct TopLevelRuleParser;

impl<'i> QualifiedRuleParser<'i> for TopLevelRuleParser {
    type Prelude = Vec<Selector>;
    type QualifiedRule = TopLevelRule;
    type Error = ();

    fn parse_prelude<'t>(
        &mut self,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        parse_selector_list(input).map_err(|_| input.new_custom_error(()))
    }

    fn parse_block<'t>(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::QualifiedRule, ParseError<'i, Self::Error>> {
        let declarations = parse_declaration_block(input);
        Ok(TopLevelRule::Style(StyleRule {
            selectors: prelude,
            declarations,
        }))
    }
}

impl<'i> AtRuleParser<'i> for TopLevelRuleParser {
    type Prelude = AtRulePrelude;
    type AtRule = TopLevelRule;
    type Error = ();

    fn parse_prelude<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        if name.eq_ignore_ascii_case("page") {
            let pseudo = parse_page_prelude(input).map_err(|()| input.new_custom_error(()))?;
            Ok(AtRulePrelude::Page(pseudo))
        } else if name.eq_ignore_ascii_case("media") {
            let matches_print = parse_media_matches_print(input);
            Ok(AtRulePrelude::Media { matches_print })
        } else {
            Err(input.new_error(BasicParseErrorKind::AtRuleInvalid(name)))
        }
    }

    fn parse_block<'t>(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::AtRule, ParseError<'i, Self::Error>> {
        match prelude {
            AtRulePrelude::Page(pseudo) => {
                let mut page_rule = PageRule {
                    pseudo,
                    ..PageRule::default()
                };
                let mut decl_parser = PageBodyParser;
                let iter = RuleBodyParser::new(input, &mut decl_parser);
                for item in iter.flatten() {
                    match item {
                        PageDescriptor::Size(size) => page_rule.size = Some(size),
                        PageDescriptor::Margin(box_len) => {
                            page_rule.margin_top = Some(box_len.top);
                            page_rule.margin_right = Some(box_len.right);
                            page_rule.margin_bottom = Some(box_len.bottom);
                            page_rule.margin_left = Some(box_len.left);
                        }
                        PageDescriptor::MarginTop(v) => page_rule.margin_top = Some(v),
                        PageDescriptor::MarginRight(v) => page_rule.margin_right = Some(v),
                        PageDescriptor::MarginBottom(v) => page_rule.margin_bottom = Some(v),
                        PageDescriptor::MarginLeft(v) => page_rule.margin_left = Some(v),
                        PageDescriptor::IgnoredMarginBox => {}
                    }
                }
                Ok(TopLevelRule::Page(page_rule))
            }
            AtRulePrelude::Media { matches_print } => {
                let mut nested = Stylesheet::default();
                if matches_print {
                    parse_top_level_rules(input, &mut nested);
                }
                Ok(TopLevelRule::Media(nested))
            }
        }
    }
}

fn parse_page_prelude(input: &mut Parser<'_, '_>) -> Result<Option<PagePseudo>, ()> {
    input.skip_whitespace();
    if input.is_exhausted() {
        return Ok(None);
    }
    input.expect_colon().map_err(|_| ())?;
    let ident = input.expect_ident().map_err(|_| ())?;
    let pseudo = if ident.eq_ignore_ascii_case("first") {
        PagePseudo::First
    } else if ident.eq_ignore_ascii_case("left") {
        PagePseudo::Left
    } else if ident.eq_ignore_ascii_case("right") {
        PagePseudo::Right
    } else {
        return Err(());
    };
    input.skip_whitespace();
    if !input.is_exhausted() {
        return Err(());
    }
    Ok(Some(pseudo))
}

fn parse_media_matches_print(input: &mut Parser<'_, '_>) -> bool {
    let mut saw_print_or_all = false;
    let mut saw_any = false;
    let mut negated = false;

    while let Ok(token) = input.next() {
        match token {
            Token::Ident(ident) => {
                saw_any = true;
                if ident.eq_ignore_ascii_case("not") {
                    negated = true;
                } else if ident.eq_ignore_ascii_case("print") || ident.eq_ignore_ascii_case("all") {
                    if !negated {
                        saw_print_or_all = true;
                    }
                } else if ident.eq_ignore_ascii_case("screen") && negated {
                    saw_print_or_all = true;
                }
            }
            Token::Comma => {
                negated = false;
            }
            _ => {}
        }
    }

    !saw_any || saw_print_or_all
}

enum PageDescriptor {
    Size(PageSize),
    Margin(BoxLengths),
    MarginTop(Length),
    MarginRight(Length),
    MarginBottom(Length),
    MarginLeft(Length),
    IgnoredMarginBox,
}

struct PageBodyParser;

impl<'i> DeclarationParser<'i> for PageBodyParser {
    type Declaration = PageDescriptor;
    type Error = ();

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
        _declaration_start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<'i, Self::Error>> {
        let desc = if name.eq_ignore_ascii_case("size") {
            PageDescriptor::Size(parse_page_size(input).map_err(|_| input.new_custom_error(()))?)
        } else if name.eq_ignore_ascii_case("margin") {
            PageDescriptor::Margin(
                parse_box_shorthand(input, false).map_err(|_| input.new_custom_error(()))?,
            )
        } else if name.eq_ignore_ascii_case("margin-top") {
            PageDescriptor::MarginTop(parse_length(input).map_err(|_| input.new_custom_error(()))?)
        } else if name.eq_ignore_ascii_case("margin-right") {
            PageDescriptor::MarginRight(
                parse_length(input).map_err(|_| input.new_custom_error(()))?,
            )
        } else if name.eq_ignore_ascii_case("margin-bottom") {
            PageDescriptor::MarginBottom(
                parse_length(input).map_err(|_| input.new_custom_error(()))?,
            )
        } else if name.eq_ignore_ascii_case("margin-left") {
            PageDescriptor::MarginLeft(
                parse_length(input).map_err(|_| input.new_custom_error(()))?,
            )
        } else {
            return Err(input.new_custom_error(()));
        };
        let _ = input.try_parse(parse_important);
        Ok(desc)
    }
}

impl<'i> AtRuleParser<'i> for PageBodyParser {
    type Prelude = ();
    type AtRule = PageDescriptor;
    type Error = ();

    fn parse_prelude<'t>(
        &mut self,
        _name: CowRcStr<'i>,
        _input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        // Gracefully consume nested margin at-rules (e.g. `@top-left { ... }`) until Milestone 5.
        Ok(())
    }

    fn parse_block<'t>(
        &mut self,
        _prelude: Self::Prelude,
        _start: &ParserState,
        _input: &mut Parser<'i, 't>,
    ) -> Result<Self::AtRule, ParseError<'i, Self::Error>> {
        Ok(PageDescriptor::IgnoredMarginBox)
    }
}

impl QualifiedRuleParser<'_> for PageBodyParser {
    type Prelude = ();
    type QualifiedRule = PageDescriptor;
    type Error = ();
}

impl RuleBodyItemParser<'_, PageDescriptor, ()> for PageBodyParser {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

fn parse_declaration_block(input: &mut Parser<'_, '_>) -> Vec<Declaration> {
    let mut decl_parser = StyleDeclarationParser;
    let mut decls = Vec::new();
    let iter = RuleBodyParser::new(input, &mut decl_parser);
    for decl in iter.flatten() {
        decls.push(decl);
    }
    decls
}

struct StyleDeclarationParser;

impl<'i> DeclarationParser<'i> for StyleDeclarationParser {
    type Declaration = Declaration;
    type Error = ();

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
        _declaration_start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<'i, Self::Error>> {
        let property =
            parse_property(&name, input).map_err(|_| input.new_custom_error(()))?;
        let important = input.try_parse(parse_important).is_ok();
        input.skip_whitespace();
        if !input.is_exhausted() {
            return Err(input.new_custom_error(()));
        }
        Ok(Declaration {
            property,
            important,
        })
    }
}

impl AtRuleParser<'_> for StyleDeclarationParser {
    type Prelude = ();
    type AtRule = Declaration;
    type Error = ();
}

impl QualifiedRuleParser<'_> for StyleDeclarationParser {
    type Prelude = ();
    type QualifiedRule = Declaration;
    type Error = ();
}

impl RuleBodyItemParser<'_, Declaration, ()> for StyleDeclarationParser {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

#[allow(clippy::too_many_lines)]
fn parse_property(name: &str, input: &mut Parser<'_, '_>) -> Result<Property, crate::CssParseError> {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "display" => parse_display(input).map(Property::Display),
        "box-sizing" => parse_box_sizing(input).map(Property::BoxSizing),
        "width" => parse_size_length(input).map(Property::Width),
        "height" => parse_size_length(input).map(Property::Height),
        "min-width" => parse_size_length(input).map(Property::MinWidth),
        "max-width" => parse_size_length_or_none(input).map(Property::MaxWidth),
        "min-height" => parse_size_length(input).map(Property::MinHeight),
        "max-height" => parse_size_length_or_none(input).map(Property::MaxHeight),
        "aspect-ratio" => parse_aspect_ratio(input).map(Property::AspectRatio),
        "color" => parse_color(input).map(Property::Color),
        "background" | "background-color" => parse_color(input).map(Property::BackgroundColor),
        "font-family" => parse_font_family(input).map(Property::FontFamily),
        "font-size" => parse_font_size(input).map(Property::FontSize),
        "font-weight" => parse_font_weight(input).map(Property::FontWeight),
        "font-style" => parse_font_style(input).map(Property::FontStyle),
        "line-height" => parse_line_height(input).map(Property::LineHeight),
        "letter-spacing" => parse_letter_spacing(input).map(Property::LetterSpacing),
        "text-align" => parse_text_align(input).map(Property::TextAlign),
        "text-transform" => parse_text_transform(input).map(Property::TextTransform),
        "vertical-align" => parse_vertical_align(input).map(Property::VerticalAlign),
        "margin" => parse_margin_box_shorthand(input).map(Property::Margin),
        "margin-top" => parse_margin_length(input).map(Property::MarginTop),
        "margin-right" => parse_margin_length(input).map(Property::MarginRight),
        "margin-bottom" => parse_margin_length(input).map(Property::MarginBottom),
        "margin-left" => parse_margin_length(input).map(Property::MarginLeft),
        "padding" => parse_box_shorthand(input, false).map(Property::Padding),
        "padding-top" => parse_length(input).map(Property::PaddingTop),
        "padding-right" => parse_length(input).map(Property::PaddingRight),
        "padding-bottom" => parse_length(input).map(Property::PaddingBottom),
        "padding-left" => parse_length(input).map(Property::PaddingLeft),
        "border" => parse_border_shorthand(input).map(Property::Border),
        "border-top" => parse_border_shorthand(input).map(Property::BorderTop),
        "border-right" => parse_border_shorthand(input).map(Property::BorderRight),
        "border-bottom" => parse_border_shorthand(input).map(Property::BorderBottom),
        "border-left" => parse_border_shorthand(input).map(Property::BorderLeft),
        "border-width" => parse_box_shorthand(input, false).map(Property::BorderWidth),
        "border-top-width" => parse_border_width(input).map(Property::BorderTopWidth),
        "border-right-width" => parse_border_width(input).map(Property::BorderRightWidth),
        "border-bottom-width" => parse_border_width(input).map(Property::BorderBottomWidth),
        "border-left-width" => parse_border_width(input).map(Property::BorderLeftWidth),
        "border-style" => parse_border_style(input).map(Property::BorderStyle),
        "border-top-style" => parse_border_style(input).map(Property::BorderTopStyle),
        "border-right-style" => parse_border_style(input).map(Property::BorderRightStyle),
        "border-bottom-style" => parse_border_style(input).map(Property::BorderBottomStyle),
        "border-left-style" => parse_border_style(input).map(Property::BorderLeftStyle),
        "border-color" => parse_color(input).map(Property::BorderColor),
        "border-top-color" => parse_color(input).map(Property::BorderTopColor),
        "border-right-color" => parse_color(input).map(Property::BorderRightColor),
        "border-bottom-color" => parse_color(input).map(Property::BorderBottomColor),
        "border-left-color" => parse_color(input).map(Property::BorderLeftColor),
        "border-radius" => parse_border_radius(input).map(Property::BorderRadius),
        "border-top-left-radius" => parse_length(input).map(Property::BorderTopLeftRadius),
        "border-top-right-radius" => parse_length(input).map(Property::BorderTopRightRadius),
        "border-bottom-right-radius" => parse_length(input).map(Property::BorderBottomRightRadius),
        "border-bottom-left-radius" => parse_length(input).map(Property::BorderBottomLeftRadius),
        "border-collapse" => parse_border_collapse(input).map(Property::BorderCollapse),
        "border-spacing" => {
            parse_border_spacing(input).map(|(h, v)| Property::BorderSpacing(h, v))
        }
        "table-layout" => parse_table_layout(input).map(Property::TableLayout),
        "caption-side" => parse_caption_side(input).map(Property::CaptionSide),
        "flex-direction" => parse_flex_direction(input).map(Property::FlexDirection),
        "flex-wrap" => parse_flex_wrap(input).map(Property::FlexWrap),
        "flex-flow" => parse_flex_flow(input).map(|(d, w)| Property::FlexFlow(d, w)),
        "flex-grow" => parse_non_negative_f32(input).map(Property::FlexGrow),
        "flex-shrink" => parse_non_negative_f32(input).map(Property::FlexShrink),
        "flex-basis" => parse_size_length(input).map(Property::FlexBasis),
        "flex" => parse_flex_shorthand(input).map(Property::Flex),
        "justify-content" => parse_justify_content(input).map(Property::JustifyContent),
        "align-items" => parse_align_items(input).map(Property::AlignItems),
        "align-self" => parse_align_self(input).map(Property::AlignSelf),
        "align-content" => parse_align_content(input).map(Property::AlignContent),
        "justify-items" => parse_justify_items(input).map(Property::JustifyItems),
        "justify-self" => parse_justify_self(input).map(Property::JustifySelf),
        "gap" | "grid-gap" => parse_gap(input).map(Property::Gap),
        "row-gap" | "grid-row-gap" => parse_gap_single(input).map(Property::RowGap),
        "column-gap" | "grid-column-gap" => parse_gap_single(input).map(Property::ColumnGap),
        "order" => parse_i32(input).map(Property::Order),
        "grid-template-columns" => {
            parse_grid_template_tracks(input).map(Property::GridTemplateColumns)
        }
        "grid-template-rows" => parse_grid_template_tracks(input).map(Property::GridTemplateRows),
        "grid-auto-columns" => parse_grid_auto_tracks(input).map(Property::GridAutoColumns),
        "grid-auto-rows" => parse_grid_auto_tracks(input).map(Property::GridAutoRows),
        "grid-auto-flow" => parse_grid_auto_flow(input).map(Property::GridAutoFlow),
        "grid-column" => parse_grid_line_shorthand(input).map(|(s, e)| Property::GridColumn(s, e)),
        "grid-column-start" => parse_grid_line_placement(input).map(Property::GridColumnStart),
        "grid-column-end" => parse_grid_line_placement(input).map(Property::GridColumnEnd),
        "grid-row" => parse_grid_line_shorthand(input).map(|(s, e)| Property::GridRow(s, e)),
        "grid-row-start" => parse_grid_line_placement(input).map(Property::GridRowStart),
        "grid-row-end" => parse_grid_line_placement(input).map(Property::GridRowEnd),
        "object-fit" => parse_object_fit(input).map(Property::ObjectFit),
        "break-before" | "page-break-before" => parse_break_rule(input).map(Property::BreakBefore),
        "break-after" | "page-break-after" => parse_break_rule(input).map(Property::BreakAfter),
        "break-inside" | "page-break-inside" => parse_break_rule(input).map(Property::BreakInside),
        "orphans" => parse_positive_u16(input).map(Property::Orphans),
        "widows" => parse_positive_u16(input).map(Property::Widows),
        _ => Err(crate::CssParseError),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Color;

    #[test]
    fn parses_page_rules_with_nested_margin_boxes() {
        let css = r#"
            @page {
                size: letter landscape;
                margin: 25mm 20mm;
                @top-left { content: "HEADER"; font-size: 8pt; }
            }
            @page :first {
                margin-top: 10mm;
            }
        "#;
        let sheet = parse_stylesheet(css);
        assert_eq!(sheet.page_rules.len(), 2);
        assert_eq!(sheet.page_rules[0].pseudo, None);
        assert_eq!(sheet.page_rules[0].size, Some(PageSize::LETTER.landscape()));
        assert_eq!(sheet.page_rules[0].margin_top, Some(Length::Mm(25.0)));
        assert_eq!(sheet.page_rules[0].margin_right, Some(Length::Mm(20.0)));
        assert_eq!(sheet.page_rules[1].pseudo, Some(PagePseudo::First));
        assert_eq!(sheet.page_rules[1].margin_top, Some(Length::Mm(10.0)));
    }

    #[test]
    fn parses_media_print_and_skips_screen() {
        let css = r"
            @media print { p { color: #ff0000; } }
            @media screen { p { color: #00ff00; } }
        ";
        let sheet = parse_stylesheet(css);
        assert_eq!(sheet.rules.len(), 1);
        assert_eq!(
            sheet.rules[0].declarations[0].property,
            Property::Color(ColorValue::Color(Color::rgb(255, 0, 0)))
        );
    }

    #[test]
    fn parses_important_and_inline_declarations() {
        let decls = parse_inline_declarations("color: rgb(10, 20, 30) !important; padding: 4pt 8pt");
        assert_eq!(decls.len(), 2);
        assert!(decls[0].important);
        assert_eq!(
            decls[0].property,
            Property::Color(ColorValue::Color(Color::rgb(10, 20, 30)))
        );
        assert!(!decls[1].important);
    }
}
