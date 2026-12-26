//! Command-line interface for Charta.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const DEFAULT_WATCH_INTERVAL_MS: u64 = 300;
const MAX_WATCH_DEPTH: usize = 6;
const MAX_WATCH_FILES: usize = 2_048;

fn print_usage() {
    eprintln!(
        "Usage:\n  \
         charta <input.html> [-o <output.pdf>] [options]\n  \
         charta watch <input.html> [-o <output.pdf>] [options]\n\n\
         Options:\n  \
         -o, --output <path>         Output PDF path (defaults to <input>.pdf)\n  \
         --css <file.css>            Additional author CSS stylesheet (repeatable)\n  \
         --watch                     Watch input HTML, --css, and local assets and re-render on change\n  \
         --interval-ms <ms>          Poll interval for watch mode (default: {DEFAULT_WATCH_INTERVAL_MS})\n  \
         --once                      In watch mode, perform one render and exit\n  \
         --tagged                    Emit tagged PDF\n  \
         --pdf-ua | --pdf-ua-1       Emit PDF/UA-1 accessible PDF\n  \
         --pdf-a2a | --pdf-a-2a      Emit PDF/A-2a archival + tagged PDF\n  \
         --pdf-a2b | --pdf-a-2b      Emit PDF/A-2b archival PDF\n  \
         --pdf-a3a | --pdf-a-3a      Emit PDF/A-3a archival + tagged PDF\n  \
         --pdf-a3b | --pdf-a-3b      Emit PDF/A-3b archival PDF\n  \
         --pdf-a4  | --pdf-a-4       Emit PDF/A-4 (PDF 2.0) archival PDF\n  \
         --pdf-a4f | --pdf-a-4f      Emit PDF/A-4f (PDF 2.0 + embedded files) PDF\n  \
         --pdf-a4e | --pdf-a-4e      Emit PDF/A-4e (PDF 2.0 engineering) PDF\n  \
         --pdf-standard <name>       Select standard by name (e.g. pdf/a-2a, pdf/a-4, pdf/ua-1)\n  \
         --pages <spec>              Select 1-based page ranges (e.g. 1-3,5 or 2- or -3)\n  \
         --watermark-html <file>     Stamp an HTML document as a foreground watermark on every page\n  \
         --background-html <file>    Stamp an HTML document as a background letterhead behind every page\n  \
         --xmp                       Emit XMP metadata stream\n  \
         --title <T>                 Override document title\n  \
         --lang <L>                  Override document language\n  \
         --author <A>                Add document author (repeatable)\n  \
         --description <D>           Override document description\n  \
         --creation-date <ISO8601>   Deterministic creation/modification date\n  \
         --attach <FILE>             Embed file attachment (repeatable)\n  \
         --attach-factur-x <XML>     Embed Factur-X / ZUGFeRD XML attachment\n  \
         --profile                   Print per-stage render timing summary\n  \
         --flamegraph <out.svg>      Write SVG flamegraph\n  \
         --folded <out.folded>       Write folded stack profile\n  \
         --runs <N>                  Render N times and report warm median (default: 1)\n  \
         -h, --help                  Show this help message\n  \
         -V, --version               Print version"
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttachmentSpec {
    path: PathBuf,
    factur_x: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PageRange {
    /// 1-based inclusive start page (`None` means page 1).
    start: Option<usize>,
    /// 1-based inclusive end page (`None` means last page).
    end: Option<usize>,
}

fn parse_page_spec(spec: &str) -> Result<Vec<PageRange>, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("empty --pages specification".to_owned());
    }
    let mut ranges = Vec::new();
    for part in trimmed.split(',') {
        let token = part.trim();
        if token.is_empty() {
            return Err(format!("invalid empty range in --pages: {spec}"));
        }
        if let Some((left, right)) = token.split_once('-') {
            if right.contains('-') {
                return Err(format!("invalid page range '{token}' in --pages: {spec}"));
            }
            let start = if left.trim().is_empty() {
                None
            } else {
                let n = left
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("invalid page number '{left}' in --pages: {spec}"))?;
                if n == 0 {
                    return Err(format!(
                        "page numbers are 1-based (got 0) in --pages: {spec}"
                    ));
                }
                Some(n)
            };
            let end = if right.trim().is_empty() {
                None
            } else {
                let n = right
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("invalid page number '{right}' in --pages: {spec}"))?;
                if n == 0 {
                    return Err(format!(
                        "page numbers are 1-based (got 0) in --pages: {spec}"
                    ));
                }
                Some(n)
            };
            if start.is_none() && end.is_none() {
                return Err(format!("invalid page range '{token}' in --pages: {spec}"));
            }
            if let (Some(s), Some(e)) = (start, end)
                && s > e
            {
                return Err(format!(
                    "page range start ({s}) exceeds end ({e}) in --pages: {spec}"
                ));
            }
            ranges.push(PageRange { start, end });
        } else {
            let n = token
                .parse::<usize>()
                .map_err(|_| format!("invalid page number '{token}' in --pages: {spec}"))?;
            if n == 0 {
                return Err(format!(
                    "page numbers are 1-based (got 0) in --pages: {spec}"
                ));
            }
            ranges.push(PageRange {
                start: Some(n),
                end: Some(n),
            });
        }
    }
    Ok(ranges)
}

