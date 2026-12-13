#![no_main]

use charta_css::{parse_inline_declarations, parse_selector_list, parse_stylesheet};
use cssparser::{Parser, ParserInput};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(css) = std::str::from_utf8(data) else {
        return;
    };
    let _ = parse_stylesheet(css);
    let _ = parse_inline_declarations(css);
    let mut input = ParserInput::new(css);
    let mut parser = Parser::new(&mut input);
    let _ = parse_selector_list(&mut parser);
});
