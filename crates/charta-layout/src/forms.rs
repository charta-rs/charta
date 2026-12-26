//! Static print rendering for HTML form controls (`<input>`, `<textarea>`,
//! `<select>`, `<progress>`, `<meter>`, and `<fieldset>`/`<legend>`).
//!
//! Renders crisp vector form widgets using existing [`BlockNode`] / [`FragmentKind::Box`]
//! / [`InlineItem`] primitives while honoring author CSS dimensions, borders,
//! backgrounds, colors, and typography.
//!
//! Decorative widget glyphs (select dropdown indicator, checkbox checkmark, password
//! mask dots) are drawn as pure vector geometry (`clip-path` polygons / rounded boxes)
//! tagged as layout artifacts, so they never depend on font glyph coverage and can
//! never produce a `.notdef` glyph under PDF/UA or PDF/A on any OS font set.

use charta_css::{
    BorderSide, BorderStyle, Borders, BoxSizing, ClipFillRule, ClipPath, Color, ComputedStyle,
    CornerRadii, Display, InsetValue, LengthOrPercent, Overflow, Position, Pt, SizeValue,
    StyleTree, TextAlign, WhiteSpace,
};
use charta_dom::{Document, ElementData, NodeData, NodeId};

use crate::block::{BlockChild, BlockNode};
use crate::inline::{ActiveDecorations, InlineItem};
use crate::media::resolve_background_layers;
use crate::{ArtifactKind, FragmentTag};

/// Tag for purely decorative vector widget geometry (excluded from the PDF/UA structure tree).
const DECORATIVE_TAG: FragmentTag = FragmentTag::Artifact(ArtifactKind::Layout);

/// Upper bound on synthesized password mask dots (keeps fragment counts bounded for hostile input).
const MAX_PASSWORD_DOTS: usize = 256;

/// Builds the style of a filled vector polygon of `width` x `height` points, where `points`
/// are given in unit coordinates (`0.0..=1.0`) relative to the shape's border box.
fn vector_polygon_style(
    width: f32,
    height: f32,
    color: Color,
    points: &[(f32, f32)],
) -> ComputedStyle {
    ComputedStyle {
        display: Display::Block,
        width: SizeValue::Length(Pt(width)),
        height: SizeValue::Length(Pt(height)),
        background_color: color,
        clip_path: ClipPath::Polygon {
            fill_rule: ClipFillRule::NonZero,
            points: points
                .iter()
                .map(|&(x, y)| {
                    (
                        LengthOrPercent::Length(Pt(x * width)),
                        LengthOrPercent::Length(Pt(y * height)),
                    )
                })
                .collect(),
        },
        ..ComputedStyle::default()
    }
}

const DEFAULT_CONTROL_BORDER: Color = Color::rgb(156, 163, 175); // #9ca3af
const DEFAULT_ACCENT: Color = Color::rgb(37, 99, 235); // #2563eb
const DEFAULT_PLACEHOLDER: Color = Color::rgb(156, 163, 175);
const DEFAULT_BUTTON_BG: Color = Color::rgb(243, 244, 246); // #f3f4f6
const DEFAULT_BUTTON_BORDER: Color = Color::rgb(107, 114, 128); // #6b7280
const DEFAULT_TRACK_BG: Color = Color::rgb(229, 231, 235); // #e5e7eb

/// Returns `true` when `tag` is an HTML form control handled by this module.
#[must_use]
pub fn is_form_control_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("input")
        || tag.eq_ignore_ascii_case("textarea")
        || tag.eq_ignore_ascii_case("select")
        || tag.eq_ignore_ascii_case("progress")
        || tag.eq_ignore_ascii_case("meter")
        || tag.eq_ignore_ascii_case("button")
}

/// Builds a print-ready [`BlockNode`] for an HTML form control element, returning
/// `None` for `<input type="hidden">`.
#[must_use]
pub(crate) fn build_form_control(
    doc: &Document,
    style_tree: &StyleTree,
    node_id: NodeId,
    el: &ElementData,
    tag: FragmentTag,
    assets: crate::resources::AssetContext<'_>,
) -> Option<BlockNode> {
    let base_style = style_tree.get(node_id).clone();
    let background_layers = resolve_background_layers(&base_style, assets);
    let lower = el.tag.to_ascii_lowercase();

    let node = match lower.as_str() {
        "input" => build_input(el, base_style, background_layers, tag)?,
        "textarea" => build_textarea(doc, node_id, el, base_style, background_layers, tag),
        "select" => build_select(doc, node_id, base_style, background_layers, tag),
        "progress" => build_progress(el, base_style, background_layers, tag),
        "meter" => build_meter(el, base_style, background_layers, tag),
        "button" => {
            let label = doc.text_content(node_id);
            build_button_node(el, base_style, background_layers, tag, label.trim())
        }
        _ => return None,
    };
    Some(node)
}