fn resolve_page_indices(ranges: &[PageRange], total_pages: usize) -> Result<Vec<usize>, String> {
    if total_pages == 0 {
        return Err("document has no pages to select".to_owned());
    }
    let mut indices = Vec::new();
    for range in ranges {
        let start = range.start.unwrap_or(1);
        let end = range.end.unwrap_or(total_pages);
        if start > total_pages {
            return Err(format!(
                "requested page {start} is out of range (document has {total_pages} page(s))"
            ));
        }
        if end > total_pages {
            return Err(format!(
                "requested page {end} is out of range (document has {total_pages} page(s))"
            ));
        }
        for page in start..=end {
            indices.push(page - 1);
        }
    }
    Ok(indices)
}

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::struct_excessive_bools)]
struct CliConfig {
    input: PathBuf,
    output: PathBuf,
    css_files: Vec<PathBuf>,
    watch: bool,
    interval_ms: u64,
    once: bool,
    show_profile: bool,
    flamegraph_path: Option<PathBuf>,
    folded_path: Option<PathBuf>,
    runs: usize,
    pdf_standard: charta_pdf::PdfStandard,
    pages: Option<Vec<PageRange>>,
    xmp_metadata: bool,
    meta_overrides: charta_pdf::PdfMetadata,
    creation_date: Option<charta_pdf::PdfDateTime>,
    attachments: Vec<AttachmentSpec>,
    watermark_html: Option<PathBuf>,
    background_html: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq)]
enum ParseOutcome {
    Version,
    Help,
    Run(Box<CliConfig>),
}

#[allow(clippy::too_many_lines)]
fn parse_args(args: &[String]) -> Result<ParseOutcome, String> {
    if args.iter().any(|a| a == "-V" || a == "--version") {
        return Ok(ParseOutcome::Version);
    }
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(ParseOutcome::Help);
    }

    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut css_files: Vec<PathBuf> = Vec::new();
    let mut watch = false;
    let mut interval_ms = DEFAULT_WATCH_INTERVAL_MS;
    let mut once = false;
    let mut show_profile = false;
    let mut flamegraph_path: Option<PathBuf> = None;
    let mut folded_path: Option<PathBuf> = None;
    let mut runs: usize = 1;
    let mut pdf_standard = charta_pdf::PdfStandard::Standard;
    let mut pages: Option<Vec<PageRange>> = None;
    let mut xmp_metadata = false;
    let mut meta_overrides = charta_pdf::PdfMetadata::default();
    let mut creation_date: Option<charta_pdf::PdfDateTime> = None;
    let mut attachments: Vec<AttachmentSpec> = Vec::new();
    let mut watermark_html: Option<PathBuf> = None;
    let mut background_html: Option<PathBuf> = None;

    let mut i = 0;
    if args.first().map(String::as_str) == Some("watch") {
        watch = true;
        i = 1;
    }

    while i < args.len() {
        match args[i].as_str() {
            "-o" | "--output" => {
                i += 1;
                if i < args.len() {
                    output = Some(PathBuf::from(&args[i]));
                } else {
                    return Err("missing value for --output".to_owned());
                }
            }
            "--css" => {
                i += 1;
                if i < args.len() {
                    css_files.push(PathBuf::from(&args[i]));
                } else {
                    return Err("missing value for --css".to_owned());
                }
            }
            "--watch" => {
                watch = true;
            }
            "--interval-ms" => {
                i += 1;
                if i < args.len() {
                    match args[i].parse::<u64>() {
                        Ok(ms) if ms >= 1 => interval_ms = ms,
                        _ => {
                            return Err(format!("invalid --interval-ms value: {}", args[i]));
                        }
                    }
                } else {
                    return Err("missing value for --interval-ms".to_owned());
                }
            }
            "--once" => {
                once = true;
            }
            "--tagged" => {
                pdf_standard = charta_pdf::PdfStandard::Tagged;
            }
            "--pdf-ua" | "--pdf-ua-1" => {
                pdf_standard = charta_pdf::PdfStandard::PdfUa1;
            }
            "--pdf-a2a" | "--pdf-a-2a" => {
                pdf_standard = charta_pdf::PdfStandard::PdfA2a;
            }
            "--pdf-a2b" | "--pdf-a-2b" => {
                pdf_standard = charta_pdf::PdfStandard::PdfA2b;
            }
            "--pdf-a3a" | "--pdf-a-3a" => {
                pdf_standard = charta_pdf::PdfStandard::PdfA3a;
            }
            "--pdf-a3b" | "--pdf-a-3b" => {
                pdf_standard = charta_pdf::PdfStandard::PdfA3b;
            }
            "--pdf-a4" | "--pdf-a-4" => {
                pdf_standard = charta_pdf::PdfStandard::PdfA4;
            }
            "--pdf-a4f" | "--pdf-a-4f" => {
                pdf_standard = charta_pdf::PdfStandard::PdfA4f;
            }
            "--pdf-a4e" | "--pdf-a-4e" => {
                pdf_standard = charta_pdf::PdfStandard::PdfA4e;
            }
            "--pdf-standard" => {
                i += 1;
                if i < args.len() {
                    if let Some(std) = charta_pdf::PdfStandard::parse(&args[i]) {
                        pdf_standard = std;
                    } else {
                        return Err(format!("unknown --pdf-standard value: {}", args[i]));
                    }
                } else {
                    return Err("missing value for --pdf-standard".to_owned());
                }
            }
            "--pages" => {
                i += 1;
                if i < args.len() {
                    pages = Some(parse_page_spec(&args[i])?);
                } else {
                    return Err("missing value for --pages".to_owned());
                }
            }
            "--watermark-html" => {
                i += 1;
                if i < args.len() {
                    watermark_html = Some(PathBuf::from(&args[i]));
                } else {
                    return Err("missing value for --watermark-html".to_owned());
                }
            }
            "--background-html" => {
                i += 1;
                if i < args.len() {
                    background_html = Some(PathBuf::from(&args[i]));
                } else {
                    return Err("missing value for --background-html".to_owned());
                }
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
                        return Err(format!("invalid ISO 8601 --creation-date: {}", args[i]));
                    }
                }
            }
            "--attach" => {
                i += 1;
                if i < args.len() {
                    attachments.push(AttachmentSpec {
                        path: PathBuf::from(&args[i]),
                        factur_x: false,
                    });
                }
            }
            "--attach-factur-x" | "--attach-zugferd" => {
                i += 1;
                if i < args.len() {
                    attachments.push(AttachmentSpec {
                        path: PathBuf::from(&args[i]),
                        factur_x: true,
                    });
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
                return Err(format!("unrecognized argument: {unknown}"));
            }
        }
        i += 1;
    }

    let Some(input) = input else {
        return Err("missing <input.html>".to_owned());
    };
    let output = output.unwrap_or_else(|| input.with_extension("pdf"));

    Ok(ParseOutcome::Run(Box::new(CliConfig {
        input,
        output,
        css_files,
        watch,
        interval_ms,
        once,
        show_profile,
        flamegraph_path,
        folded_path,
        runs,
        pdf_standard,
        pages,
        xmp_metadata,
        meta_overrides,
        creation_date,
        attachments,
        watermark_html,
        background_html,
    })))
}

