//! Multi-step [`Document`] representation supporting page inspection, slicing/reordering,
//! and multi-document merging before deterministic PDF serialization.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use charta_css::{Edges, Pt};
use charta_layout::{
    ArtifactKind, BookmarkItem, DocumentMetadata, FragmentTag, LayoutDocument, LinkTarget,
    NamedAnchor, Rect, StructNode, StructNodeId, StructRole, StructTree,
};
use charta_paint::PageDisplayList;
use charta_pdf_backend::{
    PdfAttachment, PdfDateTime, PdfDocumentMetadata, PdfError, PdfStandard, emit_pdf_with_metadata,
};

use crate::ChartaError;

/// Controls whether an overlay document is stamped behind or in front of base page content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayMode {
    /// Stamp the overlay behind the base page content (ideal for letterheads and stationery).
    Background,
    /// Stamp the overlay in front of the base page content (ideal for translucent watermarks and stamps).
    Foreground,
}

/// Read-only geometry and metadata summary for a single paginated page inside a [`Document`].
#[derive(Debug, Clone, PartialEq)]
pub struct PageInfo {
    /// Zero-based page index within the enclosing [`Document`].
    pub index: usize,
    /// One-based display page number (`index + 1`).
    pub page_number: usize,
    /// Physical page width in PDF points (1 in = 72 pt).
    pub width: f32,
    /// Physical page height in PDF points (1 in = 72 pt).
    pub height: f32,
    /// Resolved CSS named page identifier (`page: <name>`), if any.
    pub page_name: Option<String>,
    /// Whether this page was emitted as an intentionally blank page (`:blank`).
    pub is_blank: bool,
    /// Resolved page margin insets in PDF points.
    pub margin: Edges,
    /// Printable content box bounds in top-left PDF points.
    pub content_bounds: Rect,
    /// Bounding boxes of all positioned fragments placed on this page (top-left PDF points).
    pub fragment_bounds: Vec<Rect>,
}

/// A laid-out, paint-ready multi-page document that can be inspected, sliced/reordered,
/// merged with other [`Document`]s, and deterministically serialized to PDF bytes.
#[derive(Debug, Clone)]
pub struct Document {
    pages: Vec<PageInfo>,
    display_lists: Vec<PageDisplayList>,
    pdf_metadata: PdfDocumentMetadata,
}

impl Document {
    /// Constructs a [`Document`] from the output of layout, painting, and resolved metadata.
    pub(crate) fn from_parts(
        layout: &LayoutDocument,
        display_lists: Vec<PageDisplayList>,
        pdf_metadata: PdfDocumentMetadata,
    ) -> Self {
        let pages = layout
            .pages
            .iter()
            .enumerate()
            .map(|(index, page)| {
                let width = page.style.size.width.raw();
                let height = page.style.size.height.raw();
                let margin = page.style.margin;
                let content_bounds = Rect {
                    x: margin.left,
                    y: margin.top,
                    width: Pt((width - margin.left.raw() - margin.right.raw()).max(0.0)),
                    height: Pt((height - margin.top.raw() - margin.bottom.raw()).max(0.0)),
                };
                let fragment_bounds = page.fragments.iter().map(|f| f.rect).collect();
                PageInfo {
                    index,
                    page_number: index + 1,
                    width,
                    height,
                    page_name: page.page_name.clone(),
                    is_blank: page.is_blank,
                    margin,
                    content_bounds,
                    fragment_bounds,
                }
            })
            .collect();
        Self {
            pages,
            display_lists,
            pdf_metadata,
        }
    }

    /// Returns the total number of paginated pages.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Returns read-only page geometry and fragment summaries in page order.
    #[must_use]
    pub fn pages(&self) -> &[PageInfo] {
        &self.pages
    }

    /// Returns the document's hierarchical outline bookmarks.
    #[must_use]
    pub fn bookmarks(&self) -> &[BookmarkItem] {
        &self.pdf_metadata.bookmarks
    }

    /// Returns resolved HTML `id="..."` named anchor destinations.
    #[must_use]
    pub fn anchors(&self) -> &[NamedAnchor] {
        &self.pdf_metadata.anchors
    }

    /// Returns document-level PDF/XMP metadata (`title`, `language`, `authors`, etc.).
    #[must_use]
    pub fn metadata(&self) -> &DocumentMetadata {
        &self.pdf_metadata.document_metadata
    }

