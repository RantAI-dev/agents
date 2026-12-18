// Browser-side file exports for the Prism canvas: downloads and SVG → PNG rasterising.

import { svgDataUrl, svgSize } from "./prismRuntime";

export function downloadBlob(name: string, blob: Blob): void {
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.rel = "noopener";
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1500);
}

export function downloadText(name: string, text: string, type = "text/plain"): void {
  downloadBlob(name, new Blob([text], { type: `${type};charset=utf-8` }));
}

/**
 * Rasterises an SVG at 2× through a canvas. Rejects when the browser taints the canvas (an SVG
 * with `<foreignObject>` labels), so callers can fall back to the SVG download.
 */
export async function svgToPngBlob(svg: string, scale = 2): Promise<Blob> {
  const { width, height } = svgSize(svg);
  const img = new Image();
  img.src = svgDataUrl(svg);
  await img.decode();
  const canvas = document.createElement("canvas");
  canvas.width = Math.max(1, Math.round(width * scale));
  canvas.height = Math.max(1, Math.round(height * scale));
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("Canvas is unavailable.");
  ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
  return await new Promise<Blob>((resolve, reject) => {
    try {
      canvas.toBlob((b) => (b ? resolve(b) : reject(new Error("PNG export failed."))), "image/png");
    } catch (err) {
      reject(err);
    }
  });
}

/** Prints only what the given `body` class reveals in print CSS (a deck, a document). */
export function printWithClass(className: string): void {
  document.body.classList.add(className);
  try {
    window.print();
  } finally {
    document.body.classList.remove(className);
  }
}

/** Prints a server-compiled standalone HTML document through a temporary same-origin frame. */
export function printHtmlDocument(html: string): Promise<void> {
  return new Promise((resolve) => {
    const frame = document.createElement("iframe");
    frame.setAttribute("aria-hidden", "true");
    frame.style.cssText = "position:fixed;right:0;bottom:0;width:0;height:0;border:0;opacity:0";
    let done = false;
    const cleanup = () => {
      if (done) return;
      done = true;
      setTimeout(() => frame.remove(), 500);
      resolve();
    };
    frame.onload = () => {
      const win = frame.contentWindow;
      if (!win) {
        cleanup();
        return;
      }
      win.addEventListener("afterprint", cleanup, { once: true });
      setTimeout(cleanup, 30_000);
      win.focus();
      win.print();
    };
    frame.srcdoc = html;
    document.body.append(frame);
  });
}
