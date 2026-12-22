//! `cssparser`-based stylesheet, `@page`, `@media`, and inline declaration parser.

use std::sync::Arc;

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
    parse_aspect_ratio, parse_bookmark_label, parse_bookmark_level, parse_bookmark_state,
    parse_border_collapse, parse_border_radius, parse_border_shorthand, parse_border_spacing,
    parse_border_style, parse_border_width, parse_box_shorthand, parse_box_sizing,
    parse_break_rule, parse_caption_side, parse_clear_mode, parse_color, parse_content_value,
    parse_counter_ops, parse_direction, parse_display, parse_flex_direction, parse_flex_flow,
    parse_flex_shorthand, parse_flex_wrap, parse_float_mode, parse_font_family, parse_font_size,
    parse_font_style, parse_font_weight, parse_gap, parse_gap_single, parse_grid_auto_flow,
    parse_grid_auto_tracks, parse_grid_line_placement, parse_grid_line_shorthand,
    parse_grid_template_tracks, parse_i32, parse_justify_content, parse_justify_items,
    parse_justify_self, parse_length, parse_letter_spacing, parse_line_height,
    parse_margin_box_shorthand, parse_margin_length, parse_non_negative_f32, parse_object_fit,
    parse_page_property, parse_page_size, parse_position, parse_positive_u16, parse_size_length,
    parse_size_length_or_none, parse_string_set, parse_table_layout, parse_text_align,
    parse_text_transform, parse_unicode_bidi, parse_vertical_align, parse_z_index,
};
use crate::vars::{consume_raw_value_with_important, parser_contains_var};
use crate::visual::{
    BackgroundRepeat, ListStyleImage, ListStylePosition, ListStyleShorthand, ListStyleType,
    Overflow, OverflowWrap, RawBackgroundImage, RawBackgroundPosition, RawBackgroundShorthand,
    RawBackgroundSize, RawBoxShadow, RawTextDecoration, RawTextDecorationThickness, RawTransformOp,
    RawTransformOrigin, TextDecorationLine, TextDecorationStyle, Visibility, WhiteSpace, WordBreak,
    parse_background_image_list, parse_background_repeat, parse_background_shorthand,
    parse_background_size, parse_box_shadow, parse_list_style_image, parse_list_style_position,
    parse_list_style_shorthand, parse_list_style_type, parse_opacity, parse_overflow,
    parse_overflow_single, parse_overflow_wrap, parse_position_2d, parse_text_decoration_line,
    parse_text_decoration_shorthand, parse_text_decoration_style, parse_text_decoration_thickness,
    parse_transform, parse_transform_origin, parse_visibility, parse_white_space, parse_word_break,
};
use crate::{
    AlignContent, AlignItems, AlignSelf, BookmarkLevel, BookmarkState, BorderCollapse, BorderStyle,
    BoxSizing, BreakRule, CaptionSide, ClearMode, ContentItem, ContentValue, Direction, Display,
    FlexDirection, FlexWrap, FloatMode, FontStyle, GridAutoFlow, GridLinePlacement, JustifyContent,
    JustifyItems, JustifySelf, MarginBoxKind, ObjectFit, PageSize, Position, StringSetEntry,
    TableLayout, TextAlign, TextTransform, UnicodeBidi, VerticalAlign, ZIndex,
};

/// One `src` entry inside an `@font-face` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontFaceSrc {
    /// `url("...") [format("...")]`
    Url { url: String, format: Option<String> },
    /// `local("Font Name")`
    Local(String),
}

/// A parsed CSS `@font-face` rule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FontFaceRule {
    pub family: String,
    pub sources: Vec<FontFaceSrc>,
    /// Optional `(min_weight, max_weight)` weight descriptor (`100..=900`).
    pub weight: Option<(u16, u16)>,
    pub style: Option<FontStyle>,
}

/// A parsed CSS stylesheet containing style rules, `@page` rules, and `@font-face` rules in source order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stylesheet {
    pub rules: Vec<StyleRule>,
    pub page_rules: Vec<PageRule>,
    pub font_faces: Vec<FontFaceRule>,
}

/// A qualified CSS style rule (`selector, ... { declarations }`).
#[derive(Debug, Clone, PartialEq)]
pub struct StyleRule {
    pub selectors: Vec<Selector>,
    pub declarations: Vec<Declaration>,
}

/// Optional `@page` pseudo-class selector (`:first`, `:left`, `:right`, `:blank`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PagePseudo {
    First,
    Left,
    Right,
    Blank,
}

/// A single `@page` selector such as `@page`, `@page :first`, `@page landscape`, or `@page chapter:left`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageSelector {
    pub name: Option<String>,
    pub pseudos: Vec<PagePseudo>,
}

