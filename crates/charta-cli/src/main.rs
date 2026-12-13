//! Command-line interface for Charta.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!("Usage: charta <input.html> -o <output.pdf>");
        return ExitCode::SUCCESS;
    }

    let input = PathBuf::from(&args[0]);
    let output = match args.windows(2).find(|w| w[0] == "-o" || w[0] == "--output") {
        Some(w) => PathBuf::from(&w[1]),
        None => input.with_extension("pdf"),
    };

    let html = match fs::read_to_string(&input) {
        Ok(content) => content,
        Err(err) => {
            eprintln!("error: failed to read {}: {err}", input.display());
            return ExitCode::FAILURE;
        }
    };

    let options = charta::RenderOptions {
        base_dir: input.parent().map(std::path::Path::to_path_buf),
        ..charta::RenderOptions::default()
    };

    let start = Instant::now();
    let engine = charta::Engine::new();
    let pdf = match engine.render_html_with(&html, &options) {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("error: render failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

    if let Err(err) = fs::write(&output, &pdf) {
        eprintln!("error: failed to write {}: {err}", output.display());
        return ExitCode::FAILURE;
    }

    eprintln!(
        "charta: wrote {} ({} bytes) in {:.2} ms",
        output.display(),
        pdf.len(),
        elapsed_ms
    );
    ExitCode::SUCCESS
}
