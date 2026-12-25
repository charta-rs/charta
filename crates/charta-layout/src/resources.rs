//! Safe, opt-in virtual asset resolution (`ResourceLoader` and `MemoryResourceLoader`).
//!
//! Charta never performs implicit outbound network requests during rendering, defending
//! multi-tenant servers against SSRF. Callers that need to serve pre-fetched, in-memory,
//! database-backed, or allowlist-checked assets (stylesheets, `@font-face` fonts, images,
//! and `<link rel="attachment">` files) can supply a [`ResourceLoader`] instead of writing
//! temporary files into `base_dir`.

use std::collections::BTreeMap;
use std::path::Path;

/// Classification of an external asset requested during HTML/CSS rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    /// `<link rel="stylesheet">` or CSS `@import` stylesheet.
    Stylesheet,
    /// CSS `@font-face` font binary (`.ttf`, `.otf`, `.ttc`, `.woff`, `.woff2`).
    Font,
    /// `<img>`, CSS `background-image: url(...)`, or `list-style-image: url(...)`.
    Image,
    /// Declarative `<link rel="attachment">` embedded file.
    Attachment,
}

/// Safe, opt-in asset resolver for external URLs referenced by HTML and CSS.
///
/// Implementations must be `Send + Sync` so Rayon-parallel layout stages can query assets
/// without locking. Returning `None` falls back to `base_dir` (for local relative files)
/// or gracefully skips the asset.
pub trait ResourceLoader: Send + Sync {
    /// Resolves `url` for a resource of type `kind`, returning raw asset bytes if available.
    fn load(&self, kind: ResourceKind, url: &str) -> Option<Vec<u8>>;
}

/// Deterministic in-memory [`ResourceLoader`] backed by a [`BTreeMap`].
///
/// Supports exact URL lookup as well as normalized fallbacks (stripping leading `./`
/// or trailing `?query` / `#fragment`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryResourceLoader {
    resources: BTreeMap<String, Vec<u8>>,
}

impl MemoryResourceLoader {
    /// Creates an empty [`MemoryResourceLoader`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a resource payload for `url`.
    pub fn insert(&mut self, url: impl Into<String>, data: impl Into<Vec<u8>>) -> &mut Self {
        self.resources.insert(url.into(), data.into());
        self
    }

    /// Builder-style helper that inserts a resource payload for `url` and returns `self`.
    #[must_use]
    pub fn with_resource(mut self, url: impl Into<String>, data: impl Into<Vec<u8>>) -> Self {
        self.resources.insert(url.into(), data.into());
        self
    }

    /// Removes a resource by exact URL key, returning its previous bytes if present.
    pub fn remove(&mut self, url: &str) -> Option<Vec<u8>> {
        self.resources.remove(url)
    }

    /// Clears all stored resources.
    pub fn clear(&mut self) {
        self.resources.clear();
    }

    /// Returns the number of registered resources.
    #[must_use]
    pub fn len(&self) -> usize {
        self.resources.len()
    }

    /// Returns `true` if no resources are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.resources.is_empty()
    }

    /// Returns a slice reference to a stored resource using exact or normalized lookup.
    #[must_use]
    pub fn get(&self, url: &str) -> Option<&[u8]> {
        let trimmed = url.trim();
        if let Some(bytes) = self.resources.get(trimmed) {
            return Some(bytes.as_slice());
        }
        let no_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
        if no_query != trimmed
            && let Some(bytes) = self.resources.get(no_query)
        {
            return Some(bytes.as_slice());
        }
        if let Some(stripped) = no_query.strip_prefix("./")
            && let Some(bytes) = self.resources.get(stripped)
        {
            return Some(bytes.as_slice());
        }
        None
    }
}

impl ResourceLoader for MemoryResourceLoader {
    fn load(&self, _kind: ResourceKind, url: &str) -> Option<Vec<u8>> {
        self.get(url).map(<[u8]>::to_vec)
    }
}

/// Internal `Copy` context bundling optional filesystem `base_dir` and virtual [`ResourceLoader`].
#[derive(Clone, Copy, Default)]
pub(crate) struct AssetContext<'a> {
    pub base_dir: Option<&'a Path>,
    pub loader: Option<&'a dyn ResourceLoader>,
}

impl<'a> AssetContext<'a> {
    #[must_use]
    pub(crate) const fn new(
        base_dir: Option<&'a Path>,
        loader: Option<&'a dyn ResourceLoader>,
    ) -> Self {
        Self { base_dir, loader }
    }

    /// Attempts to load `url` via the virtual [`ResourceLoader`] if configured,
    /// enforcing `max_bytes`.
    #[must_use]
    pub(crate) fn load_virtual(
        self,
        kind: ResourceKind,
        url: &str,
        max_bytes: usize,
    ) -> Option<Vec<u8>> {
        let loader = self.loader?;
        let bytes = loader.load(kind, url)?;
        (bytes.len() <= max_bytes).then_some(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_resource_loader_resolves_exact_and_normalized_urls() {
        let loader = MemoryResourceLoader::new()
            .with_resource("theme.css", b"body { color: red; }".to_vec())
            .with_resource("https://cdn.example.com/logo.png", b"png-bytes".to_vec());

        assert_eq!(loader.len(), 2);
        assert!(!loader.is_empty());
        assert_eq!(
            loader
                .load(ResourceKind::Stylesheet, "theme.css")
                .as_deref(),
            Some(b"body { color: red; }".as_slice())
        );
        assert_eq!(
            loader
                .load(ResourceKind::Stylesheet, "./theme.css?v=42#top")
                .as_deref(),
            Some(b"body { color: red; }".as_slice())
        );
        assert_eq!(
            loader
                .load(ResourceKind::Image, "https://cdn.example.com/logo.png")
                .as_deref(),
            Some(b"png-bytes".as_slice())
        );
        assert!(loader.load(ResourceKind::Image, "missing.png").is_none());
    }
}
