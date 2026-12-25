//! `cssparser`-based stylesheet, `@page`, `@media`, and inline declaration parser.

use std::sync::Arc;

use cssparser::{
    AtRuleParser, BasicParseErrorKind, CowRcStr, DeclarationParser, ParseError, Parser,
    ParserInput, ParserState, QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser,
    StyleSheetParser, Token, parse_important,
};

use crate::modern::{
    BoxDecorationBreak, ColumnCount, ColumnFill, ColumnSpan, FontFeatureSetting,
    FontVariantNumeric, FontVariationSetting, Hyphens, MixBlendMode, PageMarks, RawClipPath,
    RawColumnWidth, RawColumnsShorthand, RawPageBleed, RawTextShadow, TextOverflow,
    parse_box_decoration_break, parse_clip_path, parse_column_count, parse_column_fill,
    parse_column_span, parse_column_width, parse_columns_shorthand, parse_font_feature_settings,
    parse_font_variant_numeric, parse_font_variation_settings, parse_hyphens, parse_mix_blend_mode,
    parse_page_bleed, parse_page_marks, parse_text_overflow, parse_text_shadow, parse_word_spacing,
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

/// Maximum recursion depth for CSS Nesting and nested `@media` / `@supports` / `@layer` blocks.
const MAX_NESTING_DEPTH: usize = 32;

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

/// A parsed CSS stylesheet containing style rules, `@page` rules, `@font-face` rules,
/// and declared `@layer` cascade layer names in source order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stylesheet {
    pub rules: Vec<StyleRule>,
    pub page_rules: Vec<PageRule>,
    pub font_faces: Vec<FontFaceRule>,
    pub layers: Vec<String>,
    next_anon_layer: usize,
}

/// A qualified CSS style rule (`selector, ... { declarations }`).
#[derive(Debug, Clone, PartialEq)]
pub struct StyleRule {
    pub selectors: Vec<Selector>,
    pub declarations: Vec<Declaration>,
    /// Optional cascade layer path (e.g. `"base"` or `"framework.reset"`). `None` means unlayered.
    pub layer: Option<String>,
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

/// A parsed `@page` rule with selectors, page geometry, pre-press descriptors,
/// page-context declarations, margin boxes, and optional `@footnote` area declarations.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageRule {
    pub selectors: Vec<PageSelector>,
    pub size: Option<PageSize>,
    pub margin_top: Option<Length>,
    pub margin_right: Option<Length>,
    pub margin_bottom: Option<Length>,
    pub margin_left: Option<Length>,
    pub bleed: Option<RawPageBleed>,
    pub marks: Option<PageMarks>,
    pub layer: Option<String>,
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
    // v0.3.0 properties:
    ColumnCount(ColumnCount),
    ColumnWidth(RawColumnWidth),
    Columns(RawColumnsShorthand),
    ColumnRule(BorderShorthand),
    ColumnRuleWidth(Length),
    ColumnRuleStyle(BorderStyle),
    ColumnRuleColor(ColorValue),
    ColumnSpan(ColumnSpan),
    ColumnFill(ColumnFill),
    Hyphens(Hyphens),
    FontFeatureSettings(Vec<FontFeatureSetting>),
    FontVariantNumeric(FontVariantNumeric),
    WordSpacing(Length),
    BoxDecorationBreak(BoxDecorationBreak),
    TextOverflow(TextOverflow),
    Outline(BorderShorthand),
    OutlineWidth(Length),
    OutlineStyle(BorderStyle),
    OutlineColor(ColorValue),
    OutlineOffset(Length),
    ClipPath(RawClipPath),
    // v0.4.0 properties:
    MixBlendMode(MixBlendMode),
    TextShadow(Vec<RawTextShadow>),
    FontVariationSettings(Vec<FontVariationSetting>),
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
    parse_top_level_rules(&mut parser, sheet, None, 0);
}

/// Parses an HTML inline `style="..."` attribute into a list of [`Declaration`]s.
#[must_use]
pub fn parse_inline_declarations(style_attr: &str) -> Vec<Declaration> {
    let mut input = ParserInput::new(style_attr);
    let mut parser = Parser::new(&mut input);
    parse_declaration_block(&mut parser)
}

fn register_layer(layers: &mut Vec<String>, prefix: Option<&str>, raw_name: &str) -> String {
    let full = match prefix {
        Some(p) => format!("{p}.{raw_name}"),
        None => raw_name.to_string(),
    };
    // Ensure every ancestor prefix exists in first-declared order (e.g. `a`, then `a.b`, then `a.b.c`).
    let mut accum = String::new();
    for part in full.split('.') {
        if !accum.is_empty() {
            accum.push('.');
        }
        accum.push_str(part);
        if !layers.iter().any(|existing| existing == &accum) {
            layers.push(accum.clone());
        }
    }
    full
}

fn alloc_anon_layer(
    layers: &mut Vec<String>,
    next_anon_layer: &mut usize,
    prefix: Option<&str>,
) -> String {
    let id = *next_anon_layer;
    *next_anon_layer = next_anon_layer.saturating_add(1);
    let anon = format!("\0anon_{id}");
    register_layer(layers, prefix, &anon)
}

fn parse_layer_name(input: &mut Parser<'_, '_>) -> Result<String, ()> {
    input.skip_whitespace();
    let first = input.expect_ident().map_err(|_| ())?.to_string();
    let mut name = first;
    loop {
        let state = input.state();
        if let Ok(Token::Delim('.')) = input.next_including_whitespace() {
            match input.next_including_whitespace() {
                Ok(Token::Ident(seg)) => {
                    name.push('.');
                    name.push_str(seg);
                }
                _ => return Err(()),
            }
        } else {
            input.reset(&state);
            break;
        }
    }
    Ok(name)
}