impl PageSelector {
    /// CSS Paged Media Level 3 §6.2 specificity `(named, first_or_blank, left_or_right)`.
    #[must_use]
    pub fn specificity(&self) -> (u16, u16, u16) {
        let named = u16::from(self.name.is_some());
        let mut first_blank = 0_u16;
        let mut left_right = 0_u16;
        for pseudo in &self.pseudos {
            match pseudo {
                PagePseudo::First | PagePseudo::Blank => {
                    first_blank = first_blank.saturating_add(1);
                }
                PagePseudo::Left | PagePseudo::Right => {
                    left_right = left_right.saturating_add(1);
                }
            }
        }
        (named, first_blank, left_right)
    }

    /// Returns `true` if this selector matches the given 1-based page number, optional named page, and blank flag.
    #[must_use]
    pub fn matches(&self, page_number: usize, page_name: Option<&str>, is_blank: bool) -> bool {
        if let Some(expected) = &self.name
            && page_name != Some(expected.as_str())
        {
            return false;
        }
        for pseudo in &self.pseudos {
            let ok = match pseudo {
                PagePseudo::First => page_number == 1,
                PagePseudo::Left => page_number % 2 == 0,
                PagePseudo::Right => page_number % 2 == 1,
                PagePseudo::Blank => is_blank,
            };
            if !ok {
                return false;
            }
        }
        true
    }
}

/// A nested `@page` margin box rule (e.g. `@top-left { content: "Header"; }`).
#[derive(Debug, Clone, PartialEq)]
pub struct MarginBoxRule {
    pub kind: MarginBoxKind,
    pub declarations: Vec<Declaration>,
}

/// A parsed `@page` rule with selectors, page geometry, page-context declarations, margin boxes,
/// and optional `@footnote` area declarations.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageRule {
    pub selectors: Vec<PageSelector>,
    pub size: Option<PageSize>,
    pub margin_top: Option<Length>,
    pub margin_right: Option<Length>,
    pub margin_bottom: Option<Length>,
    pub margin_left: Option<Length>,
    pub declarations: Vec<Declaration>,
    pub margin_boxes: Vec<MarginBoxRule>,
    pub footnote_area: Vec<Declaration>,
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
    BackgroundImage(Vec<RawBackgroundImage>),
    BackgroundSize(RawBackgroundSize),
    BackgroundPosition(RawBackgroundPosition),
    BackgroundRepeat(BackgroundRepeat),
    Background(RawBackgroundShorthand),
    BoxShadow(Vec<RawBoxShadow>),
    Opacity(f32),
    Visibility(Visibility),
    Overflow(Overflow, Overflow),
    OverflowX(Overflow),
    OverflowY(Overflow),
    Transform(Vec<RawTransformOp>),
    TransformOrigin(RawTransformOrigin),
    FontFamily(Arc<[String]>),
    FontSize(FontSizeValue),
    FontWeight(u16),
    FontStyle(FontStyle),
    LineHeight(LineHeightValue),
    LetterSpacing(Length),
    Direction(Direction),
    UnicodeBidi(UnicodeBidi),
    TextAlign(TextAlign),
    TextTransform(TextTransform),
    TextDecoration(RawTextDecoration),
    TextDecorationLine(TextDecorationLine),
    TextDecorationStyle(TextDecorationStyle),
    TextDecorationColor(ColorValue),
    TextDecorationThickness(RawTextDecorationThickness),
    WhiteSpace(WhiteSpace),
    OverflowWrap(OverflowWrap),
    WordBreak(WordBreak),
    TextIndent(Length),
    ListStyle(ListStyleShorthand),
    ListStyleType(ListStyleType),
    ListStylePosition(ListStylePosition),
    ListStyleImage(ListStyleImage),
    VerticalAlign(VerticalAlign),
    Margin(MarginBoxLengths),
    MarginTop(MarginLength),
    MarginRight(MarginLength),
    MarginBottom(MarginLength),
    MarginLeft(MarginLength),
    MarginInlineStart(MarginLength),
    MarginInlineEnd(MarginLength),
    MarginBlockStart(MarginLength),
    MarginBlockEnd(MarginLength),
    Padding(BoxLengths),
    PaddingTop(Length),
    PaddingRight(Length),
    PaddingBottom(Length),
    PaddingLeft(Length),
    PaddingInlineStart(Length),
    PaddingInlineEnd(Length),
    PaddingBlockStart(Length),
    PaddingBlockEnd(Length),
    Border(BorderShorthand),
    BorderTop(BorderShorthand),
    BorderRight(BorderShorthand),
    BorderBottom(BorderShorthand),
    BorderLeft(BorderShorthand),
    BorderInlineStart(BorderShorthand),
    BorderInlineEnd(BorderShorthand),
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
    Page(Option<String>),
    Position(Position),
    Top(SizeLength),
    Right(SizeLength),
    Bottom(SizeLength),
    Left(SizeLength),
    Inset(MarginBoxLengths),
    ZIndex(ZIndex),
    Float(FloatMode),
    Clear(ClearMode),
    StringSet(Vec<StringSetEntry>),
    Content(ContentValue),
    BookmarkLevel(BookmarkLevel),
    BookmarkLabel(Option<Vec<ContentItem>>),
    BookmarkState(BookmarkState),
    CounterReset(Vec<(String, i32)>),
    CounterIncrement(Vec<(String, i32)>),
    BreakBefore(BreakRule),
    BreakAfter(BreakRule),
    BreakInside(BreakRule),
    Orphans(u16),
    Widows(u16),
    /// A CSS custom property declaration (`--name: <raw value>`).
    Custom {
        name: String,
        value: String,
    },
    /// A standard property declaration containing `var(...)`, deferred until cascade substitution.
    DeferredVar {
        name: String,
        raw_value: String,
    },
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
            TopLevelRule::FontFace(ff) => {
                if !ff.family.is_empty() && !ff.sources.is_empty() {
                    sheet.font_faces.push(ff);
                }
            }
            TopLevelRule::Media(nested) => {
                sheet.rules.extend(nested.rules);
                sheet.page_rules.extend(nested.page_rules);
                sheet.font_faces.extend(nested.font_faces);
            }
        }
    }
}