    /// Returns the effective document title, if set.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.pdf_metadata
            .document_metadata
            .title
            .as_deref()
            .or(self.pdf_metadata.title.as_deref())
    }

    /// Returns the target PDF conformance / accessibility / archival standard.
    #[must_use]
    pub const fn pdf_standard(&self) -> PdfStandard {
        self.pdf_metadata.standard
    }

    /// Returns the explicit deterministic creation date, if any.
    #[must_use]
    pub const fn creation_date(&self) -> Option<PdfDateTime> {
        self.pdf_metadata.creation_date
    }

    /// Returns embedded file attachments queued on this document.
    #[must_use]
    pub fn attachments(&self) -> &[PdfAttachment] {
        &self.pdf_metadata.attachments
    }

    /// Serializes this entire [`Document`] into deterministic PDF bytes.
    ///
    /// # Errors
    /// Returns [`ChartaError::Pdf`] if the document is empty or fails validation/serialization.
    pub fn to_pdf(&self) -> Result<Vec<u8>, ChartaError> {
        emit_pdf_with_metadata(&self.display_lists, &self.pdf_metadata).map_err(ChartaError::Pdf)
    }

    /// Slices and/or reorders pages by zero-based index into a new [`Document`],
    /// remapping internal links, named anchors, and bookmarks while preserving
    /// surviving logical structure nodes (pruned automatically at emission time).
    ///
    /// Duplicate indices are permitted (e.g., `&[0, 0, 1]`).
    ///
    /// # Errors
    /// Returns [`ChartaError::Pdf`] if `page_indices` is empty or contains an out-of-range index.
    pub fn slice_pages(&self, page_indices: &[usize]) -> Result<Self, ChartaError> {
        if page_indices.is_empty() {
            return Err(ChartaError::Pdf(PdfError::EmptyDocument));
        }

        let total = self.display_lists.len();
        let mut old_to_new: HashMap<usize, usize> = HashMap::with_capacity(page_indices.len());
        for (new_idx, &old_idx) in page_indices.iter().enumerate() {
            if old_idx >= total {
                return Err(ChartaError::Pdf(PdfError::Validation(vec![format!(
                    "page index {old_idx} is out of range (document has {total} pages)"
                )])));
            }
            old_to_new.entry(old_idx).or_insert(new_idx);
        }

        let mut new_pages = Vec::with_capacity(page_indices.len());
        let mut new_display_lists = Vec::with_capacity(page_indices.len());

        for (new_idx, &old_idx) in page_indices.iter().enumerate() {
            let mut info = self.pages[old_idx].clone();
            info.index = new_idx;
            info.page_number = new_idx + 1;
            new_pages.push(info);

            let mut dl = self.display_lists[old_idx].clone();
            dl.page_number = new_idx + 1;
            dl.links.retain_mut(|link| match &mut link.target {
                LinkTarget::Uri(_) => true,
                LinkTarget::Internal { page_index, .. } => {
                    if let Some(&mapped) = old_to_new.get(page_index) {
                        *page_index = mapped;
                        true
                    } else {
                        false
                    }
                }
            });
            new_display_lists.push(dl);
        }

        let new_bookmarks = self
            .pdf_metadata
            .bookmarks
            .iter()
            .filter_map(|bm| {
                let mapped = *old_to_new.get(&bm.page_index)?;
                let mut cloned = bm.clone();
                cloned.page_index = mapped;
                Some(cloned)
            })
            .collect();

        let new_anchors = self
            .pdf_metadata
            .anchors
            .iter()
            .filter_map(|anchor| {
                let mapped = *old_to_new.get(&anchor.page_index)?;
                let mut cloned = anchor.clone();
                cloned.page_index = mapped;
                Some(cloned)
            })
            .collect();

        let mut new_meta = self.pdf_metadata.clone();
        new_meta.bookmarks = new_bookmarks;
        new_meta.anchors = new_anchors;

        Ok(Self {
            pages: new_pages,
            display_lists: new_display_lists,
            pdf_metadata: new_meta,
        })
    }

    /// Serializes a sliced and/or reordered subset of pages directly into deterministic PDF bytes.
    ///
    /// # Errors
    /// Returns [`ChartaError::Pdf`] if `page_indices` is empty, out of range, or PDF emission fails.
    pub fn to_pdf_pages(&self, page_indices: &[usize]) -> Result<Vec<u8>, ChartaError> {
        self.slice_pages(page_indices)?.to_pdf()
    }

    /// Combines multiple laid-out [`Document`]s into a single deterministic [`Document`],
    /// preserving each page's physical size/orientation, re-indexing page numbers, bookmarks,
    /// internal links, named destinations, and logical structure trees, and deduplicating or
    /// disambiguating colliding anchor names, structure IDs, attachments, and embedded SVG fonts.
    ///
    /// # Errors
    /// Returns [`ChartaError::Pdf`] if `docs` is empty or contains zero total pages.
    #[allow(clippy::too_many_lines)]
    pub fn merge(docs: &[&Self]) -> Result<Self, ChartaError> {
        let total_pages: usize = docs.iter().map(|d| d.display_lists.len()).sum();
        if docs.is_empty() || total_pages == 0 {
            return Err(ChartaError::Pdf(PdfError::EmptyDocument));
        }

        let merged_standard = docs
            .iter()
            .map(|d| d.pdf_metadata.standard)
            .reduce(merge_pdf_standards)
            .unwrap_or_default();

        let mut merged_doc_meta = DocumentMetadata::default();
        for doc in docs {
            merge_into_metadata(&mut merged_doc_meta, &doc.pdf_metadata.document_metadata);
        }
        let merged_title = merged_doc_meta
            .title
            .clone()
            .or_else(|| docs.iter().find_map(|d| d.pdf_metadata.title.clone()));
        let merged_xmp = docs.iter().any(|d| d.pdf_metadata.xmp_metadata);
        let merged_creation_date = docs.iter().find_map(|d| d.pdf_metadata.creation_date);
        let merged_svg_disable_system_fonts =
            docs.iter().any(|d| d.pdf_metadata.svg_disable_system_fonts);

        let any_tagged = merged_standard.enables_tagging()
            || docs.iter().any(|d| !d.pdf_metadata.struct_tree.is_empty());

        let mut merged_struct_tree = if any_tagged {
            StructTree {
                nodes: vec![StructNode {
                    parent: None,
                    children: Vec::new(),
                    role: StructRole::Document,
                    id: None,
                    lang: merged_doc_meta.language.clone(),
                    alt_text: None,
                    expanded: None,
                    actual_text: None,
                }],
                lang: merged_doc_meta.language.clone(),
            }
        } else {
            StructTree::default()
        };

        let mut merged_pages = Vec::with_capacity(total_pages);
        let mut merged_display_lists = Vec::with_capacity(total_pages);
        let mut merged_bookmarks = Vec::new();
        let mut merged_anchors = Vec::new();
        let mut merged_attachments: Vec<PdfAttachment> = Vec::new();
        let mut merged_svg_fonts: Vec<Arc<[u8]>> = Vec::new();

        let mut seen_anchors: HashSet<String> = HashSet::new();
        let mut seen_struct_ids: HashSet<String> = HashSet::new();
        let mut seen_attachments: HashMap<String, (Vec<u8>, Option<String>)> = HashMap::new();
        let mut seen_attachment_names: HashSet<String> = HashSet::new();
        let mut seen_font_keys: HashSet<(usize, u64)> = HashSet::new();

        for (doc_idx, doc) in docs.iter().enumerate() {
            let page_offset = merged_display_lists.len();

            // Merge logical structure tree nodes under the synthetic root `Document` node as `Part`.
            let struct_offset = if any_tagged && !doc.pdf_metadata.struct_tree.is_empty() {
                Some(append_struct_tree(
                    &mut merged_struct_tree,
                    &doc.pdf_metadata.struct_tree,
                    doc.pdf_metadata.document_metadata.language.as_deref(),
                    doc_idx,
                    &mut seen_struct_ids,
                ))
            } else {
                None
            };

            // Disambiguate colliding HTML anchor names deterministically across merged docs.
            let mut anchor_remap: HashMap<String, String> = HashMap::new();
            for anchor in &doc.pdf_metadata.anchors {
                if anchor.page_index >= doc.display_lists.len() {
                    continue;
                }
                let unique_name = if let Some(existing) = anchor_remap.get(&anchor.name) {
                    existing.clone()
                } else {
                    let chosen = unique_suffixed(&anchor.name, doc_idx + 1, &mut seen_anchors);
                    anchor_remap.insert(anchor.name.clone(), chosen.clone());
                    chosen
                };
                merged_anchors.push(NamedAnchor {
                    name: unique_name,
                    page_index: page_offset + anchor.page_index,
                    x: anchor.x,
                    y: anchor.y,
                });
            }

            // Re-index bookmarks.
            for bm in &doc.pdf_metadata.bookmarks {
                if bm.page_index >= doc.display_lists.len() {
                    continue;
                }
                let mut cloned = bm.clone();
                cloned.page_index += page_offset;
                merged_bookmarks.push(cloned);
            }

            // Re-index pages and display lists.
            for (local_idx, info) in doc.pages.iter().enumerate() {
                let mut cloned = info.clone();
                cloned.index = page_offset + local_idx;
                cloned.page_number = page_offset + local_idx + 1;
                merged_pages.push(cloned);
            }

            for (local_idx, dl) in doc.display_lists.iter().enumerate() {
                let mut cloned = dl.clone();
                cloned.page_number = page_offset + local_idx + 1;
                if let Some(offset) = struct_offset {
                    offset_display_list_tags(&mut cloned, offset);
                }
                for link in &mut cloned.links {
                    if let LinkTarget::Internal {
                        page_index, anchor, ..
                    } = &mut link.target
                    {
                        *page_index += page_offset;
                        if let Some(name) = anchor.as_mut()
                            && let Some(remapped) = anchor_remap.get(name.as_str())
                        {
                            *name = remapped.clone();
                        }
                    }
                    if let Some(offset) = struct_offset
                        && let Some(sid) = link.struct_node.as_mut()
                    {
                        sid.0 = sid.0.saturating_add(offset);
                    }
                }
                merged_display_lists.push(cloned);
            }

            // Deduplicate identical attachments or disambiguate colliding filenames.
            for att in &doc.pdf_metadata.attachments {
                let trimmed = att.filename.trim();
                if let Some((existing_data, existing_mime)) = seen_attachments.get(trimmed)
                    && existing_data == &att.data
                    && existing_mime == &att.mime_type
                {
                    continue;
                }
                let final_name = unique_filename(trimmed, &mut seen_attachment_names);
                seen_attachments.insert(
                    final_name.clone(),
                    (att.data.clone(), att.mime_type.clone()),
                );
                let mut cloned = att.clone();
                cloned.filename = final_name;
                merged_attachments.push(cloned);
            }

            // Deduplicate embedded SVG SFNT fonts by (byte_len, fnv1a_64).
            for font in &doc.pdf_metadata.svg_fonts {
                let key = (font.len(), fnv1a_64(font));
                if seen_font_keys.insert(key) {
                    merged_svg_fonts.push(Arc::clone(font));
                }
            }
        }

        let pdf_metadata = PdfDocumentMetadata {
            title: merged_title,
            document_metadata: merged_doc_meta,
            standard: merged_standard,
            xmp_metadata: merged_xmp,
            creation_date: merged_creation_date,
            attachments: merged_attachments,
            struct_tree: merged_struct_tree,
            bookmarks: merged_bookmarks,
            anchors: merged_anchors,
            svg_fonts: merged_svg_fonts,
            svg_disable_system_fonts: merged_svg_disable_system_fonts,
        };

        Ok(Self {
            pages: merged_pages,
            display_lists: merged_display_lists,
            pdf_metadata,
        })
    }

    /// Merges multiple [`Document`]s and immediately serializes them to deterministic PDF bytes.
    ///
    /// # Errors
    /// Returns [`ChartaError::Pdf`] if `docs` is empty, empty of pages, or fails validation/serialization.
    pub fn merge_to_pdf(docs: &[&Self]) -> Result<Vec<u8>, ChartaError> {
        Self::merge(docs)?.to_pdf()
    }

    /// Stamps `overlay` onto every page of `self`, cycling overlay pages modulo
    /// `overlay.page_count()` (so a 1-page watermark or letterhead stamps every page,
    /// and a 2-page recto/verso template alternates across odd and even pages).
    ///
    /// All overlay draw commands are automatically retagged as PDF artifacts
    /// ([`ArtifactKind::Background`] for [`OverlayMode::Background`],
    /// [`ArtifactKind::PaginationOther`] for [`OverlayMode::Foreground`]) so strict
    /// `PDF/UA-1` and `PDF/A-2a/3a` conformance is preserved without duplicating
    /// screen-reader content or breaking the logical structure tree.
    ///
    /// # Errors
    /// Returns [`ChartaError::Pdf`] if either `self` or `overlay` contains zero pages.
    pub fn overlay(&self, overlay: &Self, mode: OverlayMode) -> Result<Self, ChartaError> {
        use charta_paint::DrawCommand;

        if self.display_lists.is_empty() || overlay.display_lists.is_empty() {
            return Err(ChartaError::Pdf(PdfError::EmptyDocument));
        }

        let artifact_tag = match mode {
            OverlayMode::Background => FragmentTag::Artifact(ArtifactKind::Background),
            OverlayMode::Foreground => FragmentTag::Artifact(ArtifactKind::PaginationOther),
        };

        let mut new_display_lists = Vec::with_capacity(self.display_lists.len());
        let ov_len = overlay.display_lists.len();

        for (idx, base_dl) in self.display_lists.iter().enumerate() {
            let ov_dl = &overlay.display_lists[idx % ov_len];
            let mut ov_cmds = ov_dl.commands.clone();
            rewrite_overlay_commands(&mut ov_cmds, artifact_tag);

            // If the base page has a prepress trim_box offset (bleed/marks) and the overlay
            // does not, translate the overlay onto the base page's trim area.
            let needs_trim_translate = match (base_dl.trim_box, ov_dl.trim_box) {
                (Some(base_trim), None)
                    if base_trim.x.raw().abs() > 1e-3 || base_trim.y.raw().abs() > 1e-3 =>
                {
                    Some((base_trim.x.raw(), base_trim.y.raw()))
                }
                _ => None,
            };

            let mut combined = Vec::with_capacity(base_dl.commands.len() + ov_cmds.len() + 4);
            match mode {
                OverlayMode::Background => {
                    if let Some((tx, ty)) = needs_trim_translate {
                        combined.push(DrawCommand::PushTransform([1.0, 0.0, 0.0, 1.0, tx, ty]));
                    }
                    combined.extend(ov_cmds);
                    if needs_trim_translate.is_some() {
                        combined.push(DrawCommand::PopTransform);
                    }
                    combined.push(DrawCommand::SetActiveCmyk(None));
                    combined.extend(base_dl.commands.iter().cloned());
                }
                OverlayMode::Foreground => {
                    combined.extend(base_dl.commands.iter().cloned());
                    combined.push(DrawCommand::SetActiveCmyk(None));
                    if let Some((tx, ty)) = needs_trim_translate {
                        combined.push(DrawCommand::PushTransform([1.0, 0.0, 0.0, 1.0, tx, ty]));
                    }
                    combined.extend(ov_cmds);
                    if needs_trim_translate.is_some() {
                        combined.push(DrawCommand::PopTransform);
                    }
                    combined.push(DrawCommand::SetActiveCmyk(None));
                }
            }

            let mut cloned_dl = base_dl.clone();
            cloned_dl.commands = combined;
            new_display_lists.push(cloned_dl);
        }

        let mut new_meta = self.pdf_metadata.clone();
        let mut seen_font_keys: HashSet<(usize, u64)> = new_meta
            .svg_fonts
            .iter()
            .map(|f| (f.len(), fnv1a_64(f)))
            .collect();
        for font in &overlay.pdf_metadata.svg_fonts {
            let key = (font.len(), fnv1a_64(font));
            if seen_font_keys.insert(key) {
                new_meta.svg_fonts.push(Arc::clone(font));
            }
        }

        Ok(Self {
            pages: self.pages.clone(),
            display_lists: new_display_lists,
            pdf_metadata: new_meta,
        })
    }
}