fn parse_layer_prelude(input: &mut Parser<'_, '_>) -> Result<AtRulePrelude, ()> {
    input.skip_whitespace();
    if input.is_exhausted() {
        return Ok(AtRulePrelude::LayerBlockAnon);
    }
    let first = parse_layer_name(input)?;
    input.skip_whitespace();
    if input.is_exhausted() {
        return Ok(AtRulePrelude::LayerSingle(first));
    }
    let mut names = vec![first];
    while input.try_parse(Parser::expect_comma).is_ok() {
        names.push(parse_layer_name(input)?);
    }
    input.skip_whitespace();
    if !input.is_exhausted() {
        return Err(());
    }
    Ok(AtRulePrelude::LayerStmt(names))
}

fn parse_supports_condition(input: &mut Parser<'_, '_>, depth: usize) -> bool {
    if depth >= MAX_NESTING_DEPTH {
        return false;
    }
    input.skip_whitespace();
    if input.try_parse(|p| p.expect_ident_matching("not")).is_ok() {
        let val = parse_supports_in_parens(input, depth + 1);
        input.skip_whitespace();
        if !input.is_exhausted() {
            return false;
        }
        return val.is_some_and(|b| !b);
    }

    let Some(mut acc) = parse_supports_in_parens(input, depth + 1) else {
        return false;
    };
    let mut op_kind: Option<bool> = None; // Some(true) = and, Some(false) = or
    loop {
        input.skip_whitespace();
        if input.is_exhausted() {
            break;
        }
        let is_and = if input.try_parse(|p| p.expect_ident_matching("and")).is_ok() {
            true
        } else if input.try_parse(|p| p.expect_ident_matching("or")).is_ok() {
            false
        } else {
            return false;
        };
        if let Some(prev) = op_kind
            && prev != is_and
        {
            // Mixing `and` and `or` without parentheses is invalid per CSS Conditional 3.
            return false;
        }
        op_kind = Some(is_and);
        let Some(rhs) = parse_supports_in_parens(input, depth + 1) else {
            return false;
        };
        acc = if is_and { acc && rhs } else { acc || rhs };
    }
    acc
}

fn parse_supports_in_parens(input: &mut Parser<'_, '_>, depth: usize) -> Option<bool> {
    if depth >= MAX_NESTING_DEPTH {
        return None;
    }
    input.skip_whitespace();
    let token = input.next().ok()?.clone();
    match token {
        Token::ParenthesisBlock => input
            .parse_nested_block(|nested| {
                nested.skip_whitespace();
                // Try parenthesized condition (`not ...`, nested `(...)`, etc.) first.
                let state = nested.state();
                let starts_with_cond = matches!(nested.next(), Ok(Token::ParenthesisBlock)) || {
                    nested.reset(&state);
                    nested.try_parse(|p| p.expect_ident_matching("not")).is_ok()
                };
                nested.reset(&state);
                let result = if starts_with_cond {
                    parse_supports_condition(nested, depth + 1)
                } else {
                    supports_declaration(nested)
                };
                // `cssparser::parse_nested_block` treats unconsumed tokens as an error,
                // so drain the block so failed declarations evaluate to `Some(false)`.
                while nested.next().is_ok() {}
                Ok::<bool, ParseError<'_, ()>>(result)
            })
            .ok(),
        _ => None,
    }
}

fn supports_declaration(input: &mut Parser<'_, '_>) -> bool {
    input.skip_whitespace();
    let Ok(prop_name) = input.expect_ident_cloned() else {
        return false;
    };
    if input.expect_colon().is_err() {
        return false;
    }
    input.skip_whitespace();
    if input.is_exhausted() {
        return false;
    }
    if prop_name.starts_with("--") {
        while input.next().is_ok() {}
        return true;
    }
    let lower = prop_name.to_ascii_lowercase();
    if parser_contains_var(input) {
        while input.next().is_ok() {}
        return is_supported_property_name(&lower);
    }
    let ok = parse_property(&lower, input).is_ok();
    input.skip_whitespace();
    ok && input.is_exhausted()
}

fn parse_top_level_rules(
    parser: &mut Parser<'_, '_>,
    sheet: &mut Stylesheet,
    layer_prefix: Option<&str>,
    depth: usize,
) {
    if depth >= MAX_NESTING_DEPTH {
        return;
    }
    let mut rule_parser = TopLevelRuleParser {
        layer_prefix,
        layers: &mut sheet.layers,
        next_anon_layer: &mut sheet.next_anon_layer,
        depth,
    };
    let iter = StyleSheetParser::new(parser, &mut rule_parser);
    for parsed in iter.flatten() {
        match parsed {
            TopLevelRule::Empty => {}
            TopLevelRule::StyleRules(rules) => sheet.rules.extend(rules),
            TopLevelRule::Page(page) => sheet.page_rules.push(page),
            TopLevelRule::FontFace(ff) => {
                if !ff.family.is_empty() && !ff.sources.is_empty() {
                    sheet.font_faces.push(ff);
                }
            }
            TopLevelRule::NestedSheet(nested) => {
                sheet.rules.extend(nested.rules);
                sheet.page_rules.extend(nested.page_rules);
                sheet.font_faces.extend(nested.font_faces);
            }
        }
    }
}

enum TopLevelRule {
    Empty,
    StyleRules(Vec<StyleRule>),
    Page(PageRule),
    FontFace(FontFaceRule),
    NestedSheet(Stylesheet),
}