enum TopLevelRule {
    Style(StyleRule),
    Page(PageRule),
    FontFace(FontFaceRule),
    Media(Stylesheet),
}

enum AtRulePrelude {
    Page(Vec<PageSelector>),
    FontFace,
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
            let selectors = parse_page_prelude(input).map_err(|()| input.new_custom_error(()))?;
            Ok(AtRulePrelude::Page(selectors))
        } else if name.eq_ignore_ascii_case("font-face") {
            input.skip_whitespace();
            if !input.is_exhausted() {
                return Err(input.new_custom_error(()));
            }
            Ok(AtRulePrelude::FontFace)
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
            AtRulePrelude::Page(selectors) => {
                let mut page_rule = PageRule {
                    selectors,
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
                        PageDescriptor::StyleDecl(decl) => page_rule.declarations.push(decl),
                        PageDescriptor::MarginBox(mbox) => page_rule.margin_boxes.push(mbox),
                        PageDescriptor::FootnoteArea(decls) => {
                            page_rule.footnote_area.extend(decls);
                        }
                        PageDescriptor::IgnoredMarginBox => {}
                    }
                }
                Ok(TopLevelRule::Page(page_rule))
            }
            AtRulePrelude::FontFace => {
                let mut rule = FontFaceRule::default();
                let mut decl_parser = FontFaceBodyParser;
                let iter = RuleBodyParser::new(input, &mut decl_parser);
                for item in iter.flatten() {
                    match item {
                        FontFaceDescriptor::Family(f) => rule.family = f,
                        FontFaceDescriptor::Src(srcs) => rule.sources = srcs,
                        FontFaceDescriptor::Weight(w) => rule.weight = Some(w),
                        FontFaceDescriptor::Style(s) => rule.style = Some(s),
                    }
                }
                Ok(TopLevelRule::FontFace(rule))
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

fn parse_page_prelude(input: &mut Parser<'_, '_>) -> Result<Vec<PageSelector>, ()> {
    input.skip_whitespace();
    if input.is_exhausted() {
        return Ok(vec![PageSelector::default()]);
    }
    let mut selectors = Vec::new();
    loop {
        input.skip_whitespace();
        let name = input
            .try_parse(|p| p.expect_ident().map(ToString::to_string))
            .ok();
        let mut pseudos = Vec::new();
        while input.try_parse(Parser::expect_colon).is_ok() {
            let ident = input.expect_ident().map_err(|_| ())?;
            let pseudo = if ident.eq_ignore_ascii_case("first") {
                PagePseudo::First
            } else if ident.eq_ignore_ascii_case("left") {
                PagePseudo::Left
            } else if ident.eq_ignore_ascii_case("right") {
                PagePseudo::Right
            } else if ident.eq_ignore_ascii_case("blank") {
                PagePseudo::Blank
            } else {
                return Err(());
            };
            pseudos.push(pseudo);
        }
        if name.is_none() && pseudos.is_empty() {
            return Err(());
        }
        selectors.push(PageSelector { name, pseudos });
        input.skip_whitespace();
        if input.is_exhausted() {
            break;
        }
        input.expect_comma().map_err(|_| ())?;
    }
    Ok(selectors)
}

/// Evaluates an HTML `media="..."` attribute or CSS `@media` query string against Charta's
/// `print` output medium.
///
/// An empty or whitespace-only media list matches `print` (equivalent to `all`).
#[must_use]
pub fn media_query_matches_print(media: &str) -> bool {
    let trimmed = media.trim();
    if trimmed.is_empty() {
        return true;
    }
    let mut input = ParserInput::new(trimmed);
    let mut parser = Parser::new(&mut input);
    parse_media_matches_print(&mut parser)
}

/// Extracts active CSS `@import "..." [media];` / `@import url("...") [media];` URLs from a
/// stylesheet whose optional media query matches `print`, in source order.
///
/// Per CSS Cascading & Inheritance, `@import` rules are recognized at the start of a stylesheet
/// (preceded only by `@charset` or `@layer` statements).
#[must_use]
pub fn extract_import_urls(css: &str) -> Vec<String> {
    let mut input = ParserInput::new(css);
    let mut parser = Parser::new(&mut input);
    let mut urls = Vec::new();
    let mut rule_parser = ImportScanParser;
    for item in StyleSheetParser::new(&mut parser, &mut rule_parser) {
        match item {
            Ok(Some(url)) => urls.push(url),
            Ok(None) => {}
            Err(_) => break,
        }
    }
    urls
}

struct ImportScanParser;

impl<'i> QualifiedRuleParser<'i> for ImportScanParser {
    type Prelude = ();
    type QualifiedRule = Option<String>;
    type Error = ();

    fn parse_prelude<'t>(
        &mut self,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        // First non-@import qualified rule ends the leading @import section per CSS spec.
        Err(input.new_custom_error(()))
    }
}

