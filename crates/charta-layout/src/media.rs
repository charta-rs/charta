//! Replaced media elements (`<img>` PNG/JPEG/WebP/SVG and inline `<svg>`).
//!
//! Handles data URI decoding (`data:image/png;base64,...`, `data:image/jpeg;base64,...`,
//! `data:image/webp;base64,...`, `data:image/svg+xml,...`), opt-in local filesystem resolution
//! via `base_dir`, intrinsic dimension extraction via `imagesize` / SVG attributes, CSS replaced
//! sizing with aspect ratio preservation, and `object-fit` placement.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use charta_css::{BackgroundImage, BoxSizing, ComputedStyle, ObjectFit, Pt, SizeValue, StyleTree};
use charta_dom::{Document, NodeId};

use crate::accessibility::DomTagMap;
use crate::resources::{AssetContext, ResourceKind};
use crate::{FragmentTag, Rect, ResolvedBackgroundLayer, StructNodeId};

/// Defensive maximum size for a single raster/SVG image asset (64 MiB).
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
/// HTML/CSS default intrinsic size for replaced elements with no intrinsic dimensions (`300px × 150px`).
const DEFAULT_REPLACED_WIDTH: Pt = Pt::from_px(300.0);
const DEFAULT_REPLACED_HEIGHT: Pt = Pt::from_px(150.0);

/// Encoded image payload carried from layout through paint to the PDF backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageSource {
    /// Raw PNG file bytes.
    Png(Arc<Vec<u8>>),
    /// Raw JPEG file bytes.
    Jpeg(Arc<Vec<u8>>),
    /// Raw WebP file bytes (VP8 / VP8L / VP8X).
    Webp(Arc<Vec<u8>>),
    /// Standalone UTF-8 SVG XML document bytes.
    Svg(Arc<Vec<u8>>),
}

/// A resolved replaced layout box (`<img>` or inline `<svg>`).
#[derive(Debug, Clone)]
pub(crate) struct ReplacedNode {
    pub id: Option<String>,
    pub link_href: Option<String>,
    pub link_struct_node: Option<StructNodeId>,
    pub tag: FragmentTag,
    pub style: ComputedStyle,
    pub background_layers: Vec<ResolvedBackgroundLayer>,
    pub source: ImageSource,
    pub natural_width: Pt,
    pub natural_height: Pt,
    pub attr_width: Option<Pt>,
    pub attr_height: Option<Pt>,
}

/// Builds a [`ReplacedNode`] from an `<img>` element, returning `None` if `src` is missing,
/// unsupported, or fails to decode.
pub(crate) fn build_img_node(
    doc: &Document,
    style_tree: &StyleTree,
    img_id: NodeId,
    assets: AssetContext<'_>,
    active_href: Option<&str>,
    tag_map: &DomTagMap,
) -> Option<ReplacedNode> {
    let el = doc.element(img_id)?;
    let src = el.attr("src")?.trim();
    if src.is_empty() {
        return None;
    }

    let (source, natural_width, natural_height) = load_image_src(src, assets)?;
    let attr_width = el.attr("width").and_then(parse_html_dimension_pt);
    let attr_height = el.attr("height").and_then(parse_html_dimension_pt);

    let style = style_tree.get(img_id).clone();
    let background_layers = resolve_background_layers(&style, assets);

    Some(ReplacedNode {
        id: el.id().map(ToString::to_string),
        link_href: active_href.map(ToString::to_string),
        link_struct_node: tag_map.link_node_for(img_id),
        tag: tag_map.tag_for(img_id),
        style,
        background_layers,
        source,
        natural_width,
        natural_height,
        attr_width,
        attr_height,
    })
}