enum AtRulePrelude {
    Page(Vec<PageSelector>),
    FontFace,
    Media { matches_print: bool },
    Supports { matches: bool },
    LayerStmt(Vec<String>),
    LayerSingle(String),
    LayerBlockAnon,
}

struct TopLevelRuleParser<'a> {
    layer_prefix: Option<&'a str>,
    layers: &'a mut Vec<String>,
    next_anon_layer: &'a mut usize,
    depth: usize,
}

impl<'i> QualifiedRuleParser<'i> for TopLevelRuleParser<'_> {
    type Prelude = (Vec<Selector>, String);
    type QualifiedRule = TopLevelRule;
    type Error = ();

    fn parse_prelude<'t>(
        &mut self,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        let start = input.position();
        let selectors = parse_selector_list(input).map_err(|_| input.new_custom_error(()))?;
        let raw = input.slice_from(start).trim().to_string();
        Ok((selectors, raw))
    }

    fn parse_block<'t>(
        &mut self,
        (selectors, raw): Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::QualifiedRule, ParseError<'i, Self::Error>> {
        let mut rules = Vec::new();
        parse_style_body(
            input,
            &selectors,
            &raw,
            self.layer_prefix,
            self.layers,
            self.next_anon_layer,
            self.depth,
            &mut rules,
        );
        Ok(TopLevelRule::StyleRules(rules))
    }
}

impl<'i> AtRuleParser<'i> for TopLevelRuleParser<'_> {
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
        } else if name.eq_ignore_ascii_case("supports") {
            let matches = parse_supports_condition(input, self.depth);
            while input.next().is_ok() {}
            Ok(AtRulePrelude::Supports { matches })
        } else if name.eq_ignore_ascii_case("layer") {
            parse_layer_prelude(input).map_err(|()| input.new_custom_error(()))
        } else {
            Err(input.new_error(BasicParseErrorKind::AtRuleInvalid(name)))
        }
    }

    fn rule_without_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
    ) -> Result<Self::AtRule, ()> {
        match prelude {
            AtRulePrelude::LayerStmt(names) => {
                for name in names {
                    let _ = register_layer(self.layers, self.layer_prefix, &name);
                }
                Ok(TopLevelRule::Empty)
            }
            AtRulePrelude::LayerSingle(name) => {
                let _ = register_layer(self.layers, self.layer_prefix, &name);
                Ok(TopLevelRule::Empty)
            }
            _ => Err(()),
        }
    }

    #[allow(clippy::too_many_lines)]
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
                    layer: self.layer_prefix.map(ToString::to_string),
                    ..PageRule::default()
                };
                let mut decl_parser = PageBodyParser;
                let iter = RuleBodyParser::new(input, &mut decl_parser);
                for item in iter.flatten() {
                    let shadow_var = |decls: &mut Vec<Declaration>, names: &[&str]| {
                        decls.retain(|d| {
                            !matches!(&d.property, Property::DeferredVar { name, .. } if names.contains(&name.as_str()))
                        });
                    };
                    match item {
                        PageDescriptor::Size(size) => {
                            shadow_var(&mut page_rule.declarations, &["size"]);
                            page_rule.size = Some(size);
                        }
                        PageDescriptor::Margin(box_len) => {
                            shadow_var(
                                &mut page_rule.declarations,
                                &[
                                    "margin",
                                    "margin-top",
                                    "margin-right",
                                    "margin-bottom",
                                    "margin-left",
                                ],
                            );
                            page_rule.margin_top = Some(box_len.top);
                            page_rule.margin_right = Some(box_len.right);
                            page_rule.margin_bottom = Some(box_len.bottom);
                            page_rule.margin_left = Some(box_len.left);
                        }
                        PageDescriptor::MarginTop(v) => {
                            shadow_var(&mut page_rule.declarations, &["margin-top"]);
                            page_rule.margin_top = Some(v);
                        }
                        PageDescriptor::MarginRight(v) => {
                            shadow_var(&mut page_rule.declarations, &["margin-right"]);
                            page_rule.margin_right = Some(v);
                        }
                        PageDescriptor::MarginBottom(v) => {
                            shadow_var(&mut page_rule.declarations, &["margin-bottom"]);
                            page_rule.margin_bottom = Some(v);
                        }
                        PageDescriptor::MarginLeft(v) => {
                            shadow_var(&mut page_rule.declarations, &["margin-left"]);
                            page_rule.margin_left = Some(v);
                        }
                        PageDescriptor::Bleed(b) => {
                            shadow_var(&mut page_rule.declarations, &["bleed"]);
                            page_rule.bleed = Some(b);
                        }
                        PageDescriptor::Marks(m) => {
                            shadow_var(&mut page_rule.declarations, &["marks"]);
                            page_rule.marks = Some(m);
                        }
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
                    let mut tmp = Stylesheet {
                        layers: std::mem::take(self.layers),
                        next_anon_layer: *self.next_anon_layer,
                        ..Stylesheet::default()
                    };
                    parse_top_level_rules(input, &mut tmp, self.layer_prefix, self.depth + 1);
                    *self.layers = tmp.layers;
                    *self.next_anon_layer = tmp.next_anon_layer;
                    nested.rules = tmp.rules;
                    nested.page_rules = tmp.page_rules;
                    nested.font_faces = tmp.font_faces;
                }
                Ok(TopLevelRule::NestedSheet(nested))
            }
            AtRulePrelude::Supports { matches } => {
                let mut nested = Stylesheet::default();
                if matches {
                    let mut tmp = Stylesheet {
                        layers: std::mem::take(self.layers),
                        next_anon_layer: *self.next_anon_layer,
                        ..Stylesheet::default()
                    };
                    parse_top_level_rules(input, &mut tmp, self.layer_prefix, self.depth + 1);
                    *self.layers = tmp.layers;
                    *self.next_anon_layer = tmp.next_anon_layer;
                    nested.rules = tmp.rules;
                    nested.page_rules = tmp.page_rules;
                    nested.font_faces = tmp.font_faces;
                }
                Ok(TopLevelRule::NestedSheet(nested))
            }
            AtRulePrelude::LayerSingle(name) => {
                let full_layer = register_layer(self.layers, self.layer_prefix, &name);
                let mut tmp = Stylesheet {
                    layers: std::mem::take(self.layers),
                    next_anon_layer: *self.next_anon_layer,
                    ..Stylesheet::default()
                };
                parse_top_level_rules(input, &mut tmp, Some(&full_layer), self.depth + 1);
                *self.layers = tmp.layers;
                *self.next_anon_layer = tmp.next_anon_layer;
                Ok(TopLevelRule::NestedSheet(Stylesheet {
                    rules: tmp.rules,
                    page_rules: tmp.page_rules,
                    font_faces: tmp.font_faces,
                    layers: Vec::new(),
                    next_anon_layer: 0,
                }))
            }
            AtRulePrelude::LayerBlockAnon => {
                let full_layer =
                    alloc_anon_layer(self.layers, self.next_anon_layer, self.layer_prefix);
                let mut tmp = Stylesheet {
                    layers: std::mem::take(self.layers),
                    next_anon_layer: *self.next_anon_layer,
                    ..Stylesheet::default()
                };
                parse_top_level_rules(input, &mut tmp, Some(&full_layer), self.depth + 1);
                *self.layers = tmp.layers;
                *self.next_anon_layer = tmp.next_anon_layer;
                Ok(TopLevelRule::NestedSheet(Stylesheet {
                    rules: tmp.rules,
                    page_rules: tmp.page_rules,
                    font_faces: tmp.font_faces,
                    layers: Vec::new(),
                    next_anon_layer: 0,
                }))
            }
            AtRulePrelude::LayerStmt(_) => Err(input.new_custom_error(())),
        }
    }
}

