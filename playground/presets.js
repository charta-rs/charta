export const PRESETS = [
  {
    id: "invoice-factur-x",
    label: "Commercial Invoice (Factur-X / PDF/A-3b)",
    description:
      "B2B invoice with Flexbox header, SVG logo, repeating table headers, and embedded Factur-X EN 16931 XML.",
    htmlPath: "./templates/invoice-factur-x.html",
    xmlPath: "./templates/invoice-factur-x.xml",
    defaultStandard: "pdf/a-3b",
    defaultAttachFacturX: true,
    filename: "charta-invoice-factur-x.pdf",
  },
  {
    id: "multipage-report",
    label: "Multi-Page Report (ToC Leaders, Footnotes & SVG)",
    description:
      "Named cover page, string-set headers, target-counter ToC with dotted leaders, CSS footnotes, repeating tables, and SVG charts.",
    htmlPath: "./templates/multipage-report.html",
    xmlPath: null,
    defaultStandard: "pdf/ua-1",
    defaultAttachFacturX: false,
    filename: "charta-annual-report.pdf",
  },
  {
    id: "resume",
    label: "Two-Column Executive Resume (CSS Grid)",
    description:
      "Modern CSS Grid two-column curriculum vitae with skill chips, experience timeline, and PDF/UA-1 semantic lists.",
    htmlPath: "./templates/resume.html",
    xmlPath: null,
    defaultStandard: "pdf/ua-1",
    defaultAttachFacturX: false,
    filename: "charta-resume.pdf",
  },
  {
    id: "rtl-i18n",
    label: "RTL / BiDi International Notice (Arabic & Hebrew)",
    description:
      "Right-to-left Arabic & Hebrew BiDi layout with logical CSS properties, RTL tables/lists/flex, and /Direction /R2L. Load a CJK font in Options to validate East Asian glyphs under PDF/A-2b.",
    htmlPath: "./templates/rtl-i18n-document.html",
    xmlPath: null,
    defaultStandard: "standard",
    defaultAttachFacturX: false,
    filename: "charta-rtl-notice.pdf",
  },
  {
    id: "starter",
    label: "Minimal CSS Paged Media Starter",
    description:
      "Clean single-page sandbox showcasing @page margin boxes, CSS custom properties, calc(), and deterministic PDF output.",
    htmlPath: null,
    xmlPath: null,
    defaultStandard: "standard",
    defaultAttachFacturX: false,
    filename: "charta-starter.pdf",
    inlineHtml: `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Charta WASM Playground Starter</title>
  <meta name="author" content="Charta Playground" />
  <meta name="dcterms.created" content="2026-12-22T10:00:00Z" />
  <style>
    :root {
      --ink: #0f172a;
      --accent: #0f4c81;
      --surface: #f8fafc;
      --border: #cbd5e1;
    }

    @page {
      size: A4;
      margin: 22mm 20mm;
      @top-left {
        content: "Charta WASM Playground";
        font-family: "DejaVu Sans", sans-serif;
        font-size: 8pt;
        color: #64748b;
      }
      @bottom-right {
        content: "Page " counter(page) " of " counter(pages);
        font-family: "DejaVu Sans", sans-serif;
        font-size: 8pt;
        color: #64748b;
      }
    }

    body {
      margin: 0;
      font-family: "DejaVu Sans", sans-serif;
      font-size: 10.5pt;
      line-height: 1.55;
      color: var(--ink);
    }

    h1 {
      margin: 0 0 10pt 0;
      font-size: 20pt;
      color: var(--accent);
      border-bottom: 1.5pt solid var(--accent);
      padding-bottom: 6pt;
    }

    .callout {
      padding: 12pt 14pt;
      background: var(--surface);
      border: 0.75pt solid var(--border);
      border-left: 3pt solid var(--accent);
      border-radius: 4pt;
      margin: 14pt 0;
    }
  </style>
</head>
<body>
  <h1>Hello from Pure-Rust WebAssembly</h1>
  <p>
    Edit HTML or Extra CSS on the left to compile a deterministic PDF directly inside your browser —
    with zero servers, zero headless Chrome, and bit-identical output across <code>x86_64</code> and
    <code>wasm32</code>.
  </p>
  <div class="callout">
    <strong>Try switching profiles above:</strong> toggle <code>PDF/UA-1</code> to verify ISO 14289-1
    accessibility tagging, or select the <strong>Commercial Invoice</strong> preset with
    <code>PDF/A-3b</code> or <code>PDF/A-4f</code> to embed a Factur-X EN 16931 XML attachment.
  </div>
</body>
</html>
`,
  },
  {
    id: "editorial-v04",
    label: "Editorial & Pre-Press Showcase (Multi-Column, Color 4, CMYK)",
    description:
      "Showcases multi-column magazine layout with automatic hyphenation, CSS Color 4 (oklch / color-mix), mix-blend-mode, text-shadow, DeviceCMYK pre-press crop marks, and static form controls.",
    htmlPath: null,
    xmlPath: null,
    defaultStandard: "standard",
    defaultAttachFacturX: false,
    filename: "charta-editorial-showcase.pdf",
    inlineHtml: `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Charta v0.4 Editorial & Pre-Press Showcase</title>
  <meta name="author" content="Charta Design Systems" />
  <meta name="dcterms.created" content="2026-12-22T10:00:00Z" />
  <style>
    :root {
      --brand: oklch(45% 0.16 250);
      --brand-soft: color-mix(in oklch, var(--brand) 14%, white);
      --coral: oklch(62% 0.19 28);
      --ink: #111827;
    }

    @page {
      size: A4;
      margin: 18mm 16mm 20mm 16mm;
      bleed: 3mm;
      marks: crop cross;
      @top-left {
        content: "CHARTA v0.4 EDITORIAL";
        font-family: "DejaVu Sans", sans-serif;
        font-size: 7.5pt;
        letter-spacing: 0.8pt;
        color: #64748b;
      }
      @bottom-right {
        content: "Page " counter(page) " of " counter(pages);
        font-family: "DejaVu Sans", sans-serif;
        font-size: 8pt;
        color: #475569;
      }
    }

    body {
      margin: 0;
      font-family: "DejaVu Sans", sans-serif;
      font-size: 9.5pt;
      line-height: 1.5;
      color: var(--ink);
    }

    .masthead {
      padding: 16pt 18pt;
      border-radius: 6pt;
      background: linear-gradient(125deg, var(--brand), oklch(34% 0.13 265));
      color: white;
      margin-bottom: 14pt;
    }

    .masthead h1 {
      margin: 0 0 4pt 0;
      font-size: 20pt;
      text-shadow: 0 1.5pt 3pt rgba(0, 0, 0, 0.35);
    }

    .masthead p {
      margin: 0;
      font-size: 9.5pt;
      opacity: 0.92;
    }

    .editorial {
      column-count: 2;
      column-gap: 16pt;
      column-rule: 0.75pt solid color-mix(in srgb, var(--brand) 25%, white);
      hyphens: auto;
      text-align: justify;
    }

    .editorial h2 {
      column-span: all;
      margin: 0 0 8pt 0;
      padding-bottom: 4pt;
      font-size: 12.5pt;
      color: var(--brand);
      border-bottom: 1pt solid color-mix(in srgb, var(--brand) 30%, white);
      -weasy-bookmark-level: 1;
      -weasy-bookmark-label: "Editorial Typography & Color 4";
    }

    .editorial p {
      margin: 0 0 8pt 0;
    }

    .blend-strip {
      display: flex;
      gap: 14pt;
      align-items: center;
      margin: 14pt 0;
      padding: 12pt 14pt;
      background: var(--brand-soft);
      border-radius: 6pt;
      border: 0.75pt solid color-mix(in oklch, var(--brand) 30%, white);
    }

    .swatches {
      position: relative;
      width: 84pt;
      height: 44pt;
      flex-shrink: 0;
    }

    .swatch {
      position: absolute;
      width: 40pt;
      height: 40pt;
      border-radius: 50%;
    }

    .swatch-a {
      left: 2pt;
      top: 2pt;
      background: device-cmyk(0.85, 0.2, 0.0, 0.0, #009fe3);
    }

    .swatch-b {
      left: 24pt;
      top: 2pt;
      background: device-cmyk(0.0, 0.85, 0.25, 0.0, #e6007e);
      mix-blend-mode: multiply;
    }

    .swatch-c {
      left: 44pt;
      top: 2pt;
      background: var(--coral);
      mix-blend-mode: multiply;
    }

    .signoff {
      margin-top: 14pt;
      padding: 12pt 14pt;
      border: 0.75pt solid #cbd5e1;
      border-radius: 6pt;
    }

    .signoff h3 {
      margin: 0 0 8pt 0;
      font-size: 10.5pt;
      color: var(--brand);
    }

    .form-row {
      display: flex;
      gap: 14pt;
      align-items: center;
      margin-bottom: 6pt;
      font-size: 9pt;
    }
  </style>
</head>
<body>
  <section class="masthead">
    <h1>Pure-Rust Print Typography</h1>
    <p>Multi-column fragmentation · CSS Color 4 (oklch &amp; color-mix) · DeviceCMYK crop marks · PDF/A-4</p>
  </section>

  <article class="editorial">
    <h2>Modern Editorial Layout with Pure-Rust Hyphenation</h2>
    <p>
      Fragmentation-first pagination lets magazines, technical specifications, and bilingual
      documentation flow naturally across balanced multi-column spreads without headless browser
      overhead. Automatic Knuth-Liang hyphenation now spans English, German, French, Spanish,
      Italian, Dutch, and Portuguese dictionaries completely offline.
    </p>
    <p>
      Perceptually uniform color spaces including <code>oklch()</code>, <code>oklab()</code>,
      <code>hwb()</code>, and <code>color-mix()</code> resolve deterministically alongside native
      <code>device-cmyk()</code> inks, PDF blend modes (<code>mix-blend-mode</code>), and vector
      <code>text-shadow</code> accents.
    </p>
  </article>

  <section class="blend-strip">
    <div class="swatches">
      <div class="swatch swatch-a"></div>
      <div class="swatch swatch-b"></div>
      <div class="swatch swatch-c"></div>
    </div>
    <div>
      <strong>CMYK + PDF Blend Modes:</strong> overlapping <code>device-cmyk()</code> and
      <code>oklch()</code> inks composited with <code>mix-blend-mode: multiply</code>, framed by
      3mm bleed and vector crop/registration marks.
    </div>
  </section>

  <section class="signoff">
    <h3>Print Preflight Checklist</h3>
    <div class="form-row">
      <label><input type="checkbox" checked /> Deterministic SHA-256 verified</label>
      <label><input type="checkbox" checked /> Pre-press bleed &amp; crop marks</label>
      <label><input type="radio" checked /> ISO CMYK / sRGB</label>
    </div>
    <div class="form-row">
      <span>Coverage:</span>
      <progress value="92" max="100"></progress>
      <span>Quality score:</span>
      <meter value="0.88" min="0" max="1" optimum="0.9"></meter>
    </div>
  </section>
</body>
</html>
`,
  },
];

export const DEFAULT_EXTRA_CSS = `/* Optional extra CSS applied after document <style> blocks.
 * Example: override page margins or brand accent color live:
 *
 * @page { margin: 16mm; }
 * :root { --accent: #0f766e; }
 */
`;