impl<'i> AtRuleParser<'i> for ImportScanParser {
    type Prelude = Option<String>;
    type AtRule = Option<String>;
    type Error = ();

    fn parse_prelude<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        if name.eq_ignore_ascii_case("charset") {
            while input.next().is_ok() {}
            return Ok(None);
        }
        if !name.eq_ignore_ascii_case("import") {
            return Err(input.new_custom_error(()));
        }
        input.skip_whitespace();
        let url = match input.next() {
            Ok(Token::QuotedString(s) | Token::UnquotedUrl(s)) => s.to_string(),
            Ok(Token::Function(fn_name)) if fn_name.eq_ignore_ascii_case("url") => input
                .parse_nested_block(|nested| {
                    nested.skip_whitespace();
                    let s = nested
                        .expect_string_cloned()
                        .map_err(|_| nested.new_custom_error(()))?;
                    nested.skip_whitespace();
                    Ok(s.to_string())
                })?,
            _ => return Ok(None),
        };
        let matches = parse_media_matches_print(input);
        if matches && !url.trim().is_empty() {
            Ok(Some(url))
        } else {
            Ok(None)
        }
    }

    fn rule_without_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
    ) -> Result<Self::AtRule, ()> {
        Ok(prelude)
    }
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
    StyleDecl(Declaration),
    MarginBox(MarginBoxRule),
    FootnoteArea(Vec<Declaration>),
    IgnoredMarginBox,
}

enum PageNestedAtRule {
    MarginBox(MarginBoxKind),
    Footnote,
    Ignored,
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
        if name.starts_with("--") {
            let (value, important) = consume_raw_value_with_important(input);
            return Ok(PageDescriptor::StyleDecl(Declaration {
                property: Property::Custom {
                    name: name.to_string(),
                    value,
                },
                important,
            }));
        }
        if parser_contains_var(input) {
            let (raw_value, important) = consume_raw_value_with_important(input);
            return Ok(PageDescriptor::StyleDecl(Declaration {
                property: Property::DeferredVar {
                    name: name.to_ascii_lowercase(),
                    raw_value,
                },
                important,
            }));
        }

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
            PageDescriptor::MarginLeft(parse_length(input).map_err(|_| input.new_custom_error(()))?)
        } else {
            let property = parse_property(&name, input).map_err(|_| input.new_custom_error(()))?;
            let important = input.try_parse(parse_important).is_ok();
            input.skip_whitespace();
            if !input.is_exhausted() {
                return Err(input.new_custom_error(()));
            }
            return Ok(PageDescriptor::StyleDecl(Declaration {
                property,
                important,
            }));
        };
        let _ = input.try_parse(parse_important);
        Ok(desc)
    }
}

impl<'i> AtRuleParser<'i> for PageBodyParser {
    type Prelude = PageNestedAtRule;
    type AtRule = PageDescriptor;
    type Error = ();