fn load_attachments(specs: &[AttachmentSpec]) -> Result<Vec<charta_pdf::PdfAttachment>, String> {
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let bytes = fs::read(&spec.path).map_err(|err| {
            let kind = if spec.factur_x {
                "Factur-X XML"
            } else {
                "attachment"
            };
            format!("failed to read {kind} {}: {err}", spec.path.display())
        })?;
        if spec.factur_x {
            out.push(charta_pdf::PdfAttachment::factur_x(bytes));
        } else {
            let filename = spec
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("attachment.bin")
                .to_owned();
            let mime = infer_attachment_mime(&spec.path);
            let rel = if filename.eq_ignore_ascii_case("factur-x.xml")
                || filename.eq_ignore_ascii_case("zugferd-invoice.xml")
            {
                charta_pdf::AttachmentRelationship::Alternative
            } else {
                charta_pdf::AttachmentRelationship::Data
            };
            out.push(
                charta_pdf::PdfAttachment::new(filename.clone(), bytes)
                    .with_mime_type(mime)
                    .with_description(format!("Embedded attachment: {filename}"))
                    .with_relationship(rel),
            );
        }
    }
    Ok(out)
}

fn resolve_base_dir(input: &Path) -> Option<PathBuf> {
    input.parent().map(|p| {
        if p.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            p.to_path_buf()
        }
    })
}

#[derive(Default)]
struct LoadedOverlay {
    html: String,
    options: charta_pdf::RenderOptions,
}

#[derive(Default)]
struct OverlayInputs {
    background: Option<LoadedOverlay>,
    watermark: Option<LoadedOverlay>,
}

impl OverlayInputs {
    const fn is_empty(&self) -> bool {
        self.background.is_none() && self.watermark.is_none()
    }
}

fn load_overlay_input(path: &Path, label: &str) -> Result<LoadedOverlay, String> {
    let html = fs::read_to_string(path)
        .map_err(|err| format!("failed to read {label} {}: {err}", path.display()))?;
    let options = charta_pdf::RenderOptions {
        base_dir: resolve_base_dir(path),
        ..charta_pdf::RenderOptions::default()
    };
    Ok(LoadedOverlay { html, options })
}