/// Applies sensible default print styling to `<fieldset>` when author CSS did not override borders/padding.
pub(crate) fn apply_fieldset_defaults(style: &mut ComputedStyle) {
    if !has_any_border(&style.borders) {
        let side = BorderSide {
            width: Pt(0.75),
            style: BorderStyle::Solid,
            color: DEFAULT_CONTROL_BORDER,
        };
        style.borders = Borders {
            top: side,
            right: side,
            bottom: side,
            left: side,
        };
        if style.border_radius.is_zero() {
            style.border_radius = CornerRadii::uniform(Pt(2.0));
        }
    }
    if style.padding.horizontal().raw() == 0.0 && style.padding.vertical().raw() == 0.0 {
        style.padding.top = Pt(6.0);
        style.padding.right = Pt(10.0);
        style.padding.bottom = Pt(6.0);
        style.padding.left = Pt(10.0);
    }
    if style.margin.top.raw() == 0.0 && style.margin.bottom.raw() == 0.0 {
        style.margin.top = Pt(6.0);
        style.margin.bottom = Pt(6.0);
    }
}

/// Applies sensible default print styling to `<legend>`.
pub(crate) fn apply_legend_defaults(style: &mut ComputedStyle) {
    if style.margin.bottom.raw() == 0.0 {
        style.margin.bottom = Pt(4.0);
    }
    if style.font_weight <= 400 {
        style.font_weight = 600;
    }
}

fn has_any_border(borders: &Borders) -> bool {
    borders.top.style != BorderStyle::None
        || borders.right.style != BorderStyle::None
        || borders.bottom.style != BorderStyle::None
        || borders.left.style != BorderStyle::None
}

fn uniform_border(width: Pt, color: Color) -> Borders {
    let side = BorderSide {
        width,
        style: BorderStyle::Solid,
        color,
    };
    Borders {
        top: side,
        right: side,
        bottom: side,
        left: side,
    }
}

fn make_inline_child(
    text: String,
    style: ComputedStyle,
    tag: FragmentTag,
    preserve_ws: bool,
) -> BlockChild {
    let item = InlineItem::Text {
        text,
        style: style.clone(),
        preserve_whitespace: preserve_ws,
        decorations: ActiveDecorations::default(),
        inline_opacity: 1.0,
        link_href: None,
        struct_node: match tag {
            FragmentTag::Struct(id) => Some(id),
            _ => None,
        },
        link_struct_node: None,
    };
    BlockChild::Inline {
        items: vec![item],
        style,
        tag,
        anchors: Vec::new(),
        string_sets: Vec::new(),
    }
}

fn empty_block(style: ComputedStyle, tag: FragmentTag) -> BlockNode {
    BlockNode {
        id: None,
        tag,
        style,
        background_layers: Vec::new(),
        list_marker: None,
        node_id: None,
        is_hr: false,
        string_sets: Vec::new(),
        bookmark: None,
        children: Vec::new(),
    }
}

fn build_input(
    el: &ElementData,
    style: ComputedStyle,
    background_layers: Vec<crate::ResolvedBackgroundLayer>,
    tag: FragmentTag,
) -> Option<BlockNode> {
    let input_type = el
        .attr("type")
        .map_or("text", str::trim)
        .to_ascii_lowercase();

    match input_type.as_str() {
        "hidden" => None,
        "checkbox" => Some(build_checkbox(el, style, tag)),
        "radio" => Some(build_radio(el, style, tag)),
        "range" => Some(build_range(el, style, background_layers, tag)),
        "submit" => {
            let label = el.attr("value").unwrap_or("Submit");
            Some(build_button_node(el, style, background_layers, tag, label))
        }
        "reset" => {
            let label = el.attr("value").unwrap_or("Reset");
            Some(build_button_node(el, style, background_layers, tag, label))
        }
        "button" => {
            let label = el.attr("value").unwrap_or("");
            Some(build_button_node(el, style, background_layers, tag, label))
        }
        "password" => {
            let mask_len = el.attr("value").map_or(0, |v| v.chars().count());
            Some(build_password_input(
                el,
                style,
                background_layers,
                tag,
                mask_len,
            ))
        }
        _ => {
            // text, email, url, tel, search, number, date, time, etc.
            let val = el.attr("value").unwrap_or("");
            Some(build_text_input(el, style, background_layers, tag, val))
        }
    }
}

