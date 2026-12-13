// Cloudflare Worker / Edge Runtime example for `charta-wasm`.
// Bundle `../pkg` via: wasm-pack build crates/charta-wasm --target bundler --release
import { ChartaEngine } from "../pkg/charta_wasm.js";

let cachedEngine = null;

async function getEngine(env) {
  if (cachedEngine) return cachedEngine;
  const engine = new ChartaEngine();
  engine.setLimits(50_000, 200, 64);

  // Load bundled or R2/KV font bytes (.ttf / .otf / .woff / .woff2) once per isolate.
  if (env?.ASSETS) {
    const fontResp = await env.ASSETS.fetch("https://assets.local/Inter-Regular.woff2");
    if (fontResp.ok) {
      engine.registerFont(new Uint8Array(await fontResp.arrayBuffer()));
    }
  }
  cachedEngine = engine;
  return engine;
}

export default {
  async fetch(request, env) {
    if (request.method !== "POST") {
      return new Response("POST HTML to render a deterministic PDF", { status: 405 });
    }
    const html = await request.text();
    const engine = await getEngine(env);
    try {
      const pdfBytes = engine.renderHtml(html);
      return new Response(pdfBytes, {
        status: 200,
        headers: {
          "Content-Type": "application/pdf",
          "Content-Disposition": 'inline; filename="document.pdf"',
          "X-Powered-By": "Charta-WASM",
        },
      });
    } catch (err) {
      return new Response(`Render error: ${err}`, { status: 400 });
    }
  },
};