/// Builds the CSS Nesting `&` replacement reference for a parent rule.
///
/// Always wraps in `:is(...)` per CSS Nesting Level 1 so single-tag parents
/// never glue into invalid compounds (e.g. `div { .active& {} }` -> `.active:is(div)`).
fn build_parent_ref(parent_selectors: &[Selector], parent_raw: &str) -> String {
    let trimmed = parent_raw.trim();
    if parent_selectors.iter().any(|s| s.pseudo_element.is_some()) {
        // Per CSS Nesting, `&` does not match pseudo-elements.
        let parts = split_top_level_selectors(trimmed);
        let kept: Vec<&str> = parts
            .into_iter()
            .zip(parent_selectors.iter())
            .filter_map(|(raw, sel)| sel.pseudo_element.is_none().then_some(raw))
            .collect();
        format!(":is({})", kept.join(", "))
    } else {
        format!(":is({trimmed})")
    }
}

fn split_top_level_selectors(raw: &str) -> Vec<&str> {
    let mut input = ParserInput::new(raw);
    let mut parser = Parser::new(&mut input);
    let mut items = Vec::new();
    loop {
        parser.skip_whitespace();
        if parser.is_exhausted() {
            break;
        }
        let start = parser.position();
        let mut comma_end = None;
        while let Ok(tok) = parser.next() {
            if matches!(tok, Token::Comma) {
                comma_end = Some(parser.position());
                break;
            }
        }
        let end = comma_end.unwrap_or_else(|| parser.position());
        let slice = parser.slice(start..end).trim_end_matches(',').trim();
        if !slice.is_empty() {
            items.push(slice);
        }
    }
    items
}

fn substitute_nesting_selector(
    raw: &str,
    parent_ref: &str,
    depth: usize,
) -> Option<(String, bool)> {
    if depth >= MAX_NESTING_DEPTH {
        return None;
    }
    let mut input = ParserInput::new(raw);
    let mut parser = Parser::new(&mut input);
    let mut out = String::with_capacity(raw.len());
    let mut had_ampersand = false;
    let mut copied_until = parser.position();

    loop {
        let before = parser.position();
        let Ok(token) = parser.next_including_whitespace_and_comments().cloned() else {
            break;
        };
        match token {
            Token::Delim('&') => {
                out.push_str(parser.slice(copied_until..before));
                out.push_str(parent_ref);
                copied_until = parser.position();
                had_ampersand = true;
            }
            Token::Function(_) => {
                let after_open = parser.position();
                let open_str = parser.slice(before..after_open).to_string();
                let inner_raw = parser
                    .parse_nested_block(|nested| {
                        let inner_start = nested.position();
                        while nested.next_including_whitespace_and_comments().is_ok() {}
                        Ok::<_, ParseError<'_, ()>>(nested.slice_from(inner_start).to_string())
                    })
                    .unwrap_or_default();
                let (sub, nested_had) =
                    substitute_nesting_selector(&inner_raw, parent_ref, depth + 1)?;
                if nested_had {
                    out.push_str(parser.slice(copied_until..before));
                    out.push_str(&open_str);
                    out.push_str(&sub);
                    out.push(')');
                    copied_until = parser.position();
                    had_ampersand = true;
                }
            }
            Token::ParenthesisBlock | Token::SquareBracketBlock => {
                let (open_ch, close_ch) = match token {
                    Token::ParenthesisBlock => ("(", ")"),
                    Token::SquareBracketBlock => ("[", "]"),
                    _ => unreachable!(),
                };
                let inner_raw = parser
                    .parse_nested_block(|nested| {
                        let inner_start = nested.position();
                        while nested.next_including_whitespace_and_comments().is_ok() {}
                        Ok::<_, ParseError<'_, ()>>(nested.slice_from(inner_start).to_string())
                    })
                    .unwrap_or_default();
                let (sub, nested_had) =
                    substitute_nesting_selector(&inner_raw, parent_ref, depth + 1)?;
                if nested_had {
                    out.push_str(parser.slice(copied_until..before));
                    out.push_str(open_ch);
                    out.push_str(&sub);
                    out.push_str(close_ch);
                    copied_until = parser.position();
                    had_ampersand = true;
                }
            }
            _ => {}
        }
    }
    out.push_str(parser.slice_from(copied_until));
    Some((out, had_ampersand))
}