fn apply_input_box_defaults(style: &mut ComputedStyle, default_w: f32) {
    style.display = Display::Block;
    style.box_sizing = BoxSizing::BorderBox;
    if matches!(style.width, SizeValue::Auto) {
        style.width = SizeValue::Length(Pt(default_w));
    }
    if !has_any_border(&style.borders) {
        style.borders = uniform_border(Pt(0.75), DEFAULT_CONTROL_BORDER);
    }
    if style.border_radius.is_zero() {
        style.border_radius = CornerRadii::uniform(Pt(2.0));
    }
    if style.background_color.a == 0 {
        style.background_color = Color::WHITE;
    }
    if style.padding.horizontal().raw() == 0.0 && style.padding.vertical().raw() == 0.0 {
        style.padding.top = Pt(2.5);
        style.padding.right = Pt(5.0);
        style.padding.bottom = Pt(2.5);
        style.padding.left = Pt(5.0);
    }
}

fn build_text_input(
    el: &ElementData,
    mut style: ComputedStyle,
    background_layers: Vec<crate::ResolvedBackgroundLayer>,
    tag: FragmentTag,
    value: &str,
) -> BlockNode {
    let default_w = el
        .attr("size")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|&n| n > 0.0)
        .map_or(140.0, |cols| {
            (cols * style.font_size.raw() * 0.6).clamp(32.0, 420.0)
        });
    apply_input_box_defaults(&mut style, default_w);

    let (text, is_placeholder) = if !value.is_empty() {
        (value.to_string(), false)
    } else if let Some(ph) = el.attr("placeholder") {
        (ph.to_string(), true)
    } else {
        (" ".to_string(), false)
    };

    let mut text_style = style.clone();
    text_style.margin = charta_css::Edges::default();
    text_style.padding = charta_css::Edges::default();
    text_style.borders = Borders::default();
    text_style.white_space = WhiteSpace::NoWrap;
    if is_placeholder {
        text_style.color = DEFAULT_PLACEHOLDER;
    }

    BlockNode {
        id: el.id().map(ToString::to_string),
        tag,
        style,
        background_layers,
        list_marker: None,
        node_id: None,
        is_hr: false,
        string_sets: Vec::new(),
        bookmark: None,
        children: vec![make_inline_child(text, text_style, tag, true)],
    }
}

/// Builds a password input whose mask is drawn as vector dots (rounded boxes) rather than
/// `U+2022 BULLET` text, so it never depends on font glyph coverage.
fn build_password_input(
    el: &ElementData,
    style: ComputedStyle,
    background_layers: Vec<crate::ResolvedBackgroundLayer>,
    tag: FragmentTag,
    mask_len: usize,
) -> BlockNode {
    if mask_len == 0 {
        return build_text_input(el, style, background_layers, tag, "");
    }
    // A single space keeps the control's line box height identical to a text input.
    let mut node = build_text_input(el, style, background_layers, tag, " ");
    node.style.position = Position::Relative;
    node.style.overflow_x = Overflow::Hidden;
    node.style.overflow_y = Overflow::Hidden;

    let font_size = node.style.font_size.raw().max(1.0);
    let line_h = font_size * node.style.line_height.max(0.0);
    let dot_d = (font_size * 0.42).max(2.0);
    let step = (font_size * 0.62).max(dot_d + 0.5);
    let pad = node.style.padding;
    let bw = node.style.borders;
    let border_box_w = node.style.width.resolve(Pt(140.0)).map_or(140.0, Pt::raw);
    let content_w = (border_box_w
        - pad.left.raw()
        - pad.right.raw()
        - bw.left.width.raw()
        - bw.right.width.raw())
    .max(step);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "finite, non-negative and clamped to MAX_PASSWORD_DOTS"
    )]
    let fit = ((content_w / step)
        .floor()
        .clamp(1.0, MAX_PASSWORD_DOTS as f32)) as usize;
    let count = mask_len.min(fit);

    let top = pad.top.raw() + ((line_h - dot_d) * 0.5).max(0.0);
    for i in 0..count {
        #[allow(
            clippy::cast_precision_loss,
            reason = "i is bounded by MAX_PASSWORD_DOTS"
        )]
        let left = pad.left.raw() + i as f32 * step + (step - dot_d) * 0.5;
        let dot_style = ComputedStyle {
            display: Display::Block,
            position: Position::Absolute,
            left: InsetValue::Length(Pt(left)),
            top: InsetValue::Length(Pt(top)),
            width: SizeValue::Length(Pt(dot_d)),
            height: SizeValue::Length(Pt(dot_d)),
            background_color: node.style.color,
            border_radius: CornerRadii::uniform(Pt(dot_d * 0.5)),
            ..ComputedStyle::default()
        };
        node.children
            .push(BlockChild::Block(empty_block(dot_style, DECORATIVE_TAG)));
    }
    node
}