fn load_render_inputs(
    config: &CliConfig,
) -> Result<(String, charta_pdf::RenderOptions, OverlayInputs), String> {
    let html = fs::read_to_string(&config.input)
        .map_err(|err| format!("failed to read {}: {err}", config.input.display()))?;

    let mut extra_stylesheets = Vec::with_capacity(config.css_files.len());
    for css_path in &config.css_files {
        let css = fs::read_to_string(css_path)
            .map_err(|err| format!("failed to read CSS {}: {err}", css_path.display()))?;
        extra_stylesheets.push(css);
    }

    let attachments = load_attachments(&config.attachments)?;

    let options = charta_pdf::RenderOptions {
        base_dir: resolve_base_dir(&config.input),
        extra_stylesheets,
        pdf_standard: config.pdf_standard,
        xmp_metadata: config.xmp_metadata,
        metadata: config.meta_overrides.clone(),
        creation_date: config.creation_date,
        attachments,
        ..charta_pdf::RenderOptions::default()
    };

    let background = config
        .background_html
        .as_deref()
        .map(|p| load_overlay_input(p, "--background-html"))
        .transpose()?;
    let watermark = config
        .watermark_html
        .as_deref()
        .map(|p| load_overlay_input(p, "--watermark-html"))
        .transpose()?;

    Ok((
        html,
        options,
        OverlayInputs {
            background,
            watermark,
        },
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
}

type WatchSnapshot = BTreeMap<PathBuf, FileStamp>;

fn is_watched_asset_extension(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some(
            "css"
                | "html"
                | "htm"
                | "svg"
                | "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "gif"
                | "ttf"
                | "otf"
                | "woff"
                | "woff2"
                | "xml"
        )
    )
}

fn record_file_stamp(snapshot: &mut WatchSnapshot, path: &Path) {
    if let Ok(meta) = fs::metadata(path)
        && meta.is_file()
    {
        snapshot.insert(
            path.to_path_buf(),
            FileStamp {
                len: meta.len(),
                modified: meta.modified().ok(),
            },
        );
    }
}

fn scan_watch_dir(dir: &Path, exclude_output: &Path, depth: usize, snapshot: &mut WatchSnapshot) {
    if depth > MAX_WATCH_DEPTH || snapshot.len() >= MAX_WATCH_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        if snapshot.len() >= MAX_WATCH_FILES {
            break;
        }
        if path == exclude_output {
            continue;
        }
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            scan_watch_dir(&path, exclude_output, depth + 1, snapshot);
        } else if meta.is_file() && is_watched_asset_extension(&path) {
            snapshot.insert(
                path,
                FileStamp {
                    len: meta.len(),
                    modified: meta.modified().ok(),
                },
            );
        }
    }
}

fn collect_watch_snapshot(config: &CliConfig) -> WatchSnapshot {
    let mut snapshot = WatchSnapshot::new();

    if let Some(parent) = config.input.parent() {
        let dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        scan_watch_dir(dir, &config.output, 0, &mut snapshot);
    }

    // Always include explicitly specified input, stylesheets, attachments, and overlay templates.
    record_file_stamp(&mut snapshot, &config.input);
    for css in &config.css_files {
        record_file_stamp(&mut snapshot, css);
    }
    for att in &config.attachments {
        record_file_stamp(&mut snapshot, &att.path);
    }
    if let Some(wm) = &config.watermark_html {
        record_file_stamp(&mut snapshot, wm);
    }
    if let Some(bg) = &config.background_html {
        record_file_stamp(&mut snapshot, bg);
    }

    snapshot
}

fn changed_files(prev: &WatchSnapshot, next: &WatchSnapshot) -> Vec<PathBuf> {
    let mut changed = Vec::new();
    for (path, stamp) in next {
        if prev.get(path) != Some(stamp) {
            changed.push(path.clone());
        }
    }
    for path in prev.keys() {
        if !next.contains_key(path) {
            changed.push(path.clone());
        }
    }
    changed
}

fn format_changed_label(changed: &[PathBuf]) -> String {
    let Some(first) = changed.first() else {
        return "unknown".to_owned();
    };
    let name = first
        .file_name()
        .and_then(|s| s.to_str())
        .map_or_else(|| first.display().to_string(), str::to_owned);
    if changed.len() > 1 {
        format!("{name} (+{} more)", changed.len() - 1)
    } else {
        name
    }
}