    fn parse_prelude<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        input.skip_whitespace();
        if name.eq_ignore_ascii_case("footnote") {
            Ok(PageNestedAtRule::Footnote)
        } else if let Some(kind) = MarginBoxKind::from_name(&name) {
            Ok(PageNestedAtRule::MarginBox(kind))
        } else {
            Ok(PageNestedAtRule::Ignored)
        }
    }

    fn parse_block<'t>(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::AtRule, ParseError<'i, Self::Error>> {
        match prelude {
            PageNestedAtRule::MarginBox(kind) => {
                let declarations = parse_declaration_block(input);
                Ok(PageDescriptor::MarginBox(MarginBoxRule {
                    kind,
                    declarations,
                }))
            }
            PageNestedAtRule::Footnote => {
                let declarations = parse_declaration_block(input);
                Ok(PageDescriptor::FootnoteArea(declarations))
            }
            PageNestedAtRule::Ignored => Ok(PageDescriptor::IgnoredMarginBox),
        }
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
        if name.starts_with("--") {
            let (value, important) = consume_raw_value_with_important(input);
            return Ok(Declaration {
                property: Property::Custom {
                    name: name.to_string(),
                    value,
                },
                important,
            });
        }
        if parser_contains_var(input) {
            let (raw_value, important) = consume_raw_value_with_important(input);
            return Ok(Declaration {
                property: Property::DeferredVar {
                    name: name.to_ascii_lowercase(),
                    raw_value,
                },
                important,
            });
        }
        let property = parse_property(&name, input).map_err(|_| input.new_custom_error(()))?;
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

enum FontFaceDescriptor {
    Family(String),
    Src(Vec<FontFaceSrc>),
    Weight((u16, u16)),
    Style(FontStyle),
}

struct FontFaceBodyParser;

impl<'i> DeclarationParser<'i> for FontFaceBodyParser {
    type Declaration = FontFaceDescriptor;
    type Error = ();

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
        _declaration_start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<'i, Self::Error>> {
        if name.eq_ignore_ascii_case("font-family") {
            let families = parse_font_family(input).map_err(|_| input.new_custom_error(()))?;
            let first = families
                .into_iter()
                .next()
                .ok_or_else(|| input.new_custom_error(()))?;
            input.skip_whitespace();
            if !input.is_exhausted() {
                return Err(input.new_custom_error(()));
            }
            Ok(FontFaceDescriptor::Family(first))
        } else if name.eq_ignore_ascii_case("src") {
            let sources =
                parse_font_face_src_list(input).map_err(|_| input.new_custom_error(()))?;
            Ok(FontFaceDescriptor::Src(sources))
        } else if name.eq_ignore_ascii_case("font-weight") {
            if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
                return Ok(FontFaceDescriptor::Weight((400, 400)));
            }
            let first = parse_font_weight(input).map_err(|_| input.new_custom_error(()))?;
            let second = input.try_parse(parse_font_weight).unwrap_or(first);
            let lo = first.min(second);
            let hi = first.max(second);
            Ok(FontFaceDescriptor::Weight((lo, hi)))
        } else if name.eq_ignore_ascii_case("font-style") {
            if input.try_parse(|p| p.expect_ident_matching("auto")).is_ok() {
                return Ok(FontFaceDescriptor::Style(FontStyle::Normal));
            }
            let style = parse_font_style(input).map_err(|_| input.new_custom_error(()))?;
            // Consume optional oblique angle tokens (e.g. `oblique 14deg` or `oblique -10deg 20deg`).
            while input.next().is_ok() {}
            Ok(FontFaceDescriptor::Style(style))
        } else {
            Err(input.new_custom_error(()))
        }
    }
}

impl AtRuleParser<'_> for FontFaceBodyParser {
    type Prelude = ();
    type AtRule = FontFaceDescriptor;
    type Error = ();
}

impl QualifiedRuleParser<'_> for FontFaceBodyParser {
    type Prelude = ();
    type QualifiedRule = FontFaceDescriptor;
    type Error = ();
}

impl RuleBodyItemParser<'_, FontFaceDescriptor, ()> for FontFaceBodyParser {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

