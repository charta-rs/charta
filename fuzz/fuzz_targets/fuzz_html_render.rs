#![no_main]

use std::sync::OnceLock;

use charta_pdf::{Engine, RenderOptions, ResourceLimits};
use libfuzzer_sys::fuzz_target;

fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(Engine::new)
}

fuzz_target!(|data: &[u8]| {
    let Ok(html) = std::str::from_utf8(data) else {
        return;
    };
    let opts = RenderOptions {
        limits: ResourceLimits {
            max_dom_nodes: 2_000,
            max_pages: 16,
            ..ResourceLimits::default()
        },
        ..RenderOptions::default()
    };
    if let Ok(pdf) = engine().render_html_with(html, &opts) {
        assert!(pdf.starts_with(b"%PDF-1."));
    }
});