fn write_profile_outputs(
    config: &CliConfig,
    profile: Option<&charta_pdf::RenderProfile>,
) -> Result<(), String> {
    let wants_profile =
        config.show_profile || config.flamegraph_path.is_some() || config.folded_path.is_some();
    let Some(profile) = profile else {
        if wants_profile {
            eprintln!(
                "charta: warning: --profile/--flamegraph/--folded output is unavailable when --pages, --watermark-html, or --background-html is active"
            );
        }
        return Ok(());
    };
    if config.show_profile {
        eprint!("{}", profile.format_summary());
    }
    if let Some(svg_path) = &config.flamegraph_path {
        let title = format!(
            "Charta Flamegraph — {}",
            config
                .input
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("document")
        );
        let svg = profile.to_flamegraph_svg(&title);
        fs::write(svg_path, svg)
            .map_err(|err| format!("failed to write flamegraph {}: {err}", svg_path.display()))?;
        eprintln!("charta: wrote flamegraph {}", svg_path.display());
    }
    if let Some(folded) = &config.folded_path {
        fs::write(folded, profile.to_folded_stacks())
            .map_err(|err| format!("failed to write folded stacks {}: {err}", folded.display()))?;
    }
    Ok(())
}

fn render_pdf_with_options(
    engine: &charta_pdf::Engine,
    html: &str,
    options: &charta_pdf::RenderOptions,
    pages: Option<&[PageRange]>,
    overlays: &OverlayInputs,
) -> Result<(Vec<u8>, Option<charta_pdf::RenderProfile>, f64), String> {
    if pages.is_some() || !overlays.is_empty() {
        let start = Instant::now();
        let mut doc = engine
            .render_document_with(html, options)
            .map_err(|err| format!("render failed: {err}"))?;
        if let Some(bg) = &overlays.background {
            let bg_doc = engine
                .render_document_with(&bg.html, &bg.options)
                .map_err(|err| format!("background overlay render failed: {err}"))?;
            doc = doc
                .overlay(&bg_doc, charta_pdf::OverlayMode::Background)
                .map_err(|err| format!("background overlay failed: {err}"))?;
        }
        if let Some(wm) = &overlays.watermark {
            let wm_doc = engine
                .render_document_with(&wm.html, &wm.options)
                .map_err(|err| format!("watermark overlay render failed: {err}"))?;
            doc = doc
                .overlay(&wm_doc, charta_pdf::OverlayMode::Foreground)
                .map_err(|err| format!("watermark overlay failed: {err}"))?;
        }
        let bytes = if let Some(ranges) = pages {
            let indices = resolve_page_indices(ranges, doc.page_count())?;
            doc.to_pdf_pages(&indices)
                .map_err(|err| format!("page slicing failed: {err}"))?
        } else {
            doc.to_pdf()
                .map_err(|err| format!("PDF serialization failed: {err}"))?
        };
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        Ok((bytes, None, elapsed_ms))
    } else {
        let (bytes, profile) = engine
            .render_html_profiled(html, options)
            .map_err(|err| format!("render failed: {err}"))?;
        let elapsed_ms = profile.total_us as f64 / 1000.0;
        Ok((bytes, Some(profile), elapsed_ms))
    }
}

fn render_once(
    engine: &charta_pdf::Engine,
    config: &CliConfig,
) -> Result<(usize, f64, Option<charta_pdf::RenderProfile>), String> {
    let (html, options, overlays) = load_render_inputs(config)?;
    let (bytes, profile, elapsed_ms) =
        render_pdf_with_options(engine, &html, &options, config.pages.as_deref(), &overlays)?;
    fs::write(&config.output, &bytes)
        .map_err(|err| format!("failed to write {}: {err}", config.output.display()))?;
    Ok((bytes.len(), elapsed_ms, profile))
}