/// Builds a [`ReplacedNode`] from an inline `<svg>` element.
pub(crate) fn build_svg_node(
    doc: &Document,
    style_tree: &StyleTree,
    svg_id: NodeId,
    assets: AssetContext<'_>,
    active_href: Option<&str>,
    tag_map: &DomTagMap,
) -> Option<ReplacedNode> {
    let el = doc.element(svg_id)?;
    let style = style_tree.get(svg_id).clone();
    let default_family = style.font_family.join(", ");
    let xml = doc.serialize_svg(svg_id, Some(&default_family));

    let attr_width = el.attr("width").and_then(parse_svg_length_pt);
    let attr_height = el.attr("height").and_then(parse_svg_length_pt);
    let viewbox = el.attr("viewBox").and_then(parse_viewbox_pt);

    let (natural_width, natural_height) = match (attr_width, attr_height, viewbox) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some((vw, vh))) if vw.raw() > 0.0 => {
            (w, Pt(w.raw() * (vh.raw() / vw.raw())))
        }
        (None, Some(h), Some((vw, vh))) if vh.raw() > 0.0 => {
            (Pt(h.raw() * (vw.raw() / vh.raw())), h)
        }
        (None, None, Some((vw, vh))) => (vw, vh),
        (Some(w), None, _) => (w, DEFAULT_REPLACED_HEIGHT),
        (None, Some(h), _) => (DEFAULT_REPLACED_WIDTH, h),
        (None, None, None) => (DEFAULT_REPLACED_WIDTH, DEFAULT_REPLACED_HEIGHT),
    };

    let background_layers = resolve_background_layers(&style, assets);

    Some(ReplacedNode {
        id: el.id().map(ToString::to_string),
        link_href: active_href.map(ToString::to_string),
        link_struct_node: tag_map.link_node_for(svg_id),
        tag: tag_map.tag_for(svg_id),
        style,
        background_layers,
        source: ImageSource::Svg(Arc::new(xml.into_bytes())),
        natural_width: Pt(natural_width.raw().max(1.0)),
        natural_height: Pt(natural_height.raw().max(1.0)),
        attr_width,
        attr_height,
    })
}

/// Resolves a `style`'s `background-image` layers (gradients + `url(...)` images) into
/// paint-ready [`ResolvedBackgroundLayer`]s.
#[must_use]
pub(crate) fn resolve_background_layers(
    style: &ComputedStyle,
    assets: AssetContext<'_>,
) -> Vec<ResolvedBackgroundLayer> {
    if style.background_images.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(style.background_images.len());
    for img in &style.background_images {
        match img {
            BackgroundImage::None => {}
            BackgroundImage::Url(url) => {
                if let Some((source, natural_width, natural_height)) =
                    load_image_src(url.trim(), assets)
                {
                    out.push(ResolvedBackgroundLayer::Image {
                        source,
                        natural_width,
                        natural_height,
                        size: style.background_size,
                        position: style.background_position,
                        repeat: style.background_repeat,
                    });
                }
            }
            BackgroundImage::LinearGradient {
                direction,
                stops,
                repeating,
            } => {
                out.push(ResolvedBackgroundLayer::LinearGradient {
                    direction: *direction,
                    stops: stops.clone(),
                    repeating: *repeating,
                });
            }
            BackgroundImage::RadialGradient {
                shape,
                size,
                position,
                stops,
                repeating,
            } => {
                out.push(ResolvedBackgroundLayer::RadialGradient {
                    shape: *shape,
                    size: *size,
                    position: *position,
                    stops: stops.clone(),
                    repeating: *repeating,
                });
            }
            BackgroundImage::ConicGradient {
                from_angle,
                position,
                stops,
                repeating,
            } => {
                out.push(ResolvedBackgroundLayer::ConicGradient {
                    from_angle: *from_angle,
                    position: *position,
                    stops: stops.clone(),
                    repeating: *repeating,
                });
            }
        }
    }
    out
}

pub(crate) fn load_image_src(src: &str, assets: AssetContext<'_>) -> Option<(ImageSource, Pt, Pt)> {
    if let Some(rest) = src.strip_prefix("data:").or_else(|| {
        src.get(..5)
            .filter(|p| p.eq_ignore_ascii_case("data:"))
            .map(|_| &src[5..])
    }) {
        return decode_data_uri(rest);
    }

    if let Some(bytes) = assets.load_virtual(ResourceKind::Image, src, MAX_IMAGE_BYTES) {
        let stripped = src.split(['?', '#']).next().unwrap_or(src);
        let hint_svg = stripped
            .rsplit('.')
            .next()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"));
        return classify_and_measure_image(bytes, hint_svg);
    }

    // Disallow implicit remote network fetches in offline deterministic rendering.
    let lower = src.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return None;
    }

    let base = assets.base_dir?;
    let rel = src.strip_prefix("file://").unwrap_or(src);
    let candidate = if Path::new(rel).is_absolute() {
        Path::new(rel).to_path_buf()
    } else {
        base.join(rel)
    };

    let metadata = fs::metadata(&candidate).ok()?;
    if !metadata.is_file()
        || usize::try_from(metadata.len()).unwrap_or(usize::MAX) > MAX_IMAGE_BYTES
    {
        return None;
    }
    let bytes = fs::read(&candidate).ok()?;
    let ext_svg = candidate
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"));
    classify_and_measure_image(bytes, ext_svg)
}

