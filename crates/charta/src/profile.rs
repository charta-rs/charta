//! Stage-level pipeline profiling, Brendan Gregg folded stacks, and self-contained
//! interactive SVG flamegraph generation.

use std::fmt::Write as _;

use charta_layout::LayoutTimings;

/// Microsecond-resolution timing breakdown across the entire Charta rendering pipeline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderProfile {
    pub dom_parse_us: u64,
    pub css_parse_us: u64,
    pub css_cascade_us: u64,
    pub layout: LayoutTimings,
    pub paint_us: u64,
    pub pdf_emit_us: u64,
    pub total_us: u64,
    pub dom_nodes: usize,
    pub pages: usize,
    pub pdf_bytes: usize,
}

impl RenderProfile {
    /// Formats a human-readable stage breakdown table.
    #[must_use]
    pub fn format_summary(&self) -> String {
        let total = self.total_us.max(1) as f64;
        let pct = |us: u64| (us as f64 / total) * 100.0;
        let ms = |us: u64| us as f64 / 1000.0;

        let mut out = String::new();
        let _ = writeln!(
            out,
            "Charta Profile: {:.2} ms total | {} DOM nodes | {} page(s) | {} bytes",
            ms(self.total_us),
            self.dom_nodes,
            self.pages,
            self.pdf_bytes
        );
        let _ = writeln!(out, "  {:<26} {:>9} {:>7}", "Stage", "Time (ms)", "Share");
        let _ = writeln!(out, "  {:-<26} {:->9} {:->7}", "", "", "");
        let rows: [(&str, u64); 12] = [
            ("1. DOM parse (html5ever)", self.dom_parse_us),
            ("2. CSS parse", self.css_parse_us),
            ("3. CSS cascade", self.css_cascade_us),
            ("4. Layout (total)", self.layout.total_us),
            ("   - block tree build", self.layout.block_tree_us),
            ("   - table sizing", self.layout.table_sizing_us),
            ("   - table cell layout", self.layout.table_cell_layout_us),
            ("   - table pagination/emit", self.layout.table_emit_us),
            ("   - block/flex/text flow", self.layout.paginate_other_us),
            ("   - @page margin boxes", self.layout.margin_boxes_us),
            ("5. Paint display lists", self.paint_us),
            ("6. PDF emit (krilla)", self.pdf_emit_us),
        ];
        for (label, us) in rows {
            let _ = writeln!(out, "  {label:<26} {:>9.2} {:>6.1}%", ms(us), pct(us));
        }
        out
    }

    /// Exports timing stacks in standard Brendan Gregg folded-stack format (`stack count_us`),
    /// compatible with `inferno`, `flamegraph.pl`, and Speedscope.
    #[must_use]
    pub fn to_folded_stacks(&self) -> String {
        let mut out = String::new();
        let entries: [(&str, u64); 11] = [
            ("charta;dom_parse", self.dom_parse_us),
            ("charta;css;parse", self.css_parse_us),
            ("charta;css;cascade", self.css_cascade_us),
            ("charta;layout;block_tree", self.layout.block_tree_us),
            ("charta;layout;table;sizing", self.layout.table_sizing_us),
            (
                "charta;layout;table;cell_layout",
                self.layout.table_cell_layout_us,
            ),
            (
                "charta;layout;table;paginate_emit",
                self.layout.table_emit_us,
            ),
            ("charta;layout;flow_paginate", self.layout.paginate_other_us),
            ("charta;layout;margin_boxes", self.layout.margin_boxes_us),
            ("charta;paint", self.paint_us),
            ("charta;pdf_emit", self.pdf_emit_us),
        ];
        for (stack, us) in entries {
            if us > 0 {
                let _ = writeln!(out, "{stack} {us}");
            }
        }
        if self.layout.links_us > 0 {
            let _ = writeln!(out, "charta;layout;links {}", self.layout.links_us);
        }
        out
    }

    /// Renders a self-contained, interactive SVG flamegraph of this render profile.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn to_flamegraph_svg(&self, title: &str) -> String {
        struct Span {
            depth: usize,
            start_us: u64,
            dur_us: u64,
            label: &'static str,
            color: &'static str,
        }