fn run_watch(engine: &charta_pdf::Engine, config: &CliConfig) -> ExitCode {
    let mut snapshot = collect_watch_snapshot(config);
    let initial_ok = match render_once(engine, config) {
        Ok((len, render_ms, profile)) => {
            eprintln!(
                "charta: [watch] wrote {} ({len} bytes) in {render_ms:.2} ms (watching {} files, interval {} ms)",
                config.output.display(),
                snapshot.len(),
                config.interval_ms
            );
            if let Err(err) = write_profile_outputs(config, profile.as_ref()) {
                eprintln!("charta: [watch] error: {err}");
            }
            true
        }
        Err(err) => {
            eprintln!("charta: [watch] error: {err} (watching for changes)");
            false
        }
    };

    if config.once {
        return if initial_ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    let interval = Duration::from_millis(config.interval_ms);
    loop {
        thread::sleep(interval);
        let next = collect_watch_snapshot(config);
        let changed = changed_files(&snapshot, &next);
        if changed.is_empty() {
            continue;
        }
        let label = format_changed_label(&changed);
        snapshot = next;
        match render_once(engine, config) {
            Ok((len, render_ms, profile)) => {
                eprintln!(
                    "charta: [watch] rebuilt {} ({len} bytes) in {render_ms:.2} ms (changed: {label})",
                    config.output.display()
                );
                if let Err(err) = write_profile_outputs(config, profile.as_ref()) {
                    eprintln!("charta: [watch] error: {err}");
                }
            }
            Err(err) => {
                eprintln!(
                    "charta: [watch] error: {err} (changed: {label}; keeping previous output)"
                );
            }
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let config = match parse_args(&args) {
        Ok(ParseOutcome::Version) => {
            println!("charta {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Ok(ParseOutcome::Help) => {
            print_usage();
            return ExitCode::SUCCESS;
        }
        Ok(ParseOutcome::Run(cfg)) => *cfg,
        Err(msg) => {
            eprintln!("error: {msg}");
            print_usage();
            return ExitCode::FAILURE;
        }
    };

    let init_start = Instant::now();
    let engine = charta_pdf::Engine::new();
    let init_ms = init_start.elapsed().as_secs_f64() * 1000.0;

    if config.watch {
        return run_watch(&engine, &config);
    }

    let (html, options, overlays) = match load_render_inputs(&config) {
        Ok(loaded) => loaded,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let mut last_pdf = Vec::new();
    let mut last_profile: Option<charta_pdf::RenderProfile> = None;
    let mut render_times_ms = Vec::with_capacity(config.runs);

    for _ in 0..config.runs {
        match render_pdf_with_options(&engine, &html, &options, config.pages.as_deref(), &overlays)
        {
            Ok((bytes, profile, elapsed_ms)) => {
                render_times_ms.push(elapsed_ms);
                last_pdf = bytes;
                last_profile = profile;
            }
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    if let Err(err) = fs::write(&config.output, &last_pdf) {
        eprintln!("error: failed to write {}: {err}", config.output.display());
        return ExitCode::FAILURE;
    }

    let total_cold_ms = init_ms + render_times_ms[0];
    if config.runs > 1 {
        let mut sorted = render_times_ms.clone();
        sorted.sort_by(f64::total_cmp);
        let median_ms = sorted[sorted.len() / 2];
        eprintln!(
            "charta: wrote {} ({} bytes) | init: {:.2} ms | warm median ({} runs): {:.2} ms",
            config.output.display(),
            last_pdf.len(),
            init_ms,
            config.runs,
            median_ms
        );
    } else {
        eprintln!(
            "charta: wrote {} ({} bytes) in {:.2} ms (engine init: {:.2} ms, render: {:.2} ms)",
            config.output.display(),
            last_pdf.len(),
            total_cold_ms,
            init_ms,
            render_times_ms[0]
        );
    }

    if let Err(err) = write_profile_outputs(&config, last_profile.as_ref()) {
        eprintln!("error: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn make_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "charta_cli_test_{label}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn parses_watch_subcommand_and_flags() {
        let parsed = parse_args(&args(&[
            "watch",
            "doc.html",
            "-o",
            "out.pdf",
            "--css",
            "a.css",
            "--css",
            "b.css",
            "--interval-ms",
            "150",
            "--once",
            "--pdf-ua",
        ]))
        .expect("parse watch subcommand");

        let ParseOutcome::Run(cfg) = parsed else {
            panic!("expected Run outcome");
        };
        assert!(cfg.watch);
        assert!(cfg.once);
        assert_eq!(cfg.interval_ms, 150);
        assert_eq!(cfg.input, PathBuf::from("doc.html"));
        assert_eq!(cfg.output, PathBuf::from("out.pdf"));
        assert_eq!(
            cfg.css_files,
            vec![PathBuf::from("a.css"), PathBuf::from("b.css")]
        );
        assert_eq!(cfg.pdf_standard, charta_pdf::PdfStandard::PdfUa1);
    }

    #[test]
    fn parses_watch_flag_and_default_output() {
        let parsed = parse_args(&args(&["report.html", "--watch"])).expect("parse --watch flag");
        let ParseOutcome::Run(cfg) = parsed else {
            panic!("expected Run outcome");
        };
        assert!(cfg.watch);
        assert!(!cfg.once);
        assert_eq!(cfg.interval_ms, DEFAULT_WATCH_INTERVAL_MS);
        assert_eq!(cfg.output, PathBuf::from("report.pdf"));
    }

    #[test]
    fn rejects_invalid_interval_and_missing_input() {
        assert!(parse_args(&args(&["watch", "doc.html", "--interval-ms", "0"])).is_err());
        assert!(parse_args(&args(&["watch", "doc.html", "--interval-ms", "abc"])).is_err());
        assert!(parse_args(&args(&["watch"])).is_err());
        assert!(parse_args(&args(&["doc.html", "--css"])).is_err());
    }

    #[test]
    fn watch_help_and_version_outcomes() {
        assert_eq!(
            parse_args(&args(&["watch", "--help"])),
            Ok(ParseOutcome::Help)
        );
        assert_eq!(parse_args(&args(&["--version"])), Ok(ParseOutcome::Version));
        assert_eq!(parse_args(&args(&[])), Ok(ParseOutcome::Help));
    }

    #[test]
    fn detects_added_modified_and_removed_files() {
        let dir = make_temp_dir("detect");
        let html = dir.join("index.html");
        let css = dir.join("style.css");
        let out = dir.join("index.pdf");
        fs::write(&html, "<h1>v1</h1>").expect("write html");
        fs::write(&out, b"%PDF-1.7").expect("write out");

        let cfg = CliConfig {
            input: html.clone(),
            output: out.clone(),
            css_files: vec![],
            watch: true,
            interval_ms: 50,
            once: true,
            show_profile: false,
            flamegraph_path: None,
            folded_path: None,
            runs: 1,
            pdf_standard: charta_pdf::PdfStandard::Standard,
            pages: None,
            xmp_metadata: false,
            meta_overrides: charta_pdf::PdfMetadata::default(),
            creation_date: None,
            attachments: vec![],
            watermark_html: None,
            background_html: None,
        };

        let snap1 = collect_watch_snapshot(&cfg);
        assert!(snap1.contains_key(&html));
        assert!(!snap1.contains_key(&out), "output PDF must not be watched");

        // No change
        let snap1_again = collect_watch_snapshot(&cfg);
        assert_eq!(changed_files(&snap1, &snap1_again), Vec::<PathBuf>::new());

        // Add stylesheet
        fs::write(&css, "body { color: black; }").expect("write css");
        let snap2 = collect_watch_snapshot(&cfg);
        let diff_add = changed_files(&snap1, &snap2);
        assert_eq!(diff_add, vec![css.clone()]);
        assert_eq!(format_changed_label(&diff_add), "style.css");

        // Modify HTML with different length
        fs::write(&html, "<h1>version two!</h1>").expect("rewrite html");
        let snap3 = collect_watch_snapshot(&cfg);
        let diff_mod = changed_files(&snap2, &snap3);
        assert_eq!(diff_mod, vec![html.clone()]);

        // Remove CSS
        fs::remove_file(&css).expect("remove css");
        let snap4 = collect_watch_snapshot(&cfg);
        let diff_del = changed_files(&snap3, &snap4);
        assert_eq!(diff_del, vec![css]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn watch_once_renders_pdf_and_extra_css() {
        let dir = make_temp_dir("once");
        let html = dir.join("doc.html");
        let css = dir.join("extra.css");
        let out = dir.join("doc.pdf");
        fs::write(&html, "<h1>Hello Watch</h1><p>Content</p>").expect("write html");
        fs::write(&css, "h1 { color: #0b57d0; }").expect("write css");

        let parsed = parse_args(&args(&[
            "watch",
            html.to_str().expect("utf8 path"),
            "-o",
            out.to_str().expect("utf8 path"),
            "--css",
            css.to_str().expect("utf8 path"),
            "--once",
        ]))
        .expect("parse args");
        let ParseOutcome::Run(cfg) = parsed else {
            panic!("expected Run outcome");
        };

        let engine = charta_pdf::Engine::new();
        assert_eq!(run_watch(&engine, &cfg), ExitCode::SUCCESS);
        let pdf = fs::read(&out).expect("read rendered pdf");
        assert!(pdf.starts_with(b"%PDF-1."));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn watch_once_missing_input_fails_gracefully_without_panicking() {
        let dir = make_temp_dir("missing");
        let html = dir.join("does_not_exist.html");
        let out = dir.join("out.pdf");

        let parsed = parse_args(&args(&[
            "watch",
            html.to_str().expect("utf8 path"),
            "-o",
            out.to_str().expect("utf8 path"),
            "--once",
        ]))
        .expect("parse args");
        let ParseOutcome::Run(cfg) = parsed else {
            panic!("expected Run outcome");
        };

        let engine = charta_pdf::Engine::new();
        assert_eq!(run_watch(&engine, &cfg), ExitCode::FAILURE);
        assert!(!out.exists(), "failed render must not create output pdf");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_new_enterprise_pdf_standard_flags() {
        let cases = [
            ("--pdf-a2a", charta_pdf::PdfStandard::PdfA2a),
            ("--pdf-a-2a", charta_pdf::PdfStandard::PdfA2a),
            ("--pdf-a2b", charta_pdf::PdfStandard::PdfA2b),
            ("--pdf-a3a", charta_pdf::PdfStandard::PdfA3a),
            ("--pdf-a-3a", charta_pdf::PdfStandard::PdfA3a),
            ("--pdf-a3b", charta_pdf::PdfStandard::PdfA3b),
            ("--pdf-a4", charta_pdf::PdfStandard::PdfA4),
            ("--pdf-a-4", charta_pdf::PdfStandard::PdfA4),
            ("--pdf-a4f", charta_pdf::PdfStandard::PdfA4f),
            ("--pdf-a-4f", charta_pdf::PdfStandard::PdfA4f),
            ("--pdf-a4e", charta_pdf::PdfStandard::PdfA4e),
            ("--pdf-a-4e", charta_pdf::PdfStandard::PdfA4e),
            ("--pdf-ua", charta_pdf::PdfStandard::PdfUa1),
            ("--tagged", charta_pdf::PdfStandard::Tagged),
        ];
        for (flag, expected) in cases {
            let ParseOutcome::Run(cfg) = parse_args(&args(&["doc.html", flag])).expect(flag) else {
                panic!("expected Run outcome for {flag}");
            };
            assert_eq!(cfg.pdf_standard, expected, "flag {flag}");
        }

        let ParseOutcome::Run(cfg) = parse_args(&args(&["doc.html", "--pdf-standard", "pdf/a-2a"]))
            .expect("parse --pdf-standard")
        else {
            panic!("expected Run outcome for --pdf-standard");
        };
        assert_eq!(cfg.pdf_standard, charta_pdf::PdfStandard::PdfA2a);

        assert!(parse_args(&args(&["doc.html", "--pdf-standard", "bogus"])).is_err());
        assert!(parse_args(&args(&["doc.html", "--pdf-standard"])).is_err());
    }

    #[test]
    fn parses_and_resolves_page_ranges() {
        let ranges = parse_page_spec("1-3, 5, 4-, -2").expect("valid spec");
        assert_eq!(
            resolve_page_indices(&ranges, 5).expect("resolve"),
            vec![0, 1, 2, 4, 3, 4, 0, 1]
        );

        let ParseOutcome::Run(cfg) =
            parse_args(&args(&["doc.html", "--pages", "2-3"])).expect("parse --pages")
        else {
            panic!("expected Run outcome for --pages");
        };
        assert_eq!(
            cfg.pages,
            Some(vec![PageRange {
                start: Some(2),
                end: Some(3),
            }])
        );

        // Out-of-range check
        assert!(resolve_page_indices(&parse_page_spec("1-4").expect("ok"), 3).is_err());
        assert!(resolve_page_indices(&parse_page_spec("5").expect("ok"), 3).is_err());

        // Invalid syntax checks
        for bad in ["", "   ", "0", "0-2", "3-1", "1,,2", "-", "1-2-3", "abc"] {
            assert!(parse_page_spec(bad).is_err(), "expected error for '{bad}'");
        }
        assert!(parse_args(&args(&["doc.html", "--pages"])).is_err());
    }

    #[test]
    fn renders_sliced_pages_via_document_api() {
        let html = r"<!doctype html><html><head><style>
            @page { size: 300pt 200pt; margin: 20pt; }
            .p { break-before: page; }
        </style></head><body>
            <div>Page 1</div>
            <div class='p'>Page 2</div>
            <div class='p'>Page 3</div>
        </body></html>";

        let engine = charta_pdf::Engine::new();
        let options = charta_pdf::RenderOptions::default();
        let ranges = parse_page_spec("2,3").expect("parse ranges");
        let empty_overlays = OverlayInputs::default();
        let (bytes, profile, _) =
            render_pdf_with_options(&engine, html, &options, Some(&ranges), &empty_overlays)
                .expect("slice render");
        assert!(bytes.starts_with(b"%PDF-1."));
        assert!(
            profile.is_none(),
            "sliced --pages render must not emit a zeroed RenderProfile"
        );

        let (full_bytes, full_profile, _) =
            render_pdf_with_options(&engine, html, &options, None, &empty_overlays)
                .expect("full render");
        assert!(full_bytes.starts_with(b"%PDF-1."));
        assert!(full_profile.is_some());

        let overlays = OverlayInputs {
            background: Some(LoadedOverlay {
                html: "<html><body><div style='color:#ddd'>LETTERHEAD</div></body></html>"
                    .to_owned(),
                options: charta_pdf::RenderOptions::default(),
            }),
            watermark: Some(LoadedOverlay {
                html: "<html><body><div style='opacity:0.2'>DRAFT</div></body></html>".to_owned(),
                options: charta_pdf::RenderOptions::default(),
            }),
        };
        let (stamped, stamped_profile, _) =
            render_pdf_with_options(&engine, html, &options, None, &overlays)
                .expect("overlay render");
        assert!(stamped.starts_with(b"%PDF-1."));
        assert!(stamped_profile.is_none());
        assert_ne!(stamped, full_bytes);
    }

    #[test]
    fn resolves_base_dir_for_bare_relative_and_absolute_paths() {
        assert_eq!(
            resolve_base_dir(Path::new("invoice.html")),
            Some(PathBuf::from("."))
        );
        assert_eq!(
            resolve_base_dir(Path::new("templates/invoice.html")),
            Some(PathBuf::from("templates"))
        );
        assert_eq!(
            resolve_base_dir(Path::new("/srv/docs/invoice.html")),
            Some(PathBuf::from("/srv/docs"))
        );
    }
}