fn resolve_nested_selector_list(
    raw_child_list: &str,
    parent_selectors: &[Selector],
    parent_raw: &str,
) -> Option<(Vec<Selector>, String)> {
    let parent_ref = build_parent_ref(parent_selectors, parent_raw);
    let parts = split_top_level_selectors(raw_child_list);
    if parts.is_empty() {
        return None;
    }
    let mut resolved_parts = Vec::with_capacity(parts.len());
    let mut selectors = Vec::with_capacity(parts.len());
    for part in parts {
        let (substituted, had_amp) = substitute_nesting_selector(part, &parent_ref, 0)?;
        let full = if had_amp {
            substituted
        } else {
            format!("{parent_ref} {part}")
        };
        let parsed = {
            let mut p_in = ParserInput::new(&full);
            let mut p = Parser::new(&mut p_in);
            let parsed = parse_selector_list(&mut p).ok()?;
            p.skip_whitespace();
            if !p.is_exhausted() {
                return None;
            }
            parsed
        };
        selectors.extend(parsed);
        resolved_parts.push(full);
    }
    Some((selectors, resolved_parts.join(", ")))
}

#[allow(clippy::too_many_arguments)]
fn parse_style_body(
    input: &mut Parser<'_, '_>,
    parent_selectors: &[Selector],
    parent_raw: &str,
    layer_prefix: Option<&str>,
    layers: &mut Vec<String>,
    next_anon_layer: &mut usize,
    depth: usize,
    out: &mut Vec<StyleRule>,
) {
    if depth >= MAX_NESTING_DEPTH {
        return;
    }
    let mut current_decls = Vec::new();
    let mut saw_nested = false;
    let mut body_parser = StyleBodyParser {
        parent_selectors,
        parent_raw,
        layer_prefix,
        layers,
        next_anon_layer,
        depth,
    };
    let iter = RuleBodyParser::new(input, &mut body_parser);
    for item in iter.flatten() {
        match item {
            StyleBodyItem::Empty => {}
            StyleBodyItem::Decl(decl) => current_decls.push(decl),
            StyleBodyItem::NestedRules(nested_rules) => {
                saw_nested = true;
                if !current_decls.is_empty() {
                    out.push(StyleRule {
                        selectors: parent_selectors.to_vec(),
                        declarations: std::mem::take(&mut current_decls),
                        layer: layer_prefix.map(ToString::to_string),
                    });
                }
                out.extend(nested_rules);
            }
        }
    }
    if !current_decls.is_empty() || !saw_nested {
        out.push(StyleRule {
            selectors: parent_selectors.to_vec(),
            declarations: current_decls,
            layer: layer_prefix.map(ToString::to_string),
        });
    }
}

enum StyleBodyItem {
    Empty,
    Decl(Declaration),
    NestedRules(Vec<StyleRule>),
}

enum NestedAtPrelude {
    Media { matches_print: bool },
    Supports { matches: bool },
    LayerStmt(Vec<String>),
    LayerSingle(String),
    LayerBlockAnon,
}

struct StyleBodyParser<'a> {
    parent_selectors: &'a [Selector],
    parent_raw: &'a str,
    layer_prefix: Option<&'a str>,
    layers: &'a mut Vec<String>,
    next_anon_layer: &'a mut usize,
    depth: usize,
}

impl<'i> DeclarationParser<'i> for StyleBodyParser<'_> {
    type Declaration = StyleBodyItem;
    type Error = ();

    fn parse_value<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
        declaration_start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<'i, Self::Error>> {
        StyleDeclarationParser
            .parse_value(name, input, declaration_start)
            .map(StyleBodyItem::Decl)
    }
}

impl<'i> QualifiedRuleParser<'i> for StyleBodyParser<'_> {
    type Prelude = String;
    type QualifiedRule = StyleBodyItem;
    type Error = ();

    fn parse_prelude<'t>(
        &mut self,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        let start = input.position();
        while input.next_including_whitespace_and_comments().is_ok() {}
        let raw = input.slice_from(start).trim().to_string();
        if raw.is_empty() {
            return Err(input.new_custom_error(()));
        }
        Ok(raw)
    }

    fn parse_block<'t>(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::QualifiedRule, ParseError<'i, Self::Error>> {
        let Some((child_selectors, child_raw)) =
            resolve_nested_selector_list(&prelude, self.parent_selectors, self.parent_raw)
        else {
            return Ok(StyleBodyItem::Empty);
        };
        let mut nested_rules = Vec::new();
        parse_style_body(
            input,
            &child_selectors,
            &child_raw,
            self.layer_prefix,
            self.layers,
            self.next_anon_layer,
            self.depth + 1,
            &mut nested_rules,
        );
        Ok(StyleBodyItem::NestedRules(nested_rules))
    }
}

