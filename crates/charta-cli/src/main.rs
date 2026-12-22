//! Command-line interface for Charta.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

fn print_usage() {
    eprintln!(
        "Usage: charta <input.html> [-o <output.pdf>] [--tagged | --pdf-ua | --pdf-a2b | --pdf-a3b] [--xmp] [--title <T>] [--lang <L>] [--author <A>] [--description <D>] [--creation-date <ISO8601>] [--attach <FILE>] [--attach-factur-x <XML>] [--profile] [--flamegraph <out.svg>] [--folded <out.folded>] [--runs <N>] [-V | --version]"
    );
}

fn infer_attachment_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("xml") => "text/xml",
        Some("json") => "application/json",
        Some("csv") => "text/csv",
        Some("txt") => "text/plain",
        Some("html" | "htm") => "text/html",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

#[allow(clippy::too_many_lines)]
fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("charta {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print_usage();
        return ExitCode::SUCCESS;
    }

    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut show_profile = false;
    let mut flamegraph_path: Option<PathBuf> = None;
    let mut folded_path: Option<PathBuf> = None;
    let mut runs: usize = 1;
    let mut pdf_standard = charta_pdf::PdfStandard::Standard;
    let mut xmp_metadata = false;
    let mut meta_overrides = charta_pdf::PdfMetadata::default();
    let mut creation_date: Option<charta_pdf::PdfDateTime> = None;
    let mut attachments: Vec<charta_pdf::PdfAttachment> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" | "--output" => {
                i += 1;
                if i < args.len() {
                    output = Some(PathBuf::from(&args[i]));
                }
            }
            "--tagged" => {
                pdf_standard = charta_pdf::PdfStandard::Tagged;
            }
            "--pdf-ua" | "--pdf-ua-1" => {
                pdf_standard = charta_pdf::PdfStandard::PdfUa1;
            }
            "--pdf-a2b" | "--pdf-a-2b" => {
                pdf_standard = charta_pdf::PdfStandard::PdfA2b;
            }
            "--pdf-a3b" | "--pdf-a-3b" => {
                pdf_standard = charta_pdf::PdfStandard::PdfA3b;
            }
            "--xmp" => {
                xmp_metadata = true;
            }
            "--title" => {
                i += 1;
                if i < args.len() {
                    meta_overrides.title = Some(args[i].clone());
                }
            }
            "--lang" | "--language" => {
                i += 1;
                if i < args.len() {
                    meta_overrides.language = Some(args[i].clone());
                }
            }
            "--author" => {
                i += 1;
                if i < args.len() {
                    meta_overrides.authors.push(args[i].clone());
                }
            }
            "--description" => {
                i += 1;
                if i < args.len() {
                    meta_overrides.description = Some(args[i].clone());
                }
            }
            "--creation-date" => {
                i += 1;
                if i < args.len() {
                    if let Some(dt) = charta_pdf::PdfDateTime::parse_iso8601(&args[i]) {
                        creation_date = Some(dt);
                    } else {
                        eprintln!("error: invalid ISO 8601 --creation-date: {}", args[i]);
                        return ExitCode::FAILURE;
                    }
                }
            }
            "--attach" => {
                i += 1;
                if i < args.len() {
                    let path = PathBuf::from(&args[i]);
                    let bytes = match fs::read(&path) {
                        Ok(b) => b,
                        Err(err) => {
                            eprintln!("error: failed to read attachment {}: {err}", path.display());
                            return ExitCode::FAILURE;
                        }
                    };
                    let filename = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("attachment.bin")
                        .to_owned();
                    let mime = infer_attachment_mime(&path);
                    let rel = if filename.eq_ignore_ascii_case("factur-x.xml")
                        || filename.eq_ignore_ascii_case("zugferd-invoice.xml")
                    {
                        charta_pdf::AttachmentRelationship::Alternative
                    } else {
                        charta_pdf::AttachmentRelationship::Data
                    };
                    attachments.push(
                        charta_pdf::PdfAttachment::new(filename.clone(), bytes)
                            .with_mime_type(mime)
                            .with_description(format!("Embedded attachment: {filename}"))
                            .with_relationship(rel),
                    );
                }
            }
            "--attach-factur-x" | "--attach-zugferd" => {
                i += 1;
                if i < args.len() {
                    let path = PathBuf::from(&args[i]);
                    let bytes = match fs::read(&path) {
                        Ok(b) => b,
                        Err(err) => {
                            eprintln!(
                                "error: failed to read Factur-X XML {}: {err}",
                                path.display()
                            );
                            return ExitCode::FAILURE;
                        }
                    };
                    attachments.push(charta_pdf::PdfAttachment::factur_x(bytes));
                }
            }
            "--profile" => {
                show_profile = true;
            }
            "--flamegraph" => {
                i += 1;
                if i < args.len() {
                    flamegraph_path = Some(PathBuf::from(&args[i]));
                }
            }
            "--folded" => {
                i += 1;
                if i < args.len() {
                    folded_path = Some(PathBuf::from(&args[i]));
                }
            }
            "--runs" => {
                i += 1;
                if i < args.len()
                    && let Ok(parsed) = args[i].parse::<usize>()
                    && parsed >= 1
                {
                    runs = parsed;
                }
            }
            other if !other.starts_with('-') && input.is_none() => {
                input = Some(PathBuf::from(other));
            }
            unknown => {
                eprintln!("error: unrecognized argument: {unknown}");
                print_usage();
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    let Some(input) = input else {
        eprintln!("error: missing <input.html>");
        print_usage();
        return ExitCode::FAILURE;
    };
    let output = output.unwrap_or_else(|| input.with_extension("pdf"));

    let html = match fs::read_to_string(&input) {
        Ok(content) => content,
        Err(err) => {
            eprintln!("error: failed to read {}: {err}", input.display());
            return ExitCode::FAILURE;
        }
    };

    let options = charta_pdf::RenderOptions {
        base_dir: input.parent().map(Path::to_path_buf),
        pdf_standard,
        xmp_metadata,
        metadata: meta_overrides,
        creation_date,
        attachments,
        ..charta_pdf::RenderOptions::default()
    };

    let init_start = Instant::now();
    let engine = charta_pdf::Engine::new();
    let init_ms = init_start.elapsed().as_secs_f64() * 1000.0;

    let mut last_pdf = Vec::new();
    let mut last_profile = charta_pdf::RenderProfile::default();
    let mut render_times_ms = Vec::with_capacity(runs);

    for _ in 0..runs {
        match engine.render_html_profiled(&html, &options) {
            Ok((bytes, profile)) => {
                render_times_ms.push(profile.total_us as f64 / 1000.0);
                last_pdf = bytes;
                last_profile = profile;
            }
            Err(err) => {
                eprintln!("error: render failed: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    if let Err(err) = fs::write(&output, &last_pdf) {
        eprintln!("error: failed to write {}: {err}", output.display());
        return ExitCode::FAILURE;
    }

    let total_cold_ms = init_ms + render_times_ms[0];
    if runs > 1 {
        let mut sorted = render_times_ms.clone();
        sorted.sort_by(f64::total_cmp);
        let median_ms = sorted[sorted.len() / 2];
        eprintln!(
            "charta: wrote {} ({} bytes) | init: {:.2} ms | warm median ({runs} runs): {:.2} ms",
            output.display(),
            last_pdf.len(),
            init_ms,
            median_ms
        );
    } else {
        eprintln!(
            "charta: wrote {} ({} bytes) in {:.2} ms (engine init: {:.2} ms, render: {:.2} ms)",
            output.display(),
            last_pdf.len(),
            total_cold_ms,
            init_ms,
            render_times_ms[0]
        );
    }

    if show_profile {
        eprint!("{}", last_profile.format_summary());
    }

    if let Some(svg_path) = flamegraph_path {
        let title = format!(
            "Charta Flamegraph — {}",
            input
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("document")
        );
        let svg = last_profile.to_flamegraph_svg(&title);
        if let Err(err) = fs::write(&svg_path, svg) {
            eprintln!(
                "error: failed to write flamegraph {}: {err}",
                svg_path.display()
            );
            return ExitCode::FAILURE;
        }
        eprintln!("charta: wrote flamegraph {}", svg_path.display());
    }

    if let Some(folded) = folded_path {
        if let Err(err) = fs::write(&folded, last_profile.to_folded_stacks()) {
            eprintln!(
                "error: failed to write folded stacks {}: {err}",
                folded.display()
            );
            return ExitCode::FAILURE;
        }
    }

    ExitCode::SUCCESS
}