fn decode_data_uri(rest: &str) -> Option<(ImageSource, Pt, Pt)> {
    let (meta, payload) = rest.split_once(',')?;
    let meta_lower = meta.to_ascii_lowercase();
    let is_base64 = meta_lower.split(';').any(|part| part.trim() == "base64");
    let mime = meta_lower.split(';').next().unwrap_or("").trim();

    let bytes = if is_base64 {
        let compact: String = payload
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        if compact.len() > MAX_IMAGE_BYTES * 2 {
            return None;
        }
        STANDARD
            .decode(compact.as_bytes())
            .or_else(|_| STANDARD_NO_PAD.decode(compact.as_bytes()))
            .ok()?
    } else {
        percent_decode(payload)
    };

    if bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }

    let hint_svg = mime == "image/svg+xml";
    classify_and_measure_image(bytes, hint_svg)
}

fn classify_and_measure_image(bytes: Vec<u8>, hint_svg: bool) -> Option<(ImageSource, Pt, Pt)> {
    // PNG magic signature
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let size = imagesize::blob_size(&bytes).ok()?;
        let w = Pt::from_px((size.width as f32).max(1.0));
        let h = Pt::from_px((size.height as f32).max(1.0));
        return Some((ImageSource::Png(Arc::new(bytes)), w, h));
    }

    // JPEG magic signature
    if bytes.starts_with(b"\xFF\xD8\xFF") {
        let size = imagesize::blob_size(&bytes).ok()?;
        let w = Pt::from_px((size.width as f32).max(1.0));
        let h = Pt::from_px((size.height as f32).max(1.0));
        return Some((ImageSource::Jpeg(Arc::new(bytes)), w, h));
    }

    // WebP magic signature (`RIFF....WEBP`)
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let size = imagesize::blob_size(&bytes).ok()?;
        let w = Pt::from_px((size.width as f32).max(1.0));
        let h = Pt::from_px((size.height as f32).max(1.0));
        return Some((ImageSource::Webp(Arc::new(bytes)), w, h));
    }

    // SVG text detection
    let trimmed = std::str::from_utf8(&bytes).ok()?.trim_start();
    if hint_svg
        || trimmed.starts_with("<svg")
        || (trimmed.starts_with("<?xml") && trimmed.contains("<svg"))
    {
        let (w, h) = extract_svg_root_dimensions(trimmed);
        return Some((ImageSource::Svg(Arc::new(bytes)), w, h));
    }

    None
}

fn extract_svg_root_dimensions(svg_text: &str) -> (Pt, Pt) {
    let Some(svg_start) = svg_text.find("<svg") else {
        return (DEFAULT_REPLACED_WIDTH, DEFAULT_REPLACED_HEIGHT);
    };
    let tail = &svg_text[svg_start..];
    let Some(tag_end) = tail.find('>') else {
        return (DEFAULT_REPLACED_WIDTH, DEFAULT_REPLACED_HEIGHT);
    };
    let open_tag = &tail[..tag_end];

    let attr_w = extract_xml_attr(open_tag, "width").and_then(parse_svg_length_pt);
    let attr_h = extract_xml_attr(open_tag, "height").and_then(parse_svg_length_pt);
    let viewbox = extract_xml_attr(open_tag, "viewBox").and_then(parse_viewbox_pt);

    match (attr_w, attr_h, viewbox) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some((vw, vh))) if vw.raw() > 0.0 => {
            (w, Pt(w.raw() * (vh.raw() / vw.raw())))
        }
        (None, Some(h), Some((vw, vh))) if vh.raw() > 0.0 => {
            (Pt(h.raw() * (vw.raw() / vh.raw())), h)
        }
        (None, None, Some((vw, vh))) => (vw, vh),
        (Some(w), None, _) => (w, DEFAULT_REPLACED_HEIGHT),
        (None, Some(h), _) => (DEFAULT_REPLACED_WIDTH, h),
        (None, None, None) => (DEFAULT_REPLACED_WIDTH, DEFAULT_REPLACED_HEIGHT),
    }
}

