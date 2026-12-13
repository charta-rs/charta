# Charta

**Pure-Rust, fragmentation-first HTML+CSS Paged Media to PDF engine.**

> *Charta* (Latin: sheet, paper, document) is built from the ground up for crisp multi-page documents—invoices, financial reports, contracts, and books—with zero browser or C dependencies, deterministic PDF output, and strict untrusted-input resource budgets.

## Architecture

```text
HTML + CSS Input
       │
       ▼
1. charta-dom     ──► Flat Arena DOM (Vec<Node>, typed NodeId, zero Rc/RefCell)
       │
       ▼
2. charta-css     ──► CSS & @page Paged Media Cascade (margin boxes, counters, running())
       │
       ▼
3. charta-layout  ──► Fragmentation-First Layout Engine (BoxTree → per-page FragmentTree)
       │
       ▼
4. charta-paint   ──► Per-Page Display List (parallelizable draw commands)
       │
       ▼
5. charta-pdf     ──► Pure-Rust PDF Backend (subset fonts, vectors, images, links, PDF/UA)
       │
       ▼
charta (Rust crate) + charta-cli (CLI) + Python Wheel (PyO3, Phase 4)
```

## Design Pillars

1. **Fragmentation-First Pagination:** Native CSS Fragmentation Level 3 layout rather than slicing an infinite viewport after layout.
2. **Cache-Friendly Arenas:** Flat `Vec`-backed arenas with typed indices (`NodeId`, `BoxId`, `FragmentId`) for speed and clean Rust ownership.
3. **Deterministic & Safe:** `#![forbid(unsafe_code)]`, byte-for-byte reproducible PDFs, and hard resource budgets (`max_pages`, `max_dom_nodes`, `max_nesting_depth`).
4. **Spec-Driven & Measured:** Continuous visual-diff and performance benchmarking against WeasyPrint (`benchmarks/`).

## Roadmap

- [x] **Phase 0:** Workspace architecture + 5-document benchmark & visual-diff harness
- [ ] **Phase 1:** Walking skeleton (`html5ever` + CSS cascade + `parley` text + pagination + `krilla` PDF)
- [ ] **Phase 2:** Real business documents (full HTML tables with repeating `<thead>`, Flexbox/Grid, PNG/JPEG/SVG)
- [ ] **Phase 3:** CSS Paged Media mastery (16 `@page` margin boxes, named pages, `running()`, `counter(pages)`, `orphans`/`widows`, links & bookmarks)
- [ ] **Phase 4:** Profiling, Rayon parallelism, fuzzing, and PyO3 drop-in Python wheel