fn build_checkbox(el: &ElementData, mut style: ComputedStyle, tag: FragmentTag) -> BlockNode {
    let checked = el.attr("checked").is_some();
    let size = style
        .width
        .resolve(Pt(10.0))
        .map_or(10.0, |p| p.raw().max(6.0));
    style.display = Display::Block;
    style.box_sizing = BoxSizing::BorderBox;
    style.width = SizeValue::Length(Pt(size));
    style.height = SizeValue::Length(Pt(size));
    if !has_any_border(&style.borders) {
        style.borders = uniform_border(
            Pt(0.75),
            if checked {
                DEFAULT_ACCENT
            } else {
                DEFAULT_BUTTON_BORDER
            },
        );
    }
    if style.border_radius.is_zero() {
        style.border_radius = CornerRadii::uniform(Pt(1.5));
    }
    if style.background_color.a == 0 {
        style.background_color = if checked {
            DEFAULT_ACCENT
        } else {
            Color::WHITE
        };
    }
    style.padding = charta_css::Edges::default();

    let children = if checked {
        // Vector checkmark polygon filling the content box (border-box minus borders).
        let border_w = style.borders.left.width.raw() + style.borders.right.width.raw();
        let border_h = style.borders.top.width.raw() + style.borders.bottom.width.raw();
        let inner_w = (size - border_w).max(1.0);
        let inner_h = (size - border_h).max(1.0);
        let check_style = vector_polygon_style(
            inner_w,
            inner_h,
            Color::WHITE,
            &[
                (0.14, 0.52),
                (0.27, 0.39),
                (0.42, 0.54),
                (0.73, 0.23),
                (0.86, 0.36),
                (0.42, 0.80),
            ],
        );
        vec![BlockChild::Block(empty_block(check_style, DECORATIVE_TAG))]
    } else {
        Vec::new()
    };

    BlockNode {
        id: el.id().map(ToString::to_string),
        tag,
        style,
        background_layers: Vec::new(),
        list_marker: None,
        node_id: None,
        is_hr: false,
        string_sets: Vec::new(),
        bookmark: None,
        children,
    }
}

fn build_radio(el: &ElementData, mut style: ComputedStyle, tag: FragmentTag) -> BlockNode {
    let checked = el.attr("checked").is_some();
    let size = style
        .width
        .resolve(Pt(10.0))
        .map_or(10.0, |p| p.raw().max(6.0));
    style.display = Display::Block;
    style.box_sizing = BoxSizing::BorderBox;
    style.width = SizeValue::Length(Pt(size));
    style.height = SizeValue::Length(Pt(size));
    style.border_radius = CornerRadii::uniform(Pt(size * 0.5));
    if !has_any_border(&style.borders) {
        style.borders = uniform_border(
            Pt(0.75),
            if checked {
                DEFAULT_ACCENT
            } else {
                DEFAULT_BUTTON_BORDER
            },
        );
    }
    if style.background_color.a == 0 {
        style.background_color = Color::WHITE;
    }

    let children = if checked {
        let inset = (size * 0.2).max(1.5);
        let dot_d = (size - 1.5 - inset * 2.0).max(3.0);
        style.padding = charta_css::Edges::uniform(Pt(inset));
        let dot_style = ComputedStyle {
            width: SizeValue::Length(Pt(dot_d)),
            height: SizeValue::Length(Pt(dot_d)),
            background_color: DEFAULT_ACCENT,
            border_radius: CornerRadii::uniform(Pt(dot_d * 0.5)),
            ..ComputedStyle::default()
        };
        vec![BlockChild::Block(empty_block(dot_style, DECORATIVE_TAG))]
    } else {
        style.padding = charta_css::Edges::default();
        Vec::new()
    };

    BlockNode {
        id: el.id().map(ToString::to_string),
        tag,
        style,
        background_layers: Vec::new(),
        list_marker: None,
        node_id: None,
        is_hr: false,
        string_sets: Vec::new(),
        bookmark: None,
        children,
    }
}

