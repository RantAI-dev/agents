import type { KbDocumentDto } from "@rantai/api-client";
import { type RefObject, useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { fileKind } from "./kbFiles";

/** True once the element has been near the viewport; a long library loads only what is seen. */
export function useSeen(ref: RefObject<Element | null>): boolean {
  const [seen, setSeen] = useState(false);
  useEffect(() => {
    const el = ref.current;
    if (seen || !el) return;
    if (typeof IntersectionObserver === "undefined") {
      setSeen(true);
      return;
    }
    const io = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) setSeen(true);
      },
      { rootMargin: "240px" },
    );
    io.observe(el);
    return () => io.disconnect();
  }, [ref, seen]);
  return seen;
}

/** The original file as an object URL, released when the document changes or the view closes. */
export function useFileUrl(
  api: RantaiApi,
  doc: Pick<KbDocumentDto, "id" | "kbId">,
  enabled: boolean,
  /** The browser renders by type, so the caller names the one it expects. */
  type?: string,
): { url: string | null; failed: boolean } {
  const [state, setState] = useState<{ url: string | null; failed: boolean }>({
    url: null,
    failed: false,
  });
  useEffect(() => {
    if (!enabled) return;
    let alive = true;
    let url: string | null = null;
    setState({ url: null, failed: false });
    api
      .getKbDocumentFile(doc.kbId, doc.id)
      .then((blob) => {
        if (!alive) return;
        url = URL.createObjectURL(type ? new Blob([blob], { type }) : blob);
        setState({ url, failed: false });
      })
      .catch(() => {
        if (alive) setState({ url: null, failed: true });
      });
    return () => {
      alive = false;
      if (url) URL.revokeObjectURL(url);
    };
  }, [api, doc.kbId, doc.id, enabled, type]);
  return state;
}

/** Opening text per document. Read by id, so only someone the server lists the document to sees it. */
const snippets = new WeakMap<RantaiApi, Map<string, Promise<string>>>();
const SNIPPET_CHARS = 600;

function openingText(api: RantaiApi, doc: KbDocumentDto): Promise<string> {
  let cache = snippets.get(api);
  if (!cache) {
    cache = new Map();
    snippets.set(api, cache);
  }
  // A reindex runs under a new job, so it reads again.
  const key = `${doc.id}:${doc.ingestJobId ?? ""}:${doc.status}`;
  const hit = cache.get(key);
  if (hit) return hit;
  const run = api
    .getKbDocumentContent(doc.kbId, doc.id, { maxChars: SNIPPET_CHARS })
    .then((r) => r.text ?? "")
    .catch(() => {
      cache.delete(key);
      return "";
    });
  cache.set(key, run);
  return run;
}

export type CardPreview =
  | { kind: "loading" }
  | { kind: "none" }
  | { kind: "text"; text: string }
  | { kind: "image"; url: string };

/** What a card shows: the picture itself, or the first words of the document. */
export function useCardPreview(
  api: RantaiApi,
  doc: KbDocumentDto,
  ref: RefObject<Element | null>,
): CardPreview {
  const seen = useSeen(ref);
  const isImage = fileKind(doc) === "image";
  const image = useFileUrl(api, doc, seen && isImage);
  const own = doc.contentText.trim() ? doc.contentText : null;
  const [text, setText] = useState<string | null>(null);
  const needsText = !own && doc.status === "ready" && (!isImage || image.failed);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new job means new text.
  useEffect(() => {
    if (!seen || !needsText) return;
    let alive = true;
    void openingText(api, doc).then((t) => {
      if (alive) setText(t);
    });
    return () => {
      alive = false;
    };
  }, [api, doc.id, doc.ingestJobId, seen, needsText]);

  if (image.url) return { kind: "image", url: image.url };
  if (isImage && !image.failed) return { kind: "loading" };
  if (own) return { kind: "text", text: own };
  if (!needsText) return { kind: "none" };
  if (text === null) return { kind: "loading" };
  return text.trim() ? { kind: "text", text } : { kind: "none" };
}
