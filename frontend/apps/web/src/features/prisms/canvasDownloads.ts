// The canvas's Download menu: the source, plus images, a standalone page or print per kind.

import type { PrismKind, RantaiApi } from "@rantai/api-client";
import type { MenuItem } from "./CanvasMenus";
import { downloadBlob, downloadText, printHtmlDocument, svgToPngBlob } from "./canvasFiles";
import { BuildFailedError, downloadName, loadExportableHtml } from "./prismRuntime";

export function canvasDownloads({
  api,
  prismId,
  title,
  kind,
  version,
  body,
  graphic,
  svg,
  ext,
  notify,
}: {
  api: RantaiApi;
  prismId: string;
  title: string;
  kind: PrismKind;
  version: number;
  body: string;
  /** The themed SVG for an image Prism. */
  graphic: string;
  /** The SVG a Mermaid preview drew, once it has. */
  svg: string | null;
  ext: string;
  notify: (message: string) => void;
}): MenuItem[] {
  const png = (source: string) =>
    svgToPngBlob(source).then(
      (blob) => downloadBlob(downloadName(title, version, "png"), blob),
      () => notify("This graphic can't be rasterised here; download the SVG instead."),
    );
  const downloads: MenuItem[] = [
    {
      id: "source",
      label: "Source",
      hint: `.${ext} · local handles`,
      run: () => downloadText(downloadName(title, version, ext), body),
    },
  ];
  if (kind === "svg" || (kind === "mermaid" && svg)) {
    const source = kind === "svg" ? graphic : (svg ?? "");
    downloads.push(
      {
        id: "svg",
        label: "SVG image",
        hint: ".svg",
        run: () => downloadText(downloadName(title, version, "svg"), source, "image/svg+xml"),
      },
      { id: "png", label: "PNG image", hint: ".png", run: () => png(source) },
    );
  }
  if (kind === "react" || kind === "html" || kind === "mermaid" || kind === "deck") {
    downloads.push({
      id: "html",
      label: "Standalone download",
      hint: ".html",
      run: () =>
        loadExportableHtml(api, prismId, version).then(
          (html) => downloadText(downloadName(title, version, "html"), html, "text/html"),
          (err: unknown) =>
            notify(
              err instanceof BuildFailedError
                ? `v${version} doesn't build, so there is no standalone page to download. Fix it first.`
                : "Couldn't build the standalone download.",
            ),
        ),
    });
  }
  if (kind === "markdown") {
    downloads.push({
      id: "print",
      label: "Print or save as PDF",
      run: () =>
        loadExportableHtml(api, prismId, version).then(
          (html) => printHtmlDocument(html),
          (err: unknown) =>
            notify(
              err instanceof BuildFailedError
                ? `v${version} doesn't build, so there is no document to print. Fix it first.`
                : "Couldn't render the document for printing.",
            ),
        ),
    });
  }

  return downloads;
}
