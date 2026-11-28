import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// Same-origin proxy so `__Host-` / SameSite cookies and Origin CSRF behave as in production;
// `changeOrigin` stays off so `agents-server` sees the browser's own Host and Origin.
const apiTarget = process.env.VITE_API_PROXY_TARGET || "http://127.0.0.1:8080";

export default defineConfig({
  plugins: [react()],
  server: {
    port: 5173,
    proxy: {
      "/v1": { target: apiTarget, changeOrigin: false },
      "/s/": { target: apiTarget, changeOrigin: false },
    },
  },
  build: {
    outDir: "dist",
    sourcemap: false,
  },
});