const fn merge_pdf_standards(a: PdfStandard, b: PdfStandard) -> PdfStandard {
    use PdfStandard::{PdfA2a, PdfA2b, PdfA3a, PdfA3b, PdfA4, PdfA4e, PdfA4f, Standard, Tagged};
    match (a, b) {
        (Tagged | PdfA2a, PdfA2b) | (PdfA2b, Tagged | PdfA2a) => PdfA2a,
        (Tagged | PdfA3a | PdfA2a, PdfA3b)
        | (PdfA3b, Tagged | PdfA3a | PdfA2a)
        | (PdfA2a | PdfA2b, PdfA3a)
        | (PdfA3a, PdfA2a | PdfA2b) => PdfA3a,
        (Standard | Tagged, x) | (x, Standard | Tagged) => x,
        (PdfA2b, PdfA3b) | (PdfA3b, PdfA2b) => PdfA3b,
        (PdfA4 | PdfA4e, PdfA4f) | (PdfA4f, PdfA4 | PdfA4e) => PdfA4f,
        (PdfA4, PdfA4e) | (PdfA4e, PdfA4) => PdfA4e,
        // Identical standards stay unchanged; incompatible pairs (e.g., PDF 2.0 PDF/A-4 + PDF 1.7 PDF/UA-1) keep the first document's standard.
        (first, _) => first,
    }
}