impl<'i> AtRuleParser<'i> for StyleBodyParser<'_> {
    type Prelude = NestedAtPrelude;
    type AtRule = StyleBodyItem;
    type Error = ();

    fn parse_prelude<'t>(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::Prelude, ParseError<'i, Self::Error>> {
        if name.eq_ignore_ascii_case("media") {
            let matches_print = parse_media_matches_print(input);
            Ok(NestedAtPrelude::Media { matches_print })
        } else if name.eq_ignore_ascii_case("supports") {
            let matches = parse_supports_condition(input, self.depth);
            while input.next().is_ok() {}
            Ok(NestedAtPrelude::Supports { matches })
        } else if name.eq_ignore_ascii_case("layer") {
            match parse_layer_prelude(input).map_err(|()| input.new_custom_error(()))? {
                AtRulePrelude::LayerStmt(names) => Ok(NestedAtPrelude::LayerStmt(names)),
                AtRulePrelude::LayerSingle(n) => Ok(NestedAtPrelude::LayerSingle(n)),
                AtRulePrelude::LayerBlockAnon => Ok(NestedAtPrelude::LayerBlockAnon),
                _ => Err(input.new_custom_error(())),
            }
        } else {
            Err(input.new_error(BasicParseErrorKind::AtRuleInvalid(name)))
        }
    }

    fn rule_without_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
    ) -> Result<Self::AtRule, ()> {
        match prelude {
            NestedAtPrelude::LayerStmt(names) => {
                for n in names {
                    let _ = register_layer(self.layers, self.layer_prefix, &n);
                }
                Ok(StyleBodyItem::Empty)
            }
            NestedAtPrelude::LayerSingle(n) => {
                let _ = register_layer(self.layers, self.layer_prefix, &n);
                Ok(StyleBodyItem::Empty)
            }
            _ => Err(()),
        }
    }

    fn parse_block<'t>(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i, 't>,
    ) -> Result<Self::AtRule, ParseError<'i, Self::Error>> {
        let (active, next_layer) = match prelude {
            NestedAtPrelude::Media { matches_print } => {
                (matches_print, self.layer_prefix.map(ToString::to_string))
            }
            NestedAtPrelude::Supports { matches } => {
                (matches, self.layer_prefix.map(ToString::to_string))
            }
            NestedAtPrelude::LayerSingle(n) => (
                true,
                Some(register_layer(self.layers, self.layer_prefix, &n)),
            ),
            NestedAtPrelude::LayerBlockAnon => (
                true,
                Some(alloc_anon_layer(
                    self.layers,
                    self.next_anon_layer,
                    self.layer_prefix,
                )),
            ),
            NestedAtPrelude::LayerStmt(_) => return Err(input.new_custom_error(())),
        };
        let mut nested_rules = Vec::new();
        if active {
            parse_style_body(
                input,
                self.parent_selectors,
                self.parent_raw,
                next_layer.as_deref(),
                self.layers,
                self.next_anon_layer,
                self.depth + 1,
                &mut nested_rules,
            );
        }
        Ok(StyleBodyItem::NestedRules(nested_rules))
    }
}

impl RuleBodyItemParser<'_, StyleBodyItem, ()> for StyleBodyParser<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        true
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
        if name.eq_ignore_ascii_case("layer") {
            // Only statement `@layer a, b;` (without block) may precede `@import`.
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
    Bleed(RawPageBleed),
    Marks(PageMarks),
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
        } else if name.eq_ignore_ascii_case("bleed") {
            PageDescriptor::Bleed(parse_page_bleed(input).map_err(|_| input.new_custom_error(()))?)
        } else if name.eq_ignore_ascii_case("marks") {
            PageDescriptor::Marks(parse_page_marks(input).map_err(|_| input.new_custom_error(()))?)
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
        "bookmark-level" | "-weasy-bookmark-level" => {
            parse_bookmark_level(input).map(Property::BookmarkLevel)
        }
        "bookmark-label" | "-weasy-bookmark-label" => {
            parse_bookmark_label(input).map(Property::BookmarkLabel)
        }
        "bookmark-state" | "-weasy-bookmark-state" => {
            parse_bookmark_state(input).map(Property::BookmarkState)
        }
        "counter-reset" => parse_counter_ops(input, 0).map(Property::CounterReset),
        "counter-increment" => parse_counter_ops(input, 1).map(Property::CounterIncrement),
        "break-before" | "page-break-before" => parse_break_rule(input).map(Property::BreakBefore),
        "break-after" | "page-break-after" => parse_break_rule(input).map(Property::BreakAfter),
        "break-inside" | "page-break-inside" => parse_break_rule(input).map(Property::BreakInside),
        "orphans" => parse_positive_u16(input).map(Property::Orphans),
        "widows" => parse_positive_u16(input).map(Property::Widows),
        "column-count" => parse_column_count(input).map(Property::ColumnCount),
        "column-width" => parse_column_width(input).map(Property::ColumnWidth),
        "columns" => parse_columns_shorthand(input).map(Property::Columns),
        "column-rule" => parse_border_shorthand(input).map(Property::ColumnRule),
        "column-rule-width" => parse_border_width(input).map(Property::ColumnRuleWidth),
        "column-rule-style" => parse_border_style(input).map(Property::ColumnRuleStyle),
        "column-rule-color" => parse_color(input).map(Property::ColumnRuleColor),
        "column-span" => parse_column_span(input).map(Property::ColumnSpan),
        "column-fill" => parse_column_fill(input).map(Property::ColumnFill),
        "hyphens" => parse_hyphens(input).map(Property::Hyphens),
        "font-feature-settings" => {
            parse_font_feature_settings(input).map(Property::FontFeatureSettings)
        }
        "font-variant-numeric" => {
            parse_font_variant_numeric(input).map(Property::FontVariantNumeric)
        }
        "font-variation-settings" => {
            parse_font_variation_settings(input).map(Property::FontVariationSettings)
        }
        "word-spacing" => parse_word_spacing(input).map(Property::WordSpacing),
        "box-decoration-break" => {
            parse_box_decoration_break(input).map(Property::BoxDecorationBreak)
        }
        "text-overflow" => parse_text_overflow(input).map(Property::TextOverflow),
        "text-shadow" => parse_text_shadow(input).map(Property::TextShadow),
        "mix-blend-mode" => parse_mix_blend_mode(input).map(Property::MixBlendMode),
        "outline" => parse_border_shorthand(input).map(Property::Outline),
        "outline-width" => parse_border_width(input).map(Property::OutlineWidth),
        "outline-style" => parse_border_style(input).map(Property::OutlineStyle),
        "outline-color" => parse_color(input).map(Property::OutlineColor),
        "outline-offset" => parse_length(input).map(Property::OutlineOffset),
        "clip-path" => parse_clip_path(input).map(Property::ClipPath),
        _ => Err(crate::CssParseError),
    }
}

