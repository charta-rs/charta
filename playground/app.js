import init, { ChartaEngine, version } from "./pkg/charta_wasm.js";
import { DEFAULT_EXTRA_CSS, PRESETS } from "./presets.js";

const els = {
  wasmVersionBadge: document.getElementById("wasmVersionBadge"),
  presetSelect: document.getElementById("presetSelect"),
  standardSelect: document.getElementById("standardSelect"),
  optionsToggle: document.getElementById("optionsToggle"),
  optionsDrawer: document.getElementById("optionsDrawer"),
  autoRenderCheckbox: document.getElementById("autoRenderCheckbox"),
  attachFacturXCheckbox: document.getElementById("attachFacturXCheckbox"),
  creationDateInput: document.getElementById("creationDateInput"),
  metaTitleInput: document.getElementById("metaTitleInput"),
  metaLangInput: document.getElementById("metaLangInput"),
  pageRangeInput: document.getElementById("pageRangeInput"),
  fontUploadInput: document.getElementById("fontUploadInput"),
  fontChips: document.getElementById("fontChips"),
  renderBtn: document.getElementById("renderBtn"),
  downloadBtn: document.getElementById("downloadBtn"),
  themeToggle: document.getElementById("themeToggle"),
  themeIcon: document.getElementById("themeIcon"),
  tabHtml: document.getElementById("tabHtml"),
  tabCss: document.getElementById("tabCss"),
  tabXml: document.getElementById("tabXml"),
  xmlActiveDot: document.getElementById("xmlActiveDot"),
  copyCodeBtn: document.getElementById("copyCodeBtn"),
  resetPresetBtn: document.getElementById("resetPresetBtn"),
  codeEditor: document.getElementById("codeEditor"),
  presetDescription: document.getElementById("presetDescription"),
  editorStats: document.getElementById("editorStats"),
  splitter: document.getElementById("splitter"),
  editorPane: document.getElementById("editorPane"),
  workbench: document.getElementById("workbench"),
  statusPill: document.getElementById("statusPill"),
  metricPages: document.getElementById("metricPages"),
  metricTime: document.getElementById("metricTime"),
  metricSize: document.getElementById("metricSize"),
  metricNodes: document.getElementById("metricNodes"),
  metricSha: document.getElementById("metricSha"),
  detResult: document.getElementById("detResult"),
  verifyDetBtn: document.getElementById("verifyDetBtn"),
  openNewTabLink: document.getElementById("openNewTabLink"),
  errorBanner: document.getElementById("errorBanner"),
  errorMessage: document.getElementById("errorMessage"),
  pdfPreview: document.getElementById("pdfPreview"),
  previewEmpty: document.getElementById("previewEmpty"),
  profileBadges: document.getElementById("profileBadges"),
};

const state = {
  engine: null,
  ready: false,
  activeTab: "html",
  currentPresetId: PRESETS[0].id,
  buffers: {
    html: "",
    css: DEFAULT_EXTRA_CSS,
    xml: "",
  },
  loadedFonts: [],
  lastPdfBytes: null,
  lastBlobUrl: null,
  lastSha256: null,
  debounceTimer: null,
};

const templateCache = new Map();

