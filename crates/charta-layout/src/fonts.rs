//! CSS `@font-face` loading, WOFF/WOFF2 decompression, and `fontique` metadata override registration.
//!
//! Supports:
//! - TrueType (`.ttf`), OpenType CFF (`.otf`), TrueType Collection (`.ttc`)
//! - WOFF 1.0 (`.woff`) and WOFF 2.0 (`.woff2`) via pure-Rust `wuff`
//! - `data:` URIs (base64 or percent-encoded)
//! - Opt-in local filesystem paths resolved relative to `base_dir`
//! - Deterministic offline behavior (`http://` and `https://` URLs are skipped cleanly)

use std::fs;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use charta_css::{FontFaceRule, FontFaceSrc, FontStyle as CssFontStyle};
use parley::fontique::{
    FontInfoOverride, FontStyle as FontiqueStyle, FontWeight as FontiqueWeight,
};

use crate::FontContext;
use crate::resources::{AssetContext, ResourceKind};

/// Defensive maximum size for a single web font asset or decoded SFNT binary (32 MiB).
const MAX_FONT_BYTES: usize = 32 * 1024 * 1024;

/// Owned `@font-face` metadata overrides stored alongside custom font blobs so both the
/// main `FontContext` and Rayon worker `thread_local!` font contexts register identically.
#[derive(Debug, Clone, Default)]
pub(crate) struct OwnedFontOverride {
    pub family_name: Option<String>,
    pub weight: Option<u16>,
    pub style: Option<CssFontStyle>,
}

impl OwnedFontOverride {
    pub(crate) fn as_fontique(&self) -> FontInfoOverride<'_> {
        FontInfoOverride {
            family_name: self.family_name.as_deref(),
            weight: self.weight.map(|w| FontiqueWeight::new(f32::from(w))),
            style: self.style.map(|s| match s {
                CssFontStyle::Normal => FontiqueStyle::Normal,
                CssFontStyle::Italic => FontiqueStyle::Italic,
                CssFontStyle::Oblique => FontiqueStyle::Oblique(None),
            }),
            ..Default::default()
        }
    }
}

/// Returns `true` if `bytes` begins with a recognized OpenType/TrueType/TTC magic header.
#[must_use]
pub(crate) fn is_sfnt_font(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    matches!(
        &bytes[..4],
        [0x00, 0x01, 0x00, 0x00] | b"OTTO" | b"true" | b"ttcf"
    )
}

/// Validates or decompresses raw font bytes (TTF, OTF, TTC, WOFF 1.0, or WOFF 2.0)
/// into raw SFNT bytes suitable for `fontique` and `krilla`.
#[must_use]
pub(crate) fn decode_font_bytes(bytes: Vec<u8>) -> Option<Vec<u8>> {
    if bytes.len() < 12 || bytes.len() > MAX_FONT_BYTES {
        return None;
    }

    if bytes.starts_with(b"wOF2") {
        let decoded = wuff::decompress_woff2(&bytes).ok()?;
        if decoded.len() <= MAX_FONT_BYTES && is_sfnt_font(&decoded) {
            return Some(decoded);
        }
        return None;
    }

    if bytes.starts_with(b"wOFF") {
        let decoded = wuff::decompress_woff1(&bytes).ok()?;
        if decoded.len() <= MAX_FONT_BYTES && is_sfnt_font(&decoded) {
            return Some(decoded);
        }
        return None;
    }

    if is_sfnt_font(&bytes) {
        return Some(bytes);
    }

    None
}