fn extract_xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let key = &tag[key_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            i += 1;
            continue;
        }
        i += 1; // skip '='
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            continue;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        let val = &tag[val_start..i];
        if i < bytes.len() {
            i += 1;
        }
        if key.eq_ignore_ascii_case(name) {
            return Some(val);
        }
    }
    None
}

fn parse_html_dimension_pt(raw: &str) -> Option<Pt> {
    let s = raw.trim();
    if s.is_empty() || s.ends_with('%') {
        return None;
    }
    parse_svg_length_pt(s)
}

fn parse_svg_length_pt(raw: &str) -> Option<Pt> {
    let s = raw.trim();
    if s.is_empty() || s.ends_with('%') {
        return None;
    }
    let val = if let Some(num) = s.strip_suffix("pt").or_else(|| s.strip_suffix("PT")) {
        num.trim().parse::<f32>().ok().map(Pt)
    } else if let Some(num) = s.strip_suffix("px").or_else(|| s.strip_suffix("PX")) {
        num.trim().parse::<f32>().ok().map(Pt::from_px)
    } else if let Some(num) = s.strip_suffix("mm").or_else(|| s.strip_suffix("MM")) {
        num.trim().parse::<f32>().ok().map(Pt::from_mm)
    } else if let Some(num) = s.strip_suffix("cm").or_else(|| s.strip_suffix("CM")) {
        num.trim().parse::<f32>().ok().map(Pt::from_cm)
    } else if let Some(num) = s.strip_suffix("in").or_else(|| s.strip_suffix("IN")) {
        num.trim().parse::<f32>().ok().map(Pt::from_in)
    } else {
        s.parse::<f32>().ok().map(Pt::from_px)
    }?;

    if val.raw().is_finite() && val.raw() > 0.0 {
        Some(val)
    } else {
        None
    }
}

fn parse_viewbox_pt(raw: &str) -> Option<(Pt, Pt)> {
    let nums: Vec<f32> = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f32>().ok())
        .collect();
    if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
        Some((Pt::from_px(nums[2]), Pt::from_px(nums[3])))
    } else {
        None
    }
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Resolves the final content-box `(width, height)` of a replaced element within `container_width`,
/// preserving intrinsic aspect ratio and honoring CSS `width`/`height`/`min-*`/`max-*`/`aspect-ratio`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub(crate) fn resolve_replaced_content_size(
    node: &ReplacedNode,
    container_width: Pt,
    container_height: Option<Pt>,
) -> (Pt, Pt) {
    let style = &node.style;
    let bw = style.borders.widths();
    let h_chrome = bw.horizontal().raw() + style.padding.horizontal().raw();
    let v_chrome = bw.vertical().raw() + style.padding.vertical().raw();

    let adjust_w = |raw: f32| match style.box_sizing {
        BoxSizing::BorderBox => (raw - h_chrome).max(0.0),
        BoxSizing::ContentBox => raw.max(0.0),
    };
    let adjust_h = |raw: f32| match style.box_sizing {
        BoxSizing::BorderBox => (raw - v_chrome).max(0.0),
        BoxSizing::ContentBox => raw.max(0.0),
    };

    let css_w = style
        .width
        .resolve(container_width)
        .map(|v| adjust_w(v.raw()));
    let css_h = match &style.height {
        SizeValue::Auto => None,
        SizeValue::Length(pt) => Some(adjust_h(pt.raw())),
        SizeValue::Percent(pct) => container_height.map(|ch| adjust_h((pct / 100.0) * ch.raw())),
        SizeValue::Calc(expr) => {
            if expr.is_percent_free() {
                Some(adjust_h(expr.evaluate(Pt::ZERO).raw()))
            } else {
                container_height.map(|ch| adjust_h(expr.evaluate(ch).raw()))
            }
        }
    };

    let spec_w = css_w.or_else(|| node.attr_width.map(Pt::raw));
    let spec_h = css_h.or_else(|| node.attr_height.map(Pt::raw));

    let ratio = style.aspect_ratio.unwrap_or_else(|| {
        if node.natural_height.raw() > 0.0 {
            node.natural_width.raw() / node.natural_height.raw()
        } else {
            2.0
        }
    });

    let (mut w, mut h) = match (spec_w, spec_h) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (
            w,
            if ratio > 0.0 {
                w / ratio
            } else {
                node.natural_height.raw()
            },
        ),
        (None, Some(h)) => (
            if ratio > 0.0 {
                h * ratio
            } else {
                node.natural_width.raw()
            },
            h,
        ),
        (None, None) => (node.natural_width.raw(), node.natural_height.raw()),
    };

    // Apply `max-width` / `min-width` proportionally when height is auto.
    if let Some(max_w) = style
        .max_width
        .resolve(container_width)
        .map(|v| adjust_w(v.raw()))
        && w > max_w
    {
        let scale = if w > 0.0 { max_w / w } else { 1.0 };
        w = max_w;
        if spec_h.is_none() {
            h *= scale;
        }
    }
    if let Some(min_w) = style
        .min_width
        .resolve(container_width)
        .map(|v| adjust_w(v.raw()))
        && w < min_w
    {
        let scale = if w > 0.0 { min_w / w } else { 1.0 };
        w = min_w;
        if spec_h.is_none() {
            h *= scale;
        }
    }

    if let Some(max_h) = match &style.max_height {
        SizeValue::Length(pt) => Some(*pt),
        SizeValue::Calc(expr) if expr.is_percent_free() => Some(expr.evaluate(Pt::ZERO)),
        SizeValue::Calc(expr) => container_height.map(|ch| expr.evaluate(ch)),
        _ => None,
    } {
        let mh = adjust_h(max_h.raw());
        if h > mh {
            let scale = if h > 0.0 { mh / h } else { 1.0 };
            h = mh;
            if spec_w.is_none() {
                w *= scale;
            }
        }
    }
    if let Some(min_h) = match &style.min_height {
        SizeValue::Length(pt) => Some(*pt),
        SizeValue::Calc(expr) if expr.is_percent_free() => Some(expr.evaluate(Pt::ZERO)),
        SizeValue::Calc(expr) => container_height.map(|ch| expr.evaluate(ch)),
        _ => None,
    } {
        let mh = adjust_h(min_h.raw());
        if h < mh {
            let scale = if h > 0.0 { mh / h } else { 1.0 };
            h = mh;
            if spec_w.is_none() {
                w *= scale;
            }
        }
    }

    (Pt(w.max(1.0)), Pt(h.max(1.0)))
}