fn build_button_node(
    el: &ElementData,
    mut style: ComputedStyle,
    background_layers: Vec<crate::ResolvedBackgroundLayer>,
    tag: FragmentTag,
    label: &str,
) -> BlockNode {
    style.display = Display::Block;
    style.box_sizing = BoxSizing::BorderBox;
    if !has_any_border(&style.borders) {
        style.borders = uniform_border(Pt(0.75), DEFAULT_BUTTON_BORDER);
    }
    if style.border_radius.is_zero() {
        style.border_radius = CornerRadii::uniform(Pt(3.0));
    }
    if style.background_color.a == 0 {
        style.background_color = DEFAULT_BUTTON_BG;
    }
    if style.padding.horizontal().raw() == 0.0 && style.padding.vertical().raw() == 0.0 {
        style.padding.top = Pt(2.5);
        style.padding.right = Pt(8.0);
        style.padding.bottom = Pt(2.5);
        style.padding.left = Pt(8.0);
    }
    if matches!(style.width, SizeValue::Auto) {
        let est_w = (label.chars().count() as f32 * style.font_size.raw() * 0.62 + 18.0).max(36.0);
        style.width = SizeValue::Length(Pt(est_w));
    }

    let mut text_style = style.clone();
    text_style.margin = charta_css::Edges::default();
    text_style.padding = charta_css::Edges::default();
    text_style.borders = Borders::default();
    text_style.background_color = Color::TRANSPARENT;
    text_style.text_align = TextAlign::Center;

    let display_label = if label.is_empty() {
        String::from(" ")
    } else {
        label.to_string()
    };

    BlockNode {
        id: el.id().map(ToString::to_string),
        tag,
        style,
        background_layers,
        list_marker: None,
        node_id: None,
        is_hr: false,
        string_sets: Vec::new(),
        bookmark: None,
        children: vec![make_inline_child(display_label, text_style, tag, true)],
    }
}

fn parse_attr_f32(el: &ElementData, name: &str, default: f32) -> f32 {
    el.attr(name)
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

fn compute_ratio(min_raw: f32, max_raw: f32, val_raw: Option<f32>) -> f32 {
    let min = f64::from(min_raw);
    let max = f64::from(max_raw);
    let span = max - min;
    if !span.is_finite() || span <= 0.0 {
        return 0.0;
    }
    let val = val_raw
        .map_or_else(|| f64::midpoint(min, max), f64::from)
        .clamp(min, max);
    ((val - min) / span).clamp(0.0, 1.0) as f32
}

fn build_range(
    el: &ElementData,
    mut style: ComputedStyle,
    background_layers: Vec<crate::ResolvedBackgroundLayer>,
    tag: FragmentTag,
) -> BlockNode {
    let min = parse_attr_f32(el, "min", 0.0);
    let max = parse_attr_f32(el, "max", 100.0);
    let raw_val = el
        .attr("value")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite());
    let ratio = compute_ratio(min, max, raw_val);

    let width = style
        .width
        .resolve(Pt(120.0))
        .map_or(120.0, |p| p.raw().max(24.0));
    let height = 12.0_f32;
    let track_h = 4.0_f32;
    let thumb_d = 8.0_f32;

    style.display = Display::Block;
    style.position = Position::Relative;
    style.width = SizeValue::Length(Pt(width));
    style.height = SizeValue::Length(Pt(height));
    style.padding.top = Pt((height - track_h) * 0.5);

    let track_style = ComputedStyle {
        width: SizeValue::Length(Pt(width)),
        height: SizeValue::Length(Pt(track_h)),
        background_color: DEFAULT_TRACK_BG,
        border_radius: CornerRadii::uniform(Pt(track_h * 0.5)),
        overflow_x: Overflow::Hidden,
        overflow_y: Overflow::Hidden,
        ..ComputedStyle::default()
    };
    let fill_style = ComputedStyle {
        width: SizeValue::Length(Pt(width * ratio)),
        height: SizeValue::Length(Pt(track_h)),
        background_color: DEFAULT_ACCENT,
        border_radius: CornerRadii::uniform(Pt(track_h * 0.5)),
        ..ComputedStyle::default()
    };
    let mut track = empty_block(track_style, tag);
    track
        .children
        .push(BlockChild::Block(empty_block(fill_style, tag)));

    let thumb_left = (ratio * (width - thumb_d)).clamp(0.0, width - thumb_d);
    let thumb_style = ComputedStyle {
        position: Position::Absolute,
        left: InsetValue::Length(Pt(thumb_left)),
        top: InsetValue::Length(Pt((height - thumb_d) * 0.5)),
        width: SizeValue::Length(Pt(thumb_d)),
        height: SizeValue::Length(Pt(thumb_d)),
        background_color: DEFAULT_ACCENT,
        borders: uniform_border(Pt(0.75), Color::WHITE),
        border_radius: CornerRadii::uniform(Pt(thumb_d * 0.5)),
        ..ComputedStyle::default()
    };

    BlockNode {
        id: el.id().map(ToString::to_string),
        tag,
        style,
        background_layers,
        list_marker: None,
        node_id: None,
        is_hr: false,
        string_sets: Vec::new(),
        bookmark: None,
        children: vec![
            BlockChild::Block(track),
            BlockChild::Block(empty_block(thumb_style, tag)),
        ],
    }
}