fn merge_into_metadata(target: &mut DocumentMetadata, src: &DocumentMetadata) {
    if target.title.as_deref().is_none_or(str::is_empty)
        && let Some(t) = src.title.as_ref().filter(|s| !s.is_empty())
    {
        target.title = Some(t.clone());
    }
    if target.description.as_deref().is_none_or(str::is_empty)
        && let Some(d) = src.description.as_ref().filter(|s| !s.is_empty())
    {
        target.description = Some(d.clone());
    }
    for author in &src.authors {
        if !author.is_empty() && !target.authors.contains(author) {
            target.authors.push(author.clone());
        }
    }
    for kw in &src.keywords {
        if !kw.is_empty() && !target.keywords.contains(kw) {
            target.keywords.push(kw.clone());
        }
    }
    if target.language.as_deref().is_none_or(str::is_empty)
        && let Some(lang) = src.language.as_ref().filter(|s| !s.is_empty())
    {
        target.language = Some(lang.clone());
    }
    if target.creator.as_deref().is_none_or(str::is_empty)
        && let Some(creator) = src.creator.as_ref().filter(|s| !s.is_empty())
    {
        target.creator = Some(creator.clone());
    }
    if target.text_direction.is_none() {
        target.text_direction = src.text_direction;
    }
}

fn append_struct_tree(
    merged: &mut StructTree,
    src: &StructTree,
    doc_lang: Option<&str>,
    doc_idx: usize,
    seen_ids: &mut HashSet<String>,
) -> u32 {
    let offset = u32::try_from(merged.nodes.len()).unwrap_or(u32::MAX);
    let mut id_remap: HashMap<String, String> = HashMap::new();

    for node in &src.nodes {
        if let Some(raw_id) = node.id.as_deref().filter(|s| !s.is_empty())
            && !id_remap.contains_key(raw_id)
        {
            let unique = unique_suffixed(raw_id, doc_idx + 1, seen_ids);
            id_remap.insert(raw_id.to_owned(), unique);
        }
    }

    for (local_idx, node) in src.nodes.iter().enumerate() {
        let mut cloned = node.clone();
        if local_idx == 0 {
            cloned.role = StructRole::Part;
            cloned.parent = Some(StructNodeId(0));
            if cloned.lang.is_none()
                && let Some(lang) = doc_lang.filter(|s| !s.is_empty())
                && merged.lang.as_deref() != Some(lang)
            {
                cloned.lang = Some(lang.to_owned());
            }
        } else {
            cloned.parent = cloned
                .parent
                .map(|p| StructNodeId(p.0.saturating_add(offset)));
        }
        for child in &mut cloned.children {
            child.0 = child.0.saturating_add(offset);
        }
        if let Some(raw_id) = cloned.id.as_ref()
            && let Some(remapped) = id_remap.get(raw_id.as_str())
        {
            cloned.id = Some(remapped.clone());
        }
        match &mut cloned.role {
            StructRole::TH { headers, .. } | StructRole::TD { headers, .. } => {
                for h in headers {
                    if let Some(remapped) = id_remap.get(h.as_str()) {
                        *h = remapped.clone();
                    }
                }
            }
            _ => {}
        }
        merged.nodes.push(cloned);
    }

    merged.nodes[0].children.push(StructNodeId(offset));
    offset
}