/// Computes the destination draw rectangle and optional clip rectangle for `object-fit`.
#[must_use]
pub(crate) fn compute_object_fit(
    content_rect: Rect,
    natural_w: Pt,
    natural_h: Pt,
    fit: ObjectFit,
) -> (Rect, Option<Rect>) {
    let cw = content_rect.width.raw();
    let ch = content_rect.height.raw();
    let nw = natural_w.raw().max(1.0);
    let nh = natural_h.raw().max(1.0);

    if cw <= 0.0 || ch <= 0.0 {
        return (content_rect, None);
    }

    let effective_fit = match fit {
        ObjectFit::ScaleDown => {
            if nw <= cw && nh <= ch {
                ObjectFit::None
            } else {
                ObjectFit::Contain
            }
        }
        other => other,
    };

    match effective_fit {
        ObjectFit::Fill | ObjectFit::ScaleDown => (content_rect, None),
        ObjectFit::Contain => {
            let scale = (cw / nw).min(ch / nh);
            let dw = nw * scale;
            let dh = nh * scale;
            let draw = Rect {
                x: Pt(content_rect.x.raw() + (cw - dw) * 0.5),
                y: Pt(content_rect.y.raw() + (ch - dh) * 0.5),
                width: Pt(dw),
                height: Pt(dh),
            };
            (draw, None)
        }
        ObjectFit::Cover => {
            let scale = (cw / nw).max(ch / nh);
            let dw = nw * scale;
            let dh = nh * scale;
            let draw = Rect {
                x: Pt(content_rect.x.raw() + (cw - dw) * 0.5),
                y: Pt(content_rect.y.raw() + (ch - dh) * 0.5),
                width: Pt(dw),
                height: Pt(dh),
            };
            (draw, Some(content_rect))
        }
        ObjectFit::None => {
            let draw = Rect {
                x: Pt(content_rect.x.raw() + (cw - nw) * 0.5),
                y: Pt(content_rect.y.raw() + (ch - nh) * 0.5),
                width: Pt(nw),
                height: Pt(nh),
            };
            let clip = if nw > cw || nh > ch {
                Some(content_rect)
            } else {
                None
            };
            (draw, clip)
        }
    }
}
