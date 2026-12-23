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
    <code>PDF/A-3b</code> to embed a Factur-X EN 16931 XML attachment.
  </div>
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