/// Loads all `@font-face` rules into `font_cx`, returning the number of faces successfully registered.
pub(crate) fn load_font_faces(
    rules: &[FontFaceRule],
    assets: AssetContext<'_>,
    font_cx: &mut FontContext,
) -> usize {
    let mut loaded = 0usize;

    for rule in rules {
        if rule.family.trim().is_empty() {
            continue;
        }
        for src in &rule.sources {
            match src {
                FontFaceSrc::Local(name) => {
                    if name.eq_ignore_ascii_case(&rule.family)
                        && font_cx.as_parley_mut().collection.family_id(name).is_some()
                    {
                        break;
                    }
                }
                FontFaceSrc::Url { url, format } => {
                    if let Some(fmt) = format
                        && is_unsupported_format(fmt)
                    {
                        continue;
                    }
                    let Some(raw) = load_font_url(url.trim(), assets) else {
                        continue;
                    };
                    let Some(sfnt) = decode_font_bytes(raw) else {
                        continue;
                    };
                    let override_info = OwnedFontOverride {
                        family_name: Some(rule.family.clone()),
                        // Preserve variable font weight axes when a range like `100 900` is declared.
                        weight: rule.weight.and_then(|(lo, hi)| (lo == hi).then_some(lo)),
                        style: rule.style,
                    };
                    font_cx.register_sfnt_with_override(sfnt, Some(override_info));
                    loaded += 1;
                    break;
                }
            }
        }
    }

    loaded
}

fn is_unsupported_format(fmt: &str) -> bool {
    let lower = fmt.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "eot" | "embedded-opentype" | "svg")
}

fn load_font_url(url: &str, assets: AssetContext<'_>) -> Option<Vec<u8>> {
    if url.is_empty() {
        return None;
    }

    if let Some(rest) = url.strip_prefix("data:").or_else(|| {
        url.get(..5)
            .filter(|p| p.eq_ignore_ascii_case("data:"))
            .map(|_| &url[5..])
    }) {
        return decode_data_uri(rest);
    }

    if let Some(bytes) = assets.load_virtual(ResourceKind::Font, url, MAX_FONT_BYTES) {
        return Some(bytes);
    }

    // Disallow implicit remote network fetches in offline deterministic rendering.
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return None;
    }

    let base = assets.base_dir?;
    // Strip optional query string or fragment (e.g. `font.woff2?v=2#iefix`).
    let clean = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .strip_prefix("file://")
        .unwrap_or_else(|| url.split(['?', '#']).next().unwrap_or(url));

    let candidate = if Path::new(clean).is_absolute() {
        Path::new(clean).to_path_buf()
    } else {
        base.join(clean)
    };

    let metadata = fs::metadata(&candidate).ok()?;
    if !metadata.is_file() || usize::try_from(metadata.len()).unwrap_or(usize::MAX) > MAX_FONT_BYTES
    {
        return None;
    }
    fs::read(&candidate).ok()
}

fn decode_data_uri(rest: &str) -> Option<Vec<u8>> {
    let (meta, payload) = rest.split_once(',')?;
    let is_base64 = meta
        .split(';')
        .any(|part| part.trim().eq_ignore_ascii_case("base64"));

    let bytes = if is_base64 {
        let compact: String = payload
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        if compact.len() > MAX_FONT_BYTES * 2 {
            return None;
        }
        STANDARD
            .decode(compact.as_bytes())
            .or_else(|_| STANDARD_NO_PAD.decode(compact.as_bytes()))
            .ok()?
    } else {
        percent_decode(payload)
    };

    (bytes.len() <= MAX_FONT_BYTES).then_some(bytes)
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_malformed_woff1_woff2_and_non_font_payloads_safely() {
        assert!(decode_font_bytes(Vec::new()).is_none());
        assert!(decode_font_bytes(b"not a font file at all".to_vec()).is_none());
        // Truncated/corrupt WOFF1 header
        assert!(decode_font_bytes(b"wOFF\x00\x01\x00\x00\x00\x00\x00\x2c".to_vec()).is_none());
        // Truncated/corrupt WOFF2 header
        assert!(decode_font_bytes(b"wOF2\x00\x01\x00\x00\x00\x00\x00\x30".to_vec()).is_none());
        // Valid SFNT magic header passes validation
        assert!(decode_font_bytes(b"OTTO\x00\x01\x00\x00\x00\x00\x00\x00".to_vec()).is_some());
    }
}