/// Returns `true` if `lower_name` is a CSS property supported by Charta (used for `@supports (prop: var(--x))`).
#[allow(clippy::too_many_lines)]
fn is_supported_property_name(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "display"
            | "box-sizing"
            | "width"
            | "height"
            | "min-width"
            | "max-width"
            | "min-height"
            | "max-height"
            | "aspect-ratio"
            | "color"
            | "background"
            | "background-color"
            | "background-image"
            | "background-size"
            | "background-position"
            | "background-repeat"
            | "box-shadow"
            | "opacity"
            | "visibility"
            | "overflow"
            | "overflow-x"
            | "overflow-y"
            | "transform"
            | "transform-origin"
            | "font-family"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "line-height"
            | "letter-spacing"
            | "direction"
            | "unicode-bidi"
            | "text-align"
            | "text-transform"
            | "text-decoration"
            | "text-decoration-line"
            | "text-decoration-style"
            | "text-decoration-color"
            | "text-decoration-thickness"
            | "white-space"
            | "overflow-wrap"
            | "word-wrap"
            | "word-break"
            | "text-indent"
            | "list-style"
            | "list-style-type"
            | "list-style-position"
            | "list-style-image"
            | "vertical-align"
            | "margin"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-inline-start"
            | "margin-inline-end"
            | "margin-block-start"
            | "margin-block-end"
            | "padding"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-inline-start"
            | "padding-inline-end"
            | "padding-block-start"
            | "padding-block-end"
            | "border"
            | "border-top"
            | "border-right"
            | "border-bottom"
            | "border-left"
            | "border-inline-start"
            | "border-inline-end"
            | "border-width"
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "border-style"
            | "border-top-style"
            | "border-right-style"
            | "border-bottom-style"
            | "border-left-style"
            | "border-color"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "border-radius"
            | "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius"
            | "border-collapse"
            | "border-spacing"
            | "table-layout"
            | "caption-side"
            | "flex-direction"
            | "flex-wrap"
            | "flex-flow"
            | "flex-grow"
            | "flex-shrink"
            | "flex-basis"
            | "flex"
            | "justify-content"
            | "align-items"
            | "align-self"
            | "align-content"
            | "justify-items"
            | "justify-self"
            | "gap"
            | "grid-gap"
            | "row-gap"
            | "grid-row-gap"
            | "column-gap"
            | "grid-column-gap"
            | "order"
            | "grid-template-columns"
            | "grid-template-rows"
            | "grid-auto-columns"
            | "grid-auto-rows"
            | "grid-auto-flow"
            | "grid-column"
            | "grid-column-start"
            | "grid-column-end"
            | "grid-row"
            | "grid-row-start"
            | "grid-row-end"
            | "object-fit"
            | "page"
            | "position"
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "inset"
            | "z-index"
            | "float"
            | "clear"
            | "string-set"
            | "content"
            | "bookmark-level"
            | "bookmark-label"
            | "bookmark-state"
            | "counter-reset"
            | "counter-increment"
            | "break-before"
            | "page-break-before"
            | "break-after"
            | "page-break-after"
            | "break-inside"
            | "page-break-inside"
            | "orphans"
            | "widows"
            | "column-count"
            | "column-width"
            | "columns"
            | "column-rule"
            | "column-rule-width"
            | "column-rule-style"
            | "column-rule-color"
            | "column-span"
            | "column-fill"
            | "hyphens"
            | "font-feature-settings"
            | "font-variant-numeric"
            | "font-variation-settings"
            | "word-spacing"
            | "box-decoration-break"
            | "text-overflow"
            | "text-shadow"
            | "mix-blend-mode"
            | "-weasy-bookmark-level"
            | "-weasy-bookmark-label"
            | "-weasy-bookmark-state"
            | "outline"
            | "outline-width"
            | "outline-style"
            | "outline-color"
            | "outline-offset"
            | "clip-path"
    )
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

    #[test]
    #[allow(clippy::too_many_lines)]
    fn parses_layers_supports_nesting_and_prepress_page_descriptors() {
        let css = r#"
            @layer reset, base, theme;
            @layer base.forms {
                input { color: black; }
            }
            @layer {
                p { margin: 0; }
            }
            @supports (display: grid) and (not (bogus-prop: 1px)) {
                .ok { display: grid; }
            }
            @supports not (bogus-prop: 1px) {
                .not-ok { color: #000; }
            }
            @supports (bogus-prop: 1px) or (color: device-cmyk(0 1 1 0)) {
                .cmyk-ok { color: device-cmyk(0 1 1 0); }
            }
            @supports (display: bogus) or (columns: 2 100pt) {
                .fallback { columns: 2 100pt; }
            }
            @supports (display: grid) and (display: flex) or (display: block) {
                .mixed-invalid { color: red; }
            }
            @supports (color: var(--brand)) {
                .var-ok { color: #112233; }
            }
            @supports (not-real: var(--brand)) {
                .var-bad { color: red; }
            }
            @page {
                size: A4;
                bleed: 3mm;
                marks: crop cross;
            }
            .card {
                color: #111;
                & .title { font-weight: bold; }
                &.active { color: #00f; }
                > p { margin: 4pt; }
                span:first-child { letter-spacing: 0.5pt; }
                span[data-x="&"] { opacity: 0.5; }
                &:not(.disabled) { opacity: 1; }
                @media print {
                    padding: 8pt;
                    .note { font-size: 9pt; }
                }
                @supports (text-overflow: ellipsis) {
                    text-overflow: ellipsis;
                }
                margin-top: 2pt;
            }
        "#;
        let sheet = parse_stylesheet(css);
        assert!(sheet.layers.contains(&String::from("reset")));
        assert!(sheet.layers.contains(&String::from("base")));
        assert!(sheet.layers.contains(&String::from("theme")));
        assert!(sheet.layers.contains(&String::from("base.forms")));
        assert!(sheet.layers.iter().any(|l| l.starts_with("\0anon_")));

        // `@page` pre-press descriptors.
        assert_eq!(sheet.page_rules.len(), 1);
        assert_eq!(
            sheet.page_rules[0].bleed,
            Some(RawPageBleed::Length(Length::Mm(3.0)))
        );
        assert_eq!(
            sheet.page_rules[0].marks,
            Some(PageMarks {
                crop: true,
                cross: true
            })
        );

        // `@supports` filtering.
        let has_class = |cls: &str| {
            sheet.rules.iter().any(|r| {
                r.selectors.iter().any(|s| {
                    s.first.classes.iter().any(|c| c == cls)
                        || s.rest
                            .iter()
                            .any(|(_, c)| c.classes.iter().any(|x| x == cls))
                })
            })
        };
        assert!(has_class("ok"));
        assert!(has_class("not-ok"));
        assert!(has_class("cmyk-ok"));
        assert!(has_class("fallback"));
        assert!(!has_class("mixed-invalid"));
        assert!(has_class("var-ok"));
        assert!(!has_class("var-bad"));

        // CSS nesting desugaring.
        assert!(has_class("title"));
        assert!(has_class("active"));
        assert!(has_class("note"));
        assert!(sheet.rules.iter().any(|r| {
            r.selectors.iter().any(|s| {
                s.rest.len() == 1
                    && s.rest[0].1.tag.as_deref() == Some("span")
                    && s.rest[0]
                        .1
                        .pseudos
                        .contains(&crate::selector::PseudoClass::FirstChild)
            })
        }));
        assert!(sheet.rules.iter().any(|r| {
            r.selectors.iter().any(|s| {
                s.first
                    .pseudos
                    .iter()
                    .any(|p| matches!(p, crate::selector::PseudoClass::Is(_)))
                    && s.first
                        .pseudos
                        .iter()
                        .any(|p| matches!(p, crate::selector::PseudoClass::Not(_)))
            })
        }));
        let active_rule = sheet
            .rules
            .iter()
            .find(|r| {
                r.selectors[0]
                    .first
                    .pseudos
                    .iter()
                    .any(|p| matches!(p, crate::selector::PseudoClass::Is(list) if list[0].first.classes.contains(&String::from("card"))))
                    && r.selectors[0]
                        .first
                        .classes
                        .contains(&String::from("active"))
            })
            .expect("expected :is(.card).active rule");
        assert_eq!(active_rule.declarations.len(), 1);

        // Trailing declaration after nested rules kept as separate rule in source order.
        let last_rule = sheet.rules.last().unwrap();
        assert_eq!(
            last_rule.selectors[0].first.classes,
            vec![String::from("card")]
        );
        assert!(matches!(
            last_rule.declarations[0].property,
            Property::MarginTop(_)
        ));
    }

    #[test]
    fn wraps_single_tag_nesting_parent_in_is_and_bounds_substitution_depth() {
        let css = r"
            div {
                .active& { color: red; }
                #hero& { color: blue; }
                :first-child& { color: green; }
            }
        ";
        let sheet = parse_stylesheet(css);
        assert_eq!(sheet.rules.len(), 3);
        for rule in &sheet.rules {
            let sel = &rule.selectors[0];
            assert!(
                sel.first
                    .pseudos
                    .iter()
                    .any(|p| matches!(p, crate::selector::PseudoClass::Is(list) if list[0].first.tag.as_deref() == Some("div"))),
                "expected :is(div) in nested selector, got {sel:?}"
            );
        }
        assert_eq!(
            sheet.rules[0].selectors[0].first.classes,
            vec![String::from("active")]
        );
        assert_eq!(
            sheet.rules[1].selectors[0].first.id.as_deref(),
            Some("hero")
        );
        assert!(
            sheet.rules[2].selectors[0]
                .first
                .pseudos
                .contains(&crate::selector::PseudoClass::FirstChild)
        );

        let deep = format!(
            "{}&{}",
            ":is(".repeat(MAX_NESTING_DEPTH + 4),
            ")".repeat(MAX_NESTING_DEPTH + 4)
        );
        assert!(substitute_nesting_selector(&deep, ":is(div)", 0).is_none());
    }

    #[test]
    fn supports_extract_import_after_layer_statement() {
        let css = r#"@layer reset, base; @import "print.css" print; body { color: black; }"#;
        assert_eq!(extract_import_urls(css), vec![String::from("print.css")]);
    }
}