function formatBytes(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

async function sha256Hex(bytes) {
  if (globalThis.crypto?.subtle) {
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    return Array.from(new Uint8Array(digest))
      .map((b) => b.toString(16).padStart(2, "0"))
      .join("");
  }
  // Fallback FNV-1a hex if crypto.subtle is unavailable on non-HTTPS origin.
  let h = 2166136261;
  for (let i = 0; i < bytes.length; i += 1) {
    h ^= bytes[i];
    h = Math.imul(h, 16777619);
  }
  return (h >>> 0).toString(16).padStart(8, "0");
}

function setStatus(text, kind = "ok") {
  els.statusPill.textContent = text;
  els.statusPill.classList.remove("is-loading", "is-error");
  if (kind === "loading") els.statusPill.classList.add("is-loading");
  if (kind === "error") els.statusPill.classList.add("is-error");
}

function showError(message) {
  els.errorMessage.textContent = String(message);
  els.errorBanner.hidden = false;
  setStatus("Validation / Render Error", "error");
}

function clearError() {
  els.errorBanner.hidden = true;
  els.errorMessage.textContent = "";
}

function renderFontChips() {
  els.fontChips.innerHTML = "";
  if (state.loadedFonts.length === 0) {
    const empty = document.createElement("span");
    empty.className = "font-chip";
    empty.textContent = "None (upload a .ttf/.woff2 or use @font-face)";
    els.fontChips.appendChild(empty);
    return;
  }
  for (const font of state.loadedFonts) {
    const chip = document.createElement("span");
    chip.className = "font-chip";
    chip.textContent = `${font.label} (${formatBytes(font.bytes)})`;
    els.fontChips.appendChild(chip);
  }
}

function updateProfileBadges() {
  const std = els.standardSelect.value;
  const attachXml = els.attachFacturXCheckbox.checked && state.buffers.xml.trim().length > 0;
  const pageSpec = els.pageRangeInput?.value.trim() ?? "";
  els.xmlActiveDot.hidden = !attachXml;

  const badges = [
    { text: "100% Client-Side WASM", compliance: false },
    { text: std.toUpperCase(), compliance: std !== "standard" },
  ];
  if (attachXml) {
    badges.push({ text: "Factur-X XML", compliance: true });
  }
  if (pageSpec.length > 0) {
    badges.push({ text: `Pages: ${pageSpec}`, compliance: false });
  }
  badges.push({ text: `${state.loadedFonts.length} font(s)`, compliance: false });

  els.profileBadges.innerHTML = "";
  for (const b of badges) {
    const span = document.createElement("span");
    span.className = b.compliance ? "profile-badge is-compliance" : "profile-badge";
    span.textContent = b.text;
    els.profileBadges.appendChild(span);
  }
}

function parsePageRangeIndices(spec, totalPages) {
  const indices = [];
  for (const rawPart of spec.split(",")) {
    const token = rawPart.trim();
    if (!token) throw new Error(`Invalid empty page range in "${spec}"`);
    if (token.includes("-")) {
      const parts = token.split("-");
      if (parts.length !== 2) throw new Error(`Invalid page range "${token}"`);
      const start = parts[0].trim() ? Number(parts[0].trim()) : 1;
      const end = parts[1].trim() ? Number(parts[1].trim()) : totalPages;
      if (!Number.isInteger(start) || !Number.isInteger(end) || start < 1 || end < 1) {
        throw new Error(`Page numbers must be positive integers in "${token}"`);
      }
      if (start > end) throw new Error(`Page range start (${start}) exceeds end (${end})`);
      if (end > totalPages) {
        throw new Error(`Requested page ${end} exceeds document page count (${totalPages})`);
      }
      for (let p = start; p <= end; p += 1) indices.push(p - 1);
    } else {
      const p = Number(token);
      if (!Number.isInteger(p) || p < 1) {
        throw new Error(`Invalid page number "${token}"`);
      }
      if (p > totalPages) {
        throw new Error(`Requested page ${p} exceeds document page count (${totalPages})`);
      }
      indices.push(p - 1);
    }
  }
  return new Uint32Array(indices);
}

function updateEditorStats() {
  const text = els.codeEditor.value;
  const lines = text.length === 0 ? 0 : text.split("\n").length;
  els.editorStats.textContent = `${lines.toLocaleString()} lines · ${text.length.toLocaleString()} chars`;
}

function switchTab(tabName) {
  state.buffers[state.activeTab] = els.codeEditor.value;
  state.activeTab = tabName;
  els.codeEditor.value = state.buffers[tabName];

  const tabs = [
    [els.tabHtml, "html"],
    [els.tabCss, "css"],
    [els.tabXml, "xml"],
  ];
  for (const [btn, key] of tabs) {
    const active = key === tabName;
    btn.classList.toggle("is-active", active);
    btn.setAttribute("aria-selected", String(active));
  }
  updateEditorStats();
}

async function loadTemplateBundle() {
  try {
    const resp = await fetch("./templates/bundle.json");
    if (!resp.ok) return;
    const bundle = await resp.json();
    for (const [key, value] of Object.entries(bundle)) {
      if (typeof value === "string") {
        templateCache.set(key, value);
      }
    }
  } catch {
    // Fallback to individual template fetches if bundle.json is absent.
  }
}

async function fetchTextCached(url) {
  if (templateCache.has(url)) return templateCache.get(url);
  const resp = await fetch(url);
  if (!resp.ok) throw new Error(`Failed to fetch ${url} (HTTP ${resp.status})`);
  const text = await resp.text();
  templateCache.set(url, text);
  return text;
}

async function loadPreset(presetId, { autoRender = true } = {}) {
  const preset = PRESETS.find((p) => p.id === presetId) ?? PRESETS[0];

  try {
    const html = preset.htmlPath ? await fetchTextCached(preset.htmlPath) : preset.inlineHtml;
    const xml = preset.xmlPath ? await fetchTextCached(preset.xmlPath) : "";

    state.currentPresetId = preset.id;
    els.presetSelect.value = preset.id;
    els.presetDescription.textContent = preset.description;

    state.buffers.html = html;
    state.buffers.css = DEFAULT_EXTRA_CSS;
    state.buffers.xml = xml;

    els.standardSelect.value = preset.defaultStandard;
    els.attachFacturXCheckbox.checked = Boolean(preset.defaultAttachFacturX && xml.trim().length > 0);
    els.metaTitleInput.value = "";
    els.metaLangInput.value = "";
    if (els.pageRangeInput) els.pageRangeInput.value = "";

    state.activeTab = "html";
    els.codeEditor.value = state.buffers.html;
    switchTab("html");
    updateProfileBadges();

    if (autoRender && state.ready) {
      await renderCurrentDocument();
    }
  } catch (err) {
    els.presetSelect.value = state.currentPresetId;
    showError(`Could not load preset "${preset.label}": ${err.message ?? err}`);
  }
}

function configureEngineFromUi() {
  const engine = state.engine;
  engine.setPdfStandard(els.standardSelect.value);

  const dateVal = els.creationDateInput.value.trim();
  engine.setCreationDate(dateVal.length > 0 ? dateVal : null);

  const titleVal = els.metaTitleInput.value.trim();
  const langVal = els.metaLangInput.value.trim();
  engine.setMetadata(
    titleVal.length > 0 ? titleVal : null,
    langVal.length > 0 ? langVal : null,
    null,
    null,
  );

  engine.clearAttachments();
  if (els.attachFacturXCheckbox.checked && state.buffers.xml.trim().length > 0) {
    const xmlBytes = new TextEncoder().encode(state.buffers.xml);
    engine.addFacturX(xmlBytes);
  }
}

function runSingleRender() {
  state.buffers[state.activeTab] = els.codeEditor.value;
  configureEngineFromUi();

  const extraCss = state.buffers.css.trim().length > 0 ? [state.buffers.css] : [];
  const pageSpec = els.pageRangeInput?.value.trim() ?? "";
  const t0 = performance.now();

  if (pageSpec.length > 0 && typeof state.engine.layoutDocument === "function") {
    const doc = state.engine.layoutDocument(state.buffers.html, extraCss);
    try {
      const totalPages = doc.pageCount;
      const indices = parsePageRangeIndices(pageSpec, totalPages);
      const pdfBytes = doc.renderPages(indices);
      const elapsedMs = performance.now() - t0;
      return {
        pdfBytes,
        stats: {
          pages: indices.length,
          domNodes: 0,
          pdfBytes: pdfBytes.byteLength,
          elapsedMs,
        },
      };
    } finally {
      doc.free();
    }
  }

  const res = state.engine.renderHtmlProfiled(state.buffers.html, extraCss);
  const elapsedMs = performance.now() - t0;

  const pdfBytes = res.pdf;
  const stats = {
    pages: res.pages,
    domNodes: res.domNodes,
    pdfBytes: res.pdfBytes,
    elapsedMs,
  };
  res.free();
  return { pdfBytes, stats };
}

async function renderCurrentDocument() {
  if (!state.ready || !state.engine) return;
  clearError();
  els.detResult.hidden = true;
  setStatus("Rendering...", "loading");

  try {
    const { pdfBytes, stats } = runSingleRender();
    const sha = await sha256Hex(pdfBytes);

    state.lastPdfBytes = pdfBytes;
    state.lastSha256 = sha;

    if (state.lastBlobUrl) {
      URL.revokeObjectURL(state.lastBlobUrl);
    }
    const blob = new Blob([pdfBytes], { type: "application/pdf" });
    const blobUrl = URL.createObjectURL(blob);
    state.lastBlobUrl = blobUrl;

    els.pdfPreview.src = blobUrl;
    els.previewEmpty.hidden = true;
    els.openNewTabLink.href = blobUrl;
    els.openNewTabLink.setAttribute("aria-disabled", "false");
    els.downloadBtn.disabled = false;
    els.verifyDetBtn.disabled = false;

    els.metricPages.textContent = String(stats.pages);
    els.metricTime.textContent = stats.elapsedMs.toFixed(1);
    els.metricSize.textContent = formatBytes(stats.pdfBytes);
    els.metricNodes.textContent = stats.domNodes.toLocaleString();
    els.metricSha.textContent = `sha256: ${sha.slice(0, 12)}`;

    setStatus("Rendered", "ok");
    updateProfileBadges();
  } catch (err) {
    showError(err?.message ?? String(err));
    updateProfileBadges();
  }
}

async function verifyDeterminism() {
  if (!state.ready || !state.engine) return;
  clearError();
  setStatus("Verifying 2x...", "loading");
  try {
    const runA = runSingleRender();
    const runB = runSingleRender();
    const shaA = await sha256Hex(runA.pdfBytes);
    const shaB = await sha256Hex(runB.pdfBytes);

    const identical =
      shaA === shaB &&
      runA.pdfBytes.length === runB.pdfBytes.length &&
      runA.pdfBytes.every((b, idx) => b === runB.pdfBytes[idx]);

    els.metricSha.textContent = `sha256: ${shaA.slice(0, 12)}`;
    els.detResult.hidden = false;
    els.detResult.classList.toggle("is-fail", !identical);
    els.detResult.textContent = identical ? "2/2 byte-identical" : "Mismatch detected!";
    setStatus(identical ? "Deterministic ✓" : "Mismatch", identical ? "ok" : "error");
  } catch (err) {
    showError(err?.message ?? String(err));
  }
}

function scheduleAutoRender() {
  if (!els.autoRenderCheckbox.checked || !state.ready) return;
  if (state.debounceTimer) clearTimeout(state.debounceTimer);
  state.debounceTimer = setTimeout(() => {
    renderCurrentDocument();
  }, 320);
}

async function loadBundledFonts() {
  try {
    const resp = await fetch("./fonts/manifest.json");
    if (!resp.ok) return;
    const manifest = await resp.json();
    const fonts = Array.isArray(manifest.fonts) ? manifest.fonts : [];
    for (const font of fonts) {
      const fResp = await fetch(font.url);
      if (!fResp.ok) continue;
      const bytes = new Uint8Array(await fResp.arrayBuffer());
      state.engine.registerFont(bytes);
      state.loadedFonts.push({ label: font.label, bytes: bytes.byteLength });
    }
  } catch {
    // Gracefully continue if bundled fonts manifest is absent.
  }
  renderFontChips();
}

function setupTheme() {
  const saved = localStorage.getItem("charta-playground-theme");
  const initial = saved ?? "light";
  document.documentElement.dataset.theme = initial;
  els.themeIcon.textContent = initial === "dark" ? "☀" : "☾";

  els.themeToggle.addEventListener("click", () => {
    const next = document.documentElement.dataset.theme === "dark" ? "light" : "dark";
    document.documentElement.dataset.theme = next;
    els.themeIcon.textContent = next === "dark" ? "☀" : "☾";
    localStorage.setItem("charta-playground-theme", next);
  });
}

function setupSplitter() {
  let dragging = false;

  const onMove = (clientX) => {
    const rect = els.workbench.getBoundingClientRect();
    const pct = ((clientX - rect.left) / rect.width) * 100;
    const clamped = Math.min(72, Math.max(26, pct));
    els.editorPane.style.flex = `0 0 ${clamped.toFixed(2)}%`;
  };

  els.splitter.addEventListener("mousedown", (e) => {
    dragging = true;
    els.splitter.classList.add("is-dragging");
    document.body.style.userSelect = "none";
    els.pdfPreview.style.pointerEvents = "none";
    e.preventDefault();
  });

  window.addEventListener("mousemove", (e) => {
    if (!dragging) return;
    onMove(e.clientX);
  });

  window.addEventListener("mouseup", () => {
    if (!dragging) return;
    dragging = false;
    els.splitter.classList.remove("is-dragging");
    document.body.style.userSelect = "";
    els.pdfPreview.style.pointerEvents = "";
  });
}

function setupEventListeners() {
  els.presetSelect.addEventListener("change", () => {
    loadPreset(els.presetSelect.value);
  });

  els.standardSelect.addEventListener("change", () => {
    const std = els.standardSelect.value;
    if ((std === "pdf/a-3b" || std === "pdf/a-3a" || std === "pdf/a-4f") && state.buffers.xml.trim().length > 0) {
      els.attachFacturXCheckbox.checked = true;
    } else if (std === "pdf/a-2b" || std === "pdf/a-2a" || std === "pdf/a-4") {
      els.attachFacturXCheckbox.checked = false;
    }
    updateProfileBadges();
    renderCurrentDocument();
  });

  els.optionsToggle.addEventListener("click", () => {
    const expanded = els.optionsToggle.getAttribute("aria-expanded") === "true";
    els.optionsToggle.setAttribute("aria-expanded", String(!expanded));
    els.optionsDrawer.hidden = expanded;
  });

  els.attachFacturXCheckbox.addEventListener("change", () => {
    updateProfileBadges();
    renderCurrentDocument();
  });

  for (const input of [
    els.creationDateInput,
    els.metaTitleInput,
    els.metaLangInput,
    els.pageRangeInput,
  ]) {
    if (input) input.addEventListener("change", () => renderCurrentDocument());
  }

  els.fontUploadInput.addEventListener("change", async (e) => {
    const files = Array.from(e.target.files ?? []);
    if (!files.length || !state.engine) return;
    for (const file of files) {
      const bytes = new Uint8Array(await file.arrayBuffer());
      state.engine.registerFont(bytes);
      state.loadedFonts.push({ label: file.name, bytes: bytes.byteLength });
    }
    renderFontChips();
    updateProfileBadges();
    await renderCurrentDocument();
    e.target.value = "";
  });

  els.tabHtml.addEventListener("click", () => switchTab("html"));
  els.tabCss.addEventListener("click", () => switchTab("css"));
  els.tabXml.addEventListener("click", () => switchTab("xml"));

  els.codeEditor.addEventListener("input", () => {
    state.buffers[state.activeTab] = els.codeEditor.value;
    updateEditorStats();
    scheduleAutoRender();
  });

  els.codeEditor.addEventListener("keydown", (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
      e.preventDefault();
      renderCurrentDocument();
      return;
    }
    if (e.key === "Tab") {
      e.preventDefault();
      const start = els.codeEditor.selectionStart;
      const end = els.codeEditor.selectionEnd;
      const val = els.codeEditor.value;
      els.codeEditor.value = `${val.slice(0, start)}  ${val.slice(end)}`;
      els.codeEditor.selectionStart = els.codeEditor.selectionEnd = start + 2;
      state.buffers[state.activeTab] = els.codeEditor.value;
      updateEditorStats();
      scheduleAutoRender();
    }
  });

  els.copyCodeBtn.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(els.codeEditor.value);
      const prev = els.copyCodeBtn.textContent;
      els.copyCodeBtn.textContent = "Copied!";
      setTimeout(() => {
        els.copyCodeBtn.textContent = prev;
      }, 1200);
    } catch {
      els.codeEditor.select();
    }
  });

  els.resetPresetBtn.addEventListener("click", () => {
    loadPreset(state.currentPresetId);
  });

  els.renderBtn.addEventListener("click", () => renderCurrentDocument());
  els.verifyDetBtn.addEventListener("click", () => verifyDeterminism());

  els.downloadBtn.addEventListener("click", () => {
    if (!state.lastPdfBytes) return;
    const preset = PRESETS.find((p) => p.id === state.currentPresetId);
    const filename = preset?.filename ?? "charta-output.pdf";
    const blob = new Blob([state.lastPdfBytes], { type: "application/pdf" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  });
}

async function bootstrap() {
  setupTheme();
  setupSplitter();
  setupEventListeners();

  // Populate preset dropdown.
  for (const preset of PRESETS) {
    const opt = document.createElement("option");
    opt.value = preset.id;
    opt.textContent = preset.label;
    els.presetSelect.appendChild(opt);
  }

  // Load bundled templates & initial preset while WASM initializes.
  const presetPromise = loadTemplateBundle().then(() =>
    loadPreset(PRESETS[0].id, { autoRender: false }),
  );

  try {
    setStatus("Loading WASM...", "loading");
    await init();
    state.engine = new ChartaEngine();
    state.engine.setLimits(200_000, 250, 64);

    els.wasmVersionBadge.textContent = `v${version()} WASM`;

    setStatus("Loading fonts...", "loading");
    await Promise.all([loadBundledFonts(), presetPromise]);

    state.ready = true;
    els.renderBtn.disabled = false;
    updateProfileBadges();
    await renderCurrentDocument();
  } catch (err) {
    showError(`Failed to initialize Charta WASM engine: ${err?.message ?? err}`);
  }
}

bootstrap();