fn build_textarea(
    doc: &Document,
    node_id: NodeId,
    el: &ElementData,
    mut style: ComputedStyle,
    background_layers: Vec<crate::ResolvedBackgroundLayer>,
    tag: FragmentTag,
) -> BlockNode {
    let cols = el
        .attr("cols")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|&n| n.is_finite() && n > 0.0)
        .unwrap_or(28.0)
        .clamp(1.0, 500.0);
    let rows = el
        .attr("rows")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|&n| n.is_finite() && n > 0.0)
        .unwrap_or(3.0)
        .clamp(1.0, 200.0);

    let default_w = (cols * style.font_size.raw() * 0.6).clamp(80.0, 480.0);
    apply_input_box_defaults(&mut style, default_w);
    if matches!(style.min_height, SizeValue::Auto) && matches!(style.height, SizeValue::Auto) {
        let min_h = (rows * style.font_size.raw() * style.line_height
            + style.padding.vertical().raw()
            + 2.0)
            .clamp(0.0, 10_000.0);
        style.min_height = SizeValue::Length(Pt(min_h));
    }

    let raw_text = doc.text_content(node_id);
    let (text, is_placeholder) = if !raw_text.is_empty() {
        (raw_text, false)
    } else if let Some(ph) = el.attr("placeholder") {
        (ph.to_string(), true)
    } else {
        (String::from(" "), false)
    };

    let mut text_style = style.clone();
    text_style.margin = charta_css::Edges::default();
    text_style.padding = charta_css::Edges::default();
    text_style.borders = Borders::default();
    text_style.background_color = Color::TRANSPARENT;
    text_style.white_space = WhiteSpace::PreWrap;
    if is_placeholder {
        text_style.color = DEFAULT_PLACEHOLDER;
    }

    BlockNode {
        id: el.id().map(ToString::to_string),
        tag,
        style,
        background_layers,
        list_marker: None,
        node_id: None,
        is_hr: false,
        string_sets: Vec::new(),
        bookmark: None,
        children: vec![make_inline_child(text, text_style, tag, true)],
    }
}

fn find_selected_option_text(doc: &Document, select_id: NodeId) -> String {
    let mut first_opt: Option<String> = None;
    for child in doc.descendants(select_id) {
        if child == select_id {
            continue;
        }
        if let NodeData::Element(el) = &doc.get(child).data
            && el.tag.eq_ignore_ascii_case("option")
        {
            let text = doc.text_content(child).trim().to_string();
            if el.attr("selected").is_some() {
                return text;
            }
            if first_opt.is_none() {
                first_opt = Some(text);
            }
        }
    }
    first_opt.unwrap_or_default()
}

fn build_select(
    doc: &Document,
    node_id: NodeId,
    mut style: ComputedStyle,
    background_layers: Vec<crate::ResolvedBackgroundLayer>,
    tag: FragmentTag,
) -> BlockNode {
    apply_input_box_defaults(&mut style, 140.0);
    style.position = Position::Relative;
    style.padding.right = Pt(style.padding.right.raw().max(14.0));

    let selected = find_selected_option_text(doc, node_id);
    let label = if selected.is_empty() {
        String::from(" ")
    } else {
        selected
    };

    let mut text_style = style.clone();
    text_style.margin = charta_css::Edges::default();
    text_style.padding = charta_css::Edges::default();
    text_style.borders = Borders::default();
    text_style.background_color = Color::TRANSPARENT;
    text_style.white_space = WhiteSpace::NoWrap;

    // Draw the dropdown indicator as a pure vector downward triangle (never a font glyph).
    let font_size = style.font_size.raw().max(1.0);
    let tri_w = (font_size * 0.55).clamp(4.0, 8.0);
    let tri_h = (tri_w * 0.6).max(2.5);
    let mut chevron_style = vector_polygon_style(
        tri_w,
        tri_h,
        DEFAULT_BUTTON_BORDER,
        &[(0.0, 0.0), (1.0, 0.0), (0.5, 1.0)],
    );
    chevron_style.position = Position::Absolute;
    chevron_style.right = InsetValue::Length(Pt(4.5));
    chevron_style.top = InsetValue::Length(Pt::ZERO);
    chevron_style.bottom = InsetValue::Length(Pt::ZERO);
    chevron_style.margin_top_auto = true;
    chevron_style.margin_bottom_auto = true;
    let chevron = empty_block(chevron_style, DECORATIVE_TAG);

    BlockNode {
        id: doc
            .element(node_id)
            .and_then(|e| e.id())
            .map(ToString::to_string),
        tag,
        style,
        background_layers,
        list_marker: None,
        node_id: None,
        is_hr: false,
        string_sets: Vec::new(),
        bookmark: None,
        children: vec![
            make_inline_child(label, text_style, tag, true),
            BlockChild::Block(chevron),
        ],
    }
}