fn parse_font_face_src_list(
    input: &mut Parser<'_, '_>,
) -> Result<Vec<FontFaceSrc>, crate::CssParseError> {
    let mut sources = Vec::new();
    loop {
        input.skip_whitespace();
        let token = input.next().map_err(|_| crate::CssParseError)?.clone();
        match token {
            Token::UnquotedUrl(url) => {
                let format = parse_optional_font_format_and_tech(input);
                sources.push(FontFaceSrc::Url {
                    url: url.to_string(),
                    format,
                });
            }
            Token::Function(ref fn_name) if fn_name.eq_ignore_ascii_case("url") => {
                let url = input
                    .parse_nested_block(|args| {
                        args.skip_whitespace();
                        let s = args.expect_string_cloned()?;
                        args.skip_whitespace();
                        if !args.is_exhausted() {
                            return Err(args.new_custom_error(()));
                        }
                        Ok(s.to_string())
                    })
                    .map_err(|_: ParseError<'_, ()>| crate::CssParseError)?;
                let format = parse_optional_font_format_and_tech(input);
                sources.push(FontFaceSrc::Url { url, format });
            }
            Token::Function(ref fn_name) if fn_name.eq_ignore_ascii_case("local") => {
                let local_name = input
                    .parse_nested_block(|args| {
                        args.skip_whitespace();
                        let state = args.state();
                        if let Ok(s) = args.expect_string_cloned() {
                            args.skip_whitespace();
                            if !args.is_exhausted() {
                                return Err(args.new_custom_error(()));
                            }
                            return Ok(s.to_string());
                        }
                        args.reset(&state);
                        let first = args.expect_ident_cloned()?.to_string();
                        let mut full = first;
                        while let Ok(part) =
                            args.try_parse(|p| p.expect_ident().map(ToString::to_string))
                        {
                            full.push(' ');
                            full.push_str(&part);
                        }
                        args.skip_whitespace();
                        if !args.is_exhausted() {
                            return Err(args.new_custom_error(()));
                        }
                        Ok(full)
                    })
                    .map_err(|_: ParseError<'_, ()>| crate::CssParseError)?;
                sources.push(FontFaceSrc::Local(local_name));
            }
            _ => return Err(crate::CssParseError),
        }

        if input.try_parse(Parser::expect_comma).is_err() {
            break;
        }
    }

    if sources.is_empty() {
        return Err(crate::CssParseError);
    }
    Ok(sources)
}

fn parse_optional_font_format_and_tech(input: &mut Parser<'_, '_>) -> Option<String> {
    let mut format = None;
    loop {
        if format.is_none()
            && let Ok(fmt) = input.try_parse(|p| -> Result<String, ParseError<'_, ()>> {
                p.expect_function_matching("format")?;
                p.parse_nested_block(|args| {
                    args.skip_whitespace();
                    let state = args.state();
                    if let Ok(s) = args.expect_string_cloned() {
                        Ok(s.to_string())
                    } else {
                        args.reset(&state);
                        Ok(args.expect_ident_cloned()?.to_string())
                    }
                })
            })
        {
            format = Some(fmt);
            continue;
        }
        // Gracefully skip CSS Fonts 4 `tech(...)` hints if present.
        if input
            .try_parse(|p| {
                p.expect_function_matching("tech")?;
                p.parse_nested_block(|args| {
                    while args.next().is_ok() {}
                    Ok::<_, ParseError<'_, ()>>(())
                })
            })
            .is_ok()
        {
            continue;
        }
        break;
    }
    format
}

/// Parses a single property declaration value from a raw CSS value string (used after `var()` expansion).
#[must_use]
pub(crate) fn parse_property_from_str(name: &str, raw_value: &str) -> Option<Property> {
    let mut input = ParserInput::new(raw_value);
    let mut parser = Parser::new(&mut input);
    let prop = parse_property(name, &mut parser).ok()?;
    parser.skip_whitespace();
    if !parser.is_exhausted() {
        return None;
    }
    Some(prop)
}

#[allow(clippy::too_many_lines)]
pub(crate) fn parse_property(
    name: &str,
    input: &mut Parser<'_, '_>,
) -> Result<Property, crate::CssParseError> {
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
        "background" => parse_background_shorthand(input).map(Property::Background),
        "background-color" => parse_color(input).map(Property::BackgroundColor),
        "background-image" => parse_background_image_list(input).map(Property::BackgroundImage),
        "background-size" => parse_background_size(input).map(Property::BackgroundSize),
        "background-position" => parse_position_2d(input).map(Property::BackgroundPosition),
        "background-repeat" => parse_background_repeat(input).map(Property::BackgroundRepeat),
        "box-shadow" => parse_box_shadow(input).map(Property::BoxShadow),
        "opacity" => parse_opacity(input).map(Property::Opacity),
        "visibility" => parse_visibility(input).map(Property::Visibility),
        "overflow" => parse_overflow(input).map(|(x, y)| Property::Overflow(x, y)),
        "overflow-x" => parse_overflow_single(input).map(Property::OverflowX),
        "overflow-y" => parse_overflow_single(input).map(Property::OverflowY),
        "transform" => parse_transform(input).map(Property::Transform),
        "transform-origin" => parse_transform_origin(input).map(Property::TransformOrigin),
        "font-family" => parse_font_family(input).map(|v| Property::FontFamily(Arc::from(v))),
        "font-size" => parse_font_size(input).map(Property::FontSize),
        "font-weight" => parse_font_weight(input).map(Property::FontWeight),
        "font-style" => parse_font_style(input).map(Property::FontStyle),
        "line-height" => parse_line_height(input).map(Property::LineHeight),
        "letter-spacing" => parse_letter_spacing(input).map(Property::LetterSpacing),
        "direction" => parse_direction(input).map(Property::Direction),
        "unicode-bidi" => parse_unicode_bidi(input).map(Property::UnicodeBidi),
        "text-align" => parse_text_align(input).map(Property::TextAlign),
        "text-transform" => parse_text_transform(input).map(Property::TextTransform),
        "text-decoration" => parse_text_decoration_shorthand(input).map(Property::TextDecoration),
        "text-decoration-line" => {
            parse_text_decoration_line(input).map(Property::TextDecorationLine)
        }
        "text-decoration-style" => {
            parse_text_decoration_style(input).map(Property::TextDecorationStyle)
        }
        "text-decoration-color" => parse_color(input).map(Property::TextDecorationColor),
        "text-decoration-thickness" => {
            parse_text_decoration_thickness(input).map(Property::TextDecorationThickness)
        }
        "white-space" => parse_white_space(input).map(Property::WhiteSpace),
        "overflow-wrap" | "word-wrap" => parse_overflow_wrap(input).map(Property::OverflowWrap),
        "word-break" => parse_word_break(input).map(Property::WordBreak),
        "text-indent" => parse_length(input).map(Property::TextIndent),
        "list-style" => parse_list_style_shorthand(input).map(Property::ListStyle),
        "list-style-type" => parse_list_style_type(input).map(Property::ListStyleType),
        "list-style-position" => parse_list_style_position(input).map(Property::ListStylePosition),
        "list-style-image" => parse_list_style_image(input).map(Property::ListStyleImage),
        "vertical-align" => parse_vertical_align(input).map(Property::VerticalAlign),
        "margin" => parse_margin_box_shorthand(input).map(Property::Margin),
        "margin-top" => parse_margin_length(input).map(Property::MarginTop),
        "margin-right" => parse_margin_length(input).map(Property::MarginRight),
        "margin-bottom" => parse_margin_length(input).map(Property::MarginBottom),
        "margin-left" => parse_margin_length(input).map(Property::MarginLeft),
        "margin-inline-start" => parse_margin_length(input).map(Property::MarginInlineStart),
        "margin-inline-end" => parse_margin_length(input).map(Property::MarginInlineEnd),
        "margin-block-start" => parse_margin_length(input).map(Property::MarginBlockStart),
        "margin-block-end" => parse_margin_length(input).map(Property::MarginBlockEnd),
        "padding" => parse_box_shorthand(input, false).map(Property::Padding),
        "padding-top" => parse_length(input).map(Property::PaddingTop),
        "padding-right" => parse_length(input).map(Property::PaddingRight),
        "padding-bottom" => parse_length(input).map(Property::PaddingBottom),
        "padding-left" => parse_length(input).map(Property::PaddingLeft),
        "padding-inline-start" => parse_length(input).map(Property::PaddingInlineStart),
        "padding-inline-end" => parse_length(input).map(Property::PaddingInlineEnd),
        "padding-block-start" => parse_length(input).map(Property::PaddingBlockStart),
        "padding-block-end" => parse_length(input).map(Property::PaddingBlockEnd),
        "border" => parse_border_shorthand(input).map(Property::Border),
        "border-top" => parse_border_shorthand(input).map(Property::BorderTop),
        "border-right" => parse_border_shorthand(input).map(Property::BorderRight),
        "border-bottom" => parse_border_shorthand(input).map(Property::BorderBottom),
        "border-left" => parse_border_shorthand(input).map(Property::BorderLeft),
        "border-inline-start" => parse_border_shorthand(input).map(Property::BorderInlineStart),
        "border-inline-end" => parse_border_shorthand(input).map(Property::BorderInlineEnd),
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
        "border-spacing" => parse_border_spacing(input).map(|(h, v)| Property::BorderSpacing(h, v)),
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
        "page" => parse_page_property(input).map(Property::Page),
        "position" => parse_position(input).map(Property::Position),
        "top" => parse_size_length(input).map(Property::Top),
        "right" => parse_size_length(input).map(Property::Right),
        "bottom" => parse_size_length(input).map(Property::Bottom),
        "left" => parse_size_length(input).map(Property::Left),
        "inset" => parse_margin_box_shorthand(input).map(Property::Inset),
        "z-index" => parse_z_index(input).map(Property::ZIndex),
        "float" => parse_float_mode(input).map(Property::Float),
        "clear" => parse_clear_mode(input).map(Property::Clear),
        "string-set" => parse_string_set(input).map(Property::StringSet),
        "content" => parse_content_value(input).map(Property::Content),
        "bookmark-level" => parse_bookmark_level(input).map(Property::BookmarkLevel),
        "bookmark-label" => parse_bookmark_label(input).map(Property::BookmarkLabel),
        "bookmark-state" => parse_bookmark_state(input).map(Property::BookmarkState),
        "counter-reset" => parse_counter_ops(input, 0).map(Property::CounterReset),
        "counter-increment" => parse_counter_ops(input, 1).map(Property::CounterIncrement),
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
                @bottom-center { content: "Page " counter(page) " of " counter(pages); }
            }
            @page :first {
                margin-top: 10mm;
                @top-left { content: none; }
            }
            @page chapter:left {
                margin-left: 30mm;
                @top-left-corner { content: string(chapter, first); }
            }
        "#;
        let sheet = parse_stylesheet(css);
        assert_eq!(sheet.page_rules.len(), 3);
        assert_eq!(sheet.page_rules[0].selectors, vec![PageSelector::default()]);
        assert_eq!(sheet.page_rules[0].size, Some(PageSize::LETTER.landscape()));
        assert_eq!(sheet.page_rules[0].margin_top, Some(Length::Mm(25.0)));
        assert_eq!(sheet.page_rules[0].margin_right, Some(Length::Mm(20.0)));
        assert_eq!(sheet.page_rules[0].margin_boxes.len(), 2);
        assert_eq!(
            sheet.page_rules[0].margin_boxes[0].kind,
            MarginBoxKind::TopLeft
        );
        assert_eq!(
            sheet.page_rules[0].margin_boxes[1].kind,
            MarginBoxKind::BottomCenter
        );
        assert_eq!(
            sheet.page_rules[1].selectors,
            vec![PageSelector {
                name: None,
                pseudos: vec![PagePseudo::First]
            }]
        );
        assert_eq!(sheet.page_rules[1].margin_top, Some(Length::Mm(10.0)));
        assert_eq!(sheet.page_rules[1].margin_boxes.len(), 1);
        assert_eq!(
            sheet.page_rules[2].selectors,
            vec![PageSelector {
                name: Some(String::from("chapter")),
                pseudos: vec![PagePseudo::Left]
            }]
        );
        assert_eq!(
            sheet.page_rules[2].margin_boxes[0].kind,
            MarginBoxKind::TopLeftCorner
        );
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
        let decls =
            parse_inline_declarations("color: rgb(10, 20, 30) !important; padding: 4pt 8pt");
        assert_eq!(decls.len(), 2);
        assert!(decls[0].important);
        assert_eq!(
            decls[0].property,
            Property::Color(ColorValue::Color(Color::rgb(10, 20, 30)))
        );
        assert!(!decls[1].important);
    }

    #[test]
    fn parses_font_face_rules_and_sources() {
        let css = r#"
            @font-face {
                font-family: "Brand Display";
                src: local("Brand Display"),
                     url("fonts/brand.woff2") format("woff2"),
                     url(data:font/ttf;base64,AAAA) format("truetype");
                font-weight: 400 700;
                font-style: italic;
                font-display: swap;
            }
            @media print {
                @font-face {
                    font-family: PrintMono;
                    src: url('mono.otf') format(opentype);
                    font-weight: bold;
                }
            }
        "#;
        let sheet = parse_stylesheet(css);
        assert_eq!(sheet.font_faces.len(), 2);

        let f0 = &sheet.font_faces[0];
        assert_eq!(f0.family, "Brand Display");
        assert_eq!(f0.weight, Some((400, 700)));
        assert_eq!(f0.style, Some(FontStyle::Italic));
        assert_eq!(
            f0.sources,
            vec![
                FontFaceSrc::Local(String::from("Brand Display")),
                FontFaceSrc::Url {
                    url: String::from("fonts/brand.woff2"),
                    format: Some(String::from("woff2")),
                },
                FontFaceSrc::Url {
                    url: String::from("data:font/ttf;base64,AAAA"),
                    format: Some(String::from("truetype")),
                },
            ]
        );

        let f1 = &sheet.font_faces[1];
        assert_eq!(f1.family, "PrintMono");
        assert_eq!(f1.weight, Some((700, 700)));
        assert_eq!(f1.sources.len(), 1);
    }
}
