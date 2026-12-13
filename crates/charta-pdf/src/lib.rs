//! Pure-Rust PDF backend for Charta.
//!
//! Currently ships a minimal, deterministic PDF 1.4 emitter so the workspace
//! builds and produces real multi-page PDFs with zero external dependencies.
//! In Phase 1b we will back this crate with `krilla` + `krilla-svg` for full
//! OpenType font subsetting, Unicode shaping, images, SVG, links, and PDF/UA.

use charta_paint::{DrawCommand, PageDisplayList};
use std::fmt::Write as _;
use std::io::Write as _;
use thiserror::Error;

/// Errors emitted while serializing PDF bytes.
#[derive(Debug, Error)]
pub enum PdfError {
    #[error("cannot emit a PDF with zero pages")]
    EmptyDocument,
}

/// Serializes display lists into a deterministic PDF 1.4 byte buffer.
///
/// # Errors
/// Returns [`PdfError::EmptyDocument`] if `pages` is empty.
pub fn emit_pdf(pages: &[PageDisplayList]) -> Result<Vec<u8>, PdfError> {
    if pages.is_empty() {
        return Err(PdfError::EmptyDocument);
    }

    // Object numbering:
    // 1: Catalog
    // 2: Pages
    // 3: Standard Type1 Helvetica Font
    // For each page i (0-based):
    //   page_obj    = 4 + 2*i
    //   content_obj = 5 + 2*i
    let mut out: Vec<u8> = Vec::with_capacity(1024 + pages.len() * 512);
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<usize> = Vec::with_capacity(3 + pages.len() * 2);

    // 1: Catalog
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // 2: Pages
    offsets.push(out.len());
    let kids: String = (0..pages.len())
        .map(|i| format!("{} 0 R", 4 + i * 2))
        .collect::<Vec<_>>()
        .join(" ");
    let _ = writeln!(
        out,
        "2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {} >>\nendobj",
        pages.len()
    );

    // 3: Font (built-in Helvetica for the Phase 1a skeleton)
    offsets.push(out.len());
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    );

    // Pages + content streams
    for (i, page) in pages.iter().enumerate() {
        let page_id = 4 + i * 2;
        let content_id = page_id + 1;
        let w = page.size.width.raw();
        let h = page.size.height.raw();

        let stream = build_content_stream(page, h);

        offsets.push(out.len());
        let _ = writeln!(
            out,
            "{page_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w:.2} {h:.2}] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>\nendobj"
        );

        offsets.push(out.len());
        let _ = writeln!(
            out,
            "{content_id} 0 obj\n<< /Length {} >>\nstream\n{stream}endstream\nendobj",
            stream.len()
        );
    }

    // Xref table
    let xref_offset = out.len();
    let total_objs = offsets.len() + 1;
    let _ = writeln!(out, "xref\n0 {total_objs}\n0000000000 65535 f ");
    for offset in &offsets {
        let _ = writeln!(out, "{offset:010} 00000 n ");
    }

    let _ = writeln!(
        out,
        "trailer\n<< /Size {total_objs} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF"
    );

    Ok(out)
}

fn build_content_stream(page: &PageDisplayList, page_height: f32) -> String {
    let mut s = String::new();
    for cmd in &page.commands {
        match cmd {
            DrawCommand::FillRect { rect, color } => {
                let r = f32::from(color.r) / 255.0;
                let g = f32::from(color.g) / 255.0;
                let b = f32::from(color.b) / 255.0;
                // PDF origin is bottom-left; layout origin is top-left.
                let pdf_y = page_height - rect.y.raw() - rect.height.raw();
                let _ = writeln!(
                    s,
                    "q {r:.3} {g:.3} {b:.3} rg {:.2} {pdf_y:.2} {:.2} {:.2} re f Q",
                    rect.x.raw(),
                    rect.width.raw(),
                    rect.height.raw()
                );
            }
            DrawCommand::DrawText {
                x,
                y,
                font_size,
                color,
                text,
            } => {
                let r = f32::from(color.r) / 255.0;
                let g = f32::from(color.g) / 255.0;
                let b = f32::from(color.b) / 255.0;
                let pdf_y = page_height - y.raw();
                let escaped = escape_pdf_string(text);
                let _ = writeln!(
                    s,
                    "BT {r:.3} {g:.3} {b:.3} rg /F1 {:.2} Tf {:.2} {pdf_y:.2} Td ({escaped}) Tj ET",
                    font_size.raw(),
                    x.raw()
                );
            }
        }
    }
    s
}

fn escape_pdf_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            _ => out.push('?'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use charta_css::{Color, PageSize, Pt};

    #[test]
    fn emits_valid_pdf_header_and_eof() {
        let page = PageDisplayList {
            page_number: 1,
            size: PageSize::A4,
            commands: vec![DrawCommand::DrawText {
                x: Pt(72.0),
                y: Pt(72.0),
                font_size: Pt(14.0),
                color: Color::BLACK,
                text: "Hello, Charta!".into(),
            }],
        };

        let bytes = emit_pdf(&[page]).unwrap();
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        assert!(bytes.ends_with(b"%%EOF\n"));
    }
}