fn offset_display_list_tags(dl: &mut PageDisplayList, offset: u32) {
    use charta_paint::DrawCommand;

    let shift_tag = |tag: &mut FragmentTag| {
        if let FragmentTag::Struct(sid) = tag {
            sid.0 = sid.0.saturating_add(offset);
        }
    };

    for cmd in &mut dl.commands {
        match cmd {
            DrawCommand::FillRect { tag, .. }
            | DrawCommand::FillRoundedRect { tag, .. }
            | DrawCommand::FillLinearGradient { tag, .. }
            | DrawCommand::FillRadialGradient { tag, .. }
            | DrawCommand::FillConicGradient { tag, .. }
            | DrawCommand::FillRoundedRing { tag, .. }
            | DrawCommand::StrokeRoundedRect { tag, .. }
            | DrawCommand::StrokeLine { tag, .. }
            | DrawCommand::StrokeWavyLine { tag, .. }
            | DrawCommand::DrawImage { tag, .. } => shift_tag(tag),
            DrawCommand::DrawGlyphRun { run, tag, .. } => {
                shift_tag(tag);
                if let Some(sid) = run.struct_node.as_mut() {
                    sid.0 = sid.0.saturating_add(offset);
                }
                if let Some(sid) = run.link_struct_node.as_mut() {
                    sid.0 = sid.0.saturating_add(offset);
                }
            }
            DrawCommand::PushClip { .. }
            | DrawCommand::PushClipPath { .. }
            | DrawCommand::PushClipOut { .. }
            | DrawCommand::PopClip
            | DrawCommand::SetActiveCmyk(_)
            | DrawCommand::PushOpacity(_)
            | DrawCommand::PopOpacity
            | DrawCommand::PushBlendMode(_)
            | DrawCommand::PopBlendMode
            | DrawCommand::PushTransform(_)
            | DrawCommand::PopTransform => {}
        }
    }
}