fn build_bar_widget(
    el: &ElementData,
    mut style: ComputedStyle,
    background_layers: Vec<crate::ResolvedBackgroundLayer>,
    tag: FragmentTag,
    ratio: f32,
    fill_color: Color,
) -> BlockNode {
    let width = style
        .width
        .resolve(Pt(120.0))
        .map_or(120.0, |p| p.raw().max(16.0));
    let height = style
        .height
        .resolve(Pt(8.0))
        .map_or(8.0, |p| p.raw().max(4.0));
    let radius = height * 0.5;

    style.display = Display::Block;
    style.box_sizing = BoxSizing::BorderBox;
    style.width = SizeValue::Length(Pt(width));
    style.height = SizeValue::Length(Pt(height));
    style.padding = charta_css::Edges::default();
    if style.background_color.a == 0 {
        style.background_color = DEFAULT_TRACK_BG;
    }
    if style.border_radius.is_zero() {
        style.border_radius = CornerRadii::uniform(Pt(radius));
    }
    style.overflow_x = Overflow::Hidden;
    style.overflow_y = Overflow::Hidden;

    let fill_w = (width * ratio.clamp(0.0, 1.0)).max(0.0);
    let fill_style = ComputedStyle {
        width: SizeValue::Length(Pt(fill_w)),
        height: SizeValue::Length(Pt(height)),
        background_color: fill_color,
        border_radius: CornerRadii::uniform(Pt(radius)),
        ..ComputedStyle::default()
    };

    BlockNode {
        id: el.id().map(ToString::to_string),
        tag,
        style,
        background_layers,
        list_marker: None,
        node_id: None,
        is_hr: false,
        string_sets: Vec::new(),
        bookmark: None,
        children: if fill_w > 0.0 {
            vec![BlockChild::Block(empty_block(fill_style, tag))]
        } else {
            Vec::new()
        },
    }
}

fn build_progress(
    el: &ElementData,
    style: ComputedStyle,
    background_layers: Vec<crate::ResolvedBackgroundLayer>,
    tag: FragmentTag,
) -> BlockNode {
    let max = parse_attr_f32(el, "max", 1.0);
    let raw_val = el
        .attr("value")
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let ratio = compute_ratio(0.0, max, Some(raw_val));
    build_bar_widget(el, style, background_layers, tag, ratio, DEFAULT_ACCENT)
}