        let css_total = self.css_parse_us + self.css_cascade_us;
        let table_total = self.layout.table_sizing_us
            + self.layout.table_cell_layout_us
            + self.layout.table_emit_us;
        let layout_sum = self.layout.block_tree_us
            + table_total
            + self.layout.paginate_other_us
            + self.layout.margin_boxes_us
            + self.layout.links_us;
        let layout_total = self.layout.total_us.max(layout_sum);
        let stage_sum =
            self.dom_parse_us + css_total + layout_total + self.paint_us + self.pdf_emit_us;
        let total = self.total_us.max(stage_sum).max(1);

        let mut spans: Vec<Span> = Vec::new();
        spans.push(Span {
            depth: 0,
            start_us: 0,
            dur_us: total,
            label: "charta::render",
            color: "#e85d3f",
        });

        let mut x = 0_u64;
        if self.dom_parse_us > 0 {
            spans.push(Span {
                depth: 1,
                start_us: x,
                dur_us: self.dom_parse_us,
                label: "dom_parse",
                color: "#f2843a",
            });
            x += self.dom_parse_us;
        }
        if css_total > 0 {
            spans.push(Span {
                depth: 1,
                start_us: x,
                dur_us: css_total,
                label: "css",
                color: "#f4a236",
            });
            let mut cx = x;
            if self.css_parse_us > 0 {
                spans.push(Span {
                    depth: 2,
                    start_us: cx,
                    dur_us: self.css_parse_us,
                    label: "css::parse",
                    color: "#f7bc45",
                });
                cx += self.css_parse_us;
            }
            if self.css_cascade_us > 0 {
                spans.push(Span {
                    depth: 2,
                    start_us: cx,
                    dur_us: self.css_cascade_us,
                    label: "css::cascade",
                    color: "#f5b038",
                });
            }
            x += css_total;
        }
        if layout_total > 0 {
            spans.push(Span {
                depth: 1,
                start_us: x,
                dur_us: layout_total,
                label: "layout",
                color: "#ea6f3a",
            });
            let mut lx = x;
            if self.layout.block_tree_us > 0 {
                spans.push(Span {
                    depth: 2,
                    start_us: lx,
                    dur_us: self.layout.block_tree_us,
                    label: "block_tree",
                    color: "#f18c42",
                });
                lx += self.layout.block_tree_us;
            }
            if table_total > 0 {
                spans.push(Span {
                    depth: 2,
                    start_us: lx,
                    dur_us: table_total,
                    label: "table",
                    color: "#e87838",
                });
                let mut tx = lx;
                if self.layout.table_sizing_us > 0 {
                    spans.push(Span {
                        depth: 3,
                        start_us: tx,
                        dur_us: self.layout.table_sizing_us,
                        label: "table::sizing",
                        color: "#f6ae42",
                    });
                    tx += self.layout.table_sizing_us;
                }
                if self.layout.table_cell_layout_us > 0 {
                    spans.push(Span {
                        depth: 3,
                        start_us: tx,
                        dur_us: self.layout.table_cell_layout_us,
                        label: "table::cell_layout",
                        color: "#f4973c",
                    });
                    tx += self.layout.table_cell_layout_us;
                }
                if self.layout.table_emit_us > 0 {
                    spans.push(Span {
                        depth: 3,
                        start_us: tx,
                        dur_us: self.layout.table_emit_us,
                        label: "table::paginate_emit",
                        color: "#f8c04e",
                    });
                }
                lx += table_total;
            }
            if self.layout.paginate_other_us > 0 {
                spans.push(Span {
                    depth: 2,
                    start_us: lx,
                    dur_us: self.layout.paginate_other_us,
                    label: "flow_paginate",
                    color: "#f29d40",
                });
                lx += self.layout.paginate_other_us;
            }
            if self.layout.margin_boxes_us > 0 {
                spans.push(Span {
                    depth: 2,
                    start_us: lx,
                    dur_us: self.layout.margin_boxes_us,
                    label: "margin_boxes",
                    color: "#f5b649",
                });
                lx += self.layout.margin_boxes_us;
            }
            if self.layout.links_us > 0 {
                spans.push(Span {
                    depth: 2,
                    start_us: lx,
                    dur_us: self.layout.links_us,
                    label: "links",
                    color: "#f9cc58",
                });
            }
            x += layout_total;
        }
        if self.paint_us > 0 {
            spans.push(Span {
                depth: 1,
                start_us: x,
                dur_us: self.paint_us,
                label: "paint",
                color: "#eb7c40",
            });
            x += self.paint_us;
        }
        if self.pdf_emit_us > 0 {
            spans.push(Span {
                depth: 1,
                start_us: x,
                dur_us: self.pdf_emit_us,
                label: "pdf_emit (krilla)",
                color: "#e2553a",
            });
        }