fn rewrite_overlay_commands(commands: &mut [charta_paint::DrawCommand], artifact_tag: FragmentTag) {
    use charta_paint::DrawCommand;

    for cmd in commands {
        match cmd {
            DrawCommand::FillRect { tag, .. }
            | DrawCommand::FillRoundedRect { tag, .. }
            | DrawCommand::FillLinearGradient { tag, .. }
            | DrawCommand::FillRadialGradient { tag, .. }
            | DrawCommand::FillConicGradient { tag, .. }
            | DrawCommand::FillRoundedRing { tag, .. }
            | DrawCommand::StrokeRoundedRect { tag, .. }
            | DrawCommand::StrokeLine { tag, .. }
            | DrawCommand::StrokeWavyLine { tag, .. }
            | DrawCommand::DrawImage { tag, .. } => *tag = artifact_tag,
            DrawCommand::DrawGlyphRun { run, tag, .. } => {
                *tag = artifact_tag;
                run.struct_node = None;
                run.link_struct_node = None;
                run.link_href = None;
            }
            DrawCommand::PushClip { .. }
            | DrawCommand::PushClipPath { .. }
            | DrawCommand::PushClipOut { .. }
            | DrawCommand::PopClip
            | DrawCommand::SetActiveCmyk(_)
            | DrawCommand::PushOpacity(_)
            | DrawCommand::PopOpacity
            | DrawCommand::PushBlendMode(_)
            | DrawCommand::PopBlendMode
            | DrawCommand::PushTransform(_)
            | DrawCommand::PopTransform => {}
        }
    }
}