fn build_meter(
    el: &ElementData,
    style: ComputedStyle,
    background_layers: Vec<crate::ResolvedBackgroundLayer>,
    tag: FragmentTag,
) -> BlockNode {
    let min = parse_attr_f32(el, "min", 0.0);
    let max = parse_attr_f32(el, "max", 1.0);
    let val = parse_attr_f32(el, "value", min);
    let ratio = compute_ratio(min, max, Some(val));
    let val_clamped = f64::from(val).clamp(f64::from(min), f64::from(max).max(f64::from(min)));
    let low = el
        .attr("low")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite());
    let high = el
        .attr("high")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite());

    let fill_color =
        if low.is_some_and(|l| val_clamped < l) || high.is_some_and(|h| val_clamped > h) {
            Color::rgb(217, 119, 6) // #d97706 amber warning
        } else {
            Color::rgb(22, 163, 74) // #16a34a green optimal
        };

    build_bar_widget(el, style, background_layers, tag, ratio, fill_color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FragmentKind;
    use charta_css::{PageStyle, Stylesheet, parser::parse_stylesheet_into, resolve_styles};

    fn render_html(html: &str, font_cx: &mut crate::FontContext) -> crate::LayoutDocument {
        let doc = Document::parse_html(html).unwrap();
        let mut sheet = Stylesheet::default();
        for css in doc.style_sheets() {
            parse_stylesheet_into(&css, &mut sheet);
        }
        let style_tree = resolve_styles(&doc, &sheet, PageStyle::default());
        crate::layout_document(&doc, &style_tree, font_cx, 10).unwrap()
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn renders_all_html_form_controls_deterministically() {
        let html = r#"
            <fieldset>
              <legend>Account Settings</legend>
              <input type="hidden" name="csrf" value="secret">
              <input type="text" value="Alice">
              <input type="password" value="abcd">
              <input type="text" placeholder="Email">
              <input type="checkbox" checked>
              <input type="checkbox">
              <input type="radio" checked>
              <input type="radio">
              <input type="range" min="0" max="100" value="50">
              <input type="submit" value="Save">
              <textarea rows="3">Line 1&#10;Line 2</textarea>
              <select><option>One</option><option selected>Two</option></select>
              <progress value="75" max="100"></progress>
              <meter value="0.3" min="0" max="1" low="0.4"></meter>
            </fieldset>
        "#;
        let mut font_cx = crate::FontContext::new();
        let layout = render_html(html, &mut font_cx);
        let p0 = &layout.pages[0];

        let box_count = p0
            .fragments
            .iter()
            .filter(|f| matches!(f.kind, FragmentKind::Box { .. }))
            .count();
        assert!(
            box_count >= 12,
            "expected box fragments for fieldset + controls, got {box_count}"
        );

        let text_lines: Vec<String> = p0
            .fragments
            .iter()
            .filter_map(|f| match &f.kind {
                FragmentKind::TextLine { runs, .. } => {
                    Some(runs.iter().map(|r| r.text.as_str()).collect::<String>())
                }
                _ => None,
            })
            .collect();
        let joined = text_lines.join(" | ");
        assert!(
            joined.contains("Account Settings"),
            "legend missing: {joined}"
        );
        assert!(!joined.contains("secret"), "hidden input leaked: {joined}");
        assert!(joined.contains("Alice"), "text input missing: {joined}");
        assert!(
            !joined.contains("abcd"),
            "plaintext password leaked: {joined}"
        );
        assert!(
            !joined.contains('\u{2022}')
                && !joined.contains('\u{2713}')
                && !joined.contains('\u{25BE}'),
            "form controls must not synthesize non-ASCII text glyphs: {joined}"
        );
        assert!(joined.contains("Email"), "placeholder missing: {joined}");
        assert!(joined.contains("Save"), "submit label missing: {joined}");
        assert!(joined.contains("Two"), "selected option missing: {joined}");

        // Verify vector polygon clip paths were emitted for the checkbox checkmark (6 pts)
        // and the select dropdown triangle (3 pts).
        let polygon_point_counts: Vec<usize> = p0
            .fragments
            .iter()
            .filter_map(|f| match &f.kind {
                FragmentKind::PushClipPath {
                    shape: ClipPath::Polygon { points, .. },
                } => Some(points.len()),
                _ => None,
            })
            .collect();
        assert!(
            polygon_point_counts.contains(&6),
            "expected 6-point vector checkbox checkmark, got {polygon_point_counts:?}"
        );
        assert!(
            polygon_point_counts.contains(&3),
            "expected 3-point vector select dropdown triangle, got {polygon_point_counts:?}"
        );

        // Verify password mask emitted 4 circular vector dots for "abcd".
        let pw_dot_count = p0
            .fragments
            .iter()
            .filter(|f| {
                matches!(
                    f.kind,
                    FragmentKind::Box {
                        background,
                        border_radius,
                        ..
                    } if background == Color::BLACK
                        && !border_radius.is_zero()
                        && (f.rect.width.raw() - f.rect.height.raw()).abs() < 0.01
                        && f.rect.width.raw() <= 8.0
                        && f.tag == DECORATIVE_TAG
                )
            })
            .count();
        assert_eq!(
            pw_dot_count, 4,
            "expected 4 vector password mask dots for 'abcd'"
        );

        // Check meter warning amber fill was emitted.
        let has_amber = p0.fragments.iter().any(|f| {
            matches!(
                f.kind,
                FragmentKind::Box { background, .. } if background == Color::rgb(217, 119, 6)
            )
        });
        assert!(has_amber, "expected amber meter fill for val < low");

        // Determinism check.
        let layout2 = render_html(html, &mut font_cx);
        assert_eq!(layout.pages, layout2.pages);
    }

    #[test]
    fn honors_author_css_dimensions_and_colors() {
        let html = r#"
            <style>
              .pw { width: 220pt; background-color: #fef3c7; border: 2pt solid #b45309; }
            </style>
            <input class="pw" type="text" value="Custom">
        "#;
        let mut font_cx = crate::FontContext::new();
        let layout = render_html(html, &mut font_cx);
        let custom_box = layout.pages[0].fragments.iter().find(|f| {
            matches!(
                f.kind,
                FragmentKind::Box { background, borders, .. }
                    if background == Color::rgb(254, 243, 199)
                        && borders.top.width == Pt(2.0)
            )
        });
        assert!(custom_box.is_some(), "author CSS input style not preserved");
        assert!((custom_box.unwrap().rect.width.raw() - 220.0).abs() < 0.1);
    }

    #[test]
    fn guards_extreme_range_meter_progress_and_textarea_values() {
        let html = r#"
            <input type="range" min="1e20" max="1e20" value="1e20">
            <meter min="1e20" max="1e20" value="1e20"></meter>
            <progress max="0" value="5"></progress>
            <textarea rows="1e38" cols="1e38">Safe text</textarea>
        "#;
        let mut font_cx = crate::FontContext::new();
        let layout = render_html(html, &mut font_cx);
        for frag in &layout.pages[0].fragments {
            assert!(frag.rect.x.raw().is_finite());
            assert!(frag.rect.y.raw().is_finite());
            assert!(frag.rect.width.raw().is_finite());
            assert!(frag.rect.height.raw().is_finite());
        }
    }
}
