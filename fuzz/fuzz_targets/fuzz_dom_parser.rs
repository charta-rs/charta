#![no_main]

use charta_dom::Document;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(html) = std::str::from_utf8(data) else {
        return;
    };
    if let Ok(doc) = Document::parse_html_with_max_nodes(html, 2_000) {
        for id in doc.descendants(doc.root()) {
            if doc
                .element(id)
                .is_some_and(|el| el.tag.eq_ignore_ascii_case("svg"))
            {
                let _ = doc.serialize_svg(id, Some("sans-serif"));
            }
        }
    }
});
