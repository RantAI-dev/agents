import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import react from "@vitejs/plugin-react";
import { type Plugin, defineConfig, searchForWorkspaceRoot } from "vite";

// Same-origin proxy so `__Host-` / SameSite cookies and Origin CSRF behave as in production;
// `changeOrigin` stays off so `agents-server` sees the browser's own Host and Origin.
const apiTarget = process.env.VITE_API_PROXY_TARGET || "http://127.0.0.1:8080";

const FONTS_DIR = fileURLToPath(
  new URL("../../../backend/crates/agents-motion/fonts/", import.meta.url),
);

/**
 * The motion engine's packaged faces (spec §7.3), served and emitted as
 * `assets/motion-fonts/<sha256>.ttf` from the engine crate's `fonts.json`, so the web player and
 * the renderer read the same bytes and a changed face is a new, immutable URL.
 */
function motionFonts(): Plugin {
  const faces = (): { file: string; sha256: string }[] =>
    JSON.parse(readFileSync(`${FONTS_DIR}fonts.json`, "utf8")).faces;
  const prefix = "/assets/motion-fonts/";
  return {
    name: "rantai-motion-fonts",
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        const path = req.url?.split("?")[0] ?? "";
        if (!path.startsWith(prefix)) return next();
        const face = faces().find((f) => path === `${prefix}${f.sha256}.ttf`);
        if (!face) return next();
        res.setHeader("Content-Type", "font/ttf");
        res.setHeader("Cache-Control", "public, max-age=31536000, immutable");
        res.end(readFileSync(`${FONTS_DIR}${face.file}`));
      });
    },
    generateBundle() {
      for (const face of faces()) {
        this.emitFile({
          type: "asset",
          fileName: `assets/motion-fonts/${face.sha256}.ttf`,
          source: readFileSync(`${FONTS_DIR}${face.file}`),
        });
      }
    },
  };
}

export default defineConfig({
  plugins: [react(), motionFonts()],
  // The engine worker is a module worker that imports the WebAssembly glue.
  worker: { format: "es" },
  server: {
    port: 5173,
    proxy: {
      "/v1": { target: apiTarget, changeOrigin: false },
      "/s/": { target: apiTarget, changeOrigin: false },
    },
    // The engine package reads `fonts.json` from the engine crate, outside the frontend workspace.
    fs: { allow: [searchForWorkspaceRoot(process.cwd()), FONTS_DIR] },
  },
  build: {
    outDir: "dist",
    sourcemap: false,
  },
});