fn unique_suffixed(base: &str, doc_num: usize, seen: &mut HashSet<String>) -> String {
    if seen.insert(base.to_owned()) {
        return base.to_owned();
    }
    let candidate = format!("{base}-doc{doc_num}");
    if seen.insert(candidate.clone()) {
        return candidate;
    }
    let mut seq = 2_usize;
    loop {
        let next = format!("{base}-doc{doc_num}-{seq}");
        if seen.insert(next.clone()) {
            return next;
        }
        seq += 1;
    }
}

fn unique_filename(base: &str, seen: &mut HashSet<String>) -> String {
    if seen.insert(base.to_owned()) {
        return base.to_owned();
    }
    let (stem, ext) = match base.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (base, None),
    };
    let mut seq = 2_usize;
    loop {
        let candidate = match ext {
            Some(e) => format!("{stem}-{seq}.{e}"),
            None => format!("{stem}-{seq}"),
        };
        if seen.insert(candidate.clone()) {
            return candidate;
        }
        seq += 1;
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for chunk in bytes.chunks(8) {
        let mut word = 0_u64;
        for (i, &b) in chunk.iter().enumerate() {
            word |= u64::from(b) << (i * 8);
        }
        hash ^= word;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= bytes.len() as u64;
    hash.wrapping_mul(0x0100_0000_01b3)
}