        let svg_w = 1200.0_f64;
        let pad_x = 16.0_f64;
        let usable_w = svg_w - 2.0 * pad_x;
        let row_h = 26.0_f64;
        let max_depth = spans.iter().map(|s| s.depth).max().unwrap_or(0);
        let header_h = 56.0_f64;
        let footer_h = 28.0_f64;
        let svg_h = header_h + ((max_depth + 1) as f64) * (row_h + 2.0) + footer_h;

        let mut svg = String::with_capacity(4096);
        let _ = writeln!(
            svg,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{svg_w}" height="{svg_h}" viewBox="0 0 {svg_w} {svg_h}">"#
        );
        let _ = writeln!(
            svg,
            r"<style>
  text {{ font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; }}
  .title {{ font-size: 16px; font-weight: 700; fill: #0f172a; }}
  .sub {{ font-size: 12px; fill: #475569; }}
  .lbl {{ font-size: 11px; fill: #111827; pointer-events: none; }}
  .frame rect {{ stroke: #ffffff; stroke-width: 1; rx: 2; }}
  .frame:hover rect {{ stroke: #0f172a; stroke-width: 1.5; filter: brightness(1.06); }}
</style>"
        );
        let _ = writeln!(
            svg,
            r##"<rect x="0" y="0" width="{svg_w}" height="{svg_h}" fill="#f8fafc"/>"##
        );
        let _ = writeln!(
            svg,
            r#"<text x="{pad_x}" y="26" class="title">{}</text>"#,
            escape_xml(title)
        );
        let _ = writeln!(
            svg,
            r#"<text x="{pad_x}" y="44" class="sub">Total: {:.2} ms | {} DOM nodes | {} page(s) | {} bytes</text>"#,
            self.total_us as f64 / 1000.0,
            self.dom_nodes,
            self.pages,
            self.pdf_bytes
        );

        let base_y = svg_h - footer_h - row_h;
        for span in &spans {
            let rx = pad_x + (span.start_us as f64 / total as f64) * usable_w;
            let rw = ((span.dur_us as f64 / total as f64) * usable_w).max(1.5);
            let ry = base_y - (span.depth as f64) * (row_h + 2.0);
            let ms = span.dur_us as f64 / 1000.0;
            let pct = (span.dur_us as f64 / total as f64) * 100.0;

            let _ = writeln!(svg, r#"<g class="frame">"#);
            let _ = writeln!(
                svg,
                r"  <title>{}: {ms:.2} ms ({pct:.1}%)</title>",
                escape_xml(span.label)
            );
            let _ = writeln!(
                svg,
                r#"  <rect x="{rx:.2}" y="{ry:.2}" width="{rw:.2}" height="{row_h:.2}" fill="{}"/>"#,
                span.color
            );

            // Render text label if the frame is wide enough to read cleanly.
            let full_label = format!("{} ({ms:.1}ms, {pct:.1}%)", span.label);
            let short_label = span.label;
            let text_y = ry + 17.0;
            let text_x = rx + 5.0;
            if rw >= (full_label.len() as f64) * 6.8 + 10.0 {
                let _ = writeln!(
                    svg,
                    r#"  <text x="{text_x:.2}" y="{text_y:.2}" class="lbl">{}</text>"#,
                    escape_xml(&full_label)
                );
            } else if rw >= (short_label.len() as f64) * 6.8 + 10.0 {
                let _ = writeln!(
                    svg,
                    r#"  <text x="{text_x:.2}" y="{text_y:.2}" class="lbl">{}</text>"#,
                    escape_xml(short_label)
                );
            }
            let _ = writeln!(svg, "</g>");
        }

        let _ = writeln!(svg, "</svg>");
        svg
    }
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}
