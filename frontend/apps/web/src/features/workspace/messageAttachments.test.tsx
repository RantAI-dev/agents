import { describe, expect, test } from "bun:test";
import type { ChatAttachmentDto } from "@rantai/api-client";
import { type ReactElement, type ReactNode, isValidElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { AttachModal } from "./AttachModal";
import { ChatThreadView } from "./ChatThreadView";
import { canSendTurn } from "./Composer";
import { ContextChips } from "./ContextChips";
import { AttachmentStrip, LightboxView, attachmentMeta } from "./MessageAttachments";
import { UserMessage, editedTurn } from "./UserMessage";
import { type StagedFile, parseAttachments, withAttachments } from "./attachments";
import { EMPTY_CATALOG } from "./chatContext";
import { emptyThread } from "./chatThread";

const PNG: ChatAttachmentDto = {
  id: "img-1",
  filename: "whiteboard.png",
  mimeType: "image/png",
  kind: "image",
  byteSize: 182_272,
  pageCount: 0,
  visualPageCount: 0,
  contentUrl: "/v1/files/img-1/content",
  createdAt: "2026-11-29T08:30:00.000Z",
};
const PDF: ChatAttachmentDto = {
  ...PNG,
  id: "pdf-1",
  filename: "Scanned contract.pdf",
  mimeType: "application/pdf",
  kind: "pdf",
  byteSize: 1_258_291,
  pageCount: 12,
  visualPageCount: 2,
  contentUrl: "/v1/files/pdf-1/content",
};
const XLSX: ChatAttachmentDto = {
  ...PDF,
  id: "x-1",
  filename: "Q3.xlsx",
  kind: "document",
  pageCount: 0,
  visualPageCount: 0,
};
const fileUrl = (a: ChatAttachmentDto) => `https://api.test${a.contentUrl}`;

type Props = Record<string, unknown> & { children?: ReactNode };

/** Every element in a hook-free component's output, so handlers can be called directly. */
function elements(node: ReactNode): ReactElement<Props>[] {
  if (Array.isArray(node)) return node.flatMap(elements);
  if (!isValidElement<Props>(node)) return [];
  return [node, ...elements(node.props.children)];
}

describe("structured attachments on a user turn", () => {
  const html = renderToStaticMarkup(
    <UserMessage content="Compare these" attachments={[PNG, PDF, XLSX]} fileUrl={fileUrl} />,
  );

  test("images render as lazy thumbnails that open a lightbox", () => {
    expect(html).toContain(
      '<img src="https://api.test/v1/files/img-1/content" alt="whiteboard.png" loading="lazy"',
    );
    expect(html).toContain('aria-label="Open image whiteboard.png"');
    expect(html).toContain("msg-atts__images is-single");
    expect(html).not.toContain('class="lightbox"');
  });

  test("documents are cards linking to the original, with type, size, pages and vision", () => {
    expect(html).toContain(
      '<a class="msg-doc" href="https://api.test/v1/files/pdf-1/content" target="_blank" rel="noopener noreferrer"',
    );
    expect(html).toContain('data-tone="pdf" aria-hidden="true">PDF</span>');
    expect(html).toContain('data-tone="xlsx" aria-hidden="true">XLSX</span>');
    expect(html).toContain("PDF · 1.2 MB · 12 pages");
    expect(html).toContain("Vision · 2 pages");
    expect(html.match(/Vision ·/g)).toHaveLength(1);
    expect(attachmentMeta({ ...PDF, pageCount: 1 })).toBe("PDF · 1.2 MB · 1 page");
    expect(attachmentMeta({ ...PNG, pageCount: 1 })).toBe("PNG · 178 KB");
  });

  test("the prompt is clean text after the files, and still copyable", () => {
    expect(html).toContain('<div class="msg__body">Compare these</div>');
    expect(html.indexOf("msg-atts")).toBeLessThan(html.indexOf("msg__body"));
    expect(html).toContain('aria-label="Copy prompt"');
    const filesOnly = renderToStaticMarkup(<UserMessage content="" attachments={[PNG]} />);
    expect(filesOnly).not.toContain("msg__body");
    expect(filesOnly).not.toContain("Copy prompt");
    expect(filesOnly).toContain('src="/v1/files/img-1/content"');
  });

  test("clicking a thumbnail asks to open that image", () => {
    const opened: string[] = [];
    const tree = AttachmentStrip({
      attachments: [PNG, PDF],
      fileUrl,
      onOpenImage: (id) => opened.push(id),
    });
    const thumb = elements(tree).find((e) => e.props["aria-label"] === "Open image whiteboard.png");
    (thumb?.props.onClick as () => void)();
    expect(opened).toEqual(["img-1"]);
  });
});

describe("image lightbox", () => {
  test("open: full image, name and size, an Open original link and a close button", () => {
    const html = renderToStaticMarkup(
      <UserMessage content="" attachments={[PNG]} fileUrl={fileUrl} defaultImageId="img-1" />,
    );
    expect(html).toContain('class="lightbox"');
    expect(html).toContain('aria-label="whiteboard.png"');
    expect(html).toContain('class="lightbox__img" src="https://api.test/v1/files/img-1/content"');
    expect(html).toContain("PNG · 178 KB");
    expect(html).toMatch(
      /<a class="lightbox__open" href="https:\/\/api\.test\/v1\/files\/img-1\/content" target="_blank" rel="noopener noreferrer">.*Open original<\/a>/,
    );
    expect(html).toContain('aria-label="Close image"');
  });

  test("Escape, a backdrop click and × close it; clicks on the image do not", () => {
    let closed = 0;
    const tree = LightboxView({
      image: PNG,
      src: "u",
      onClose: () => {
        closed += 1;
      },
    });
    const all = elements(tree);
    const dialog = all.find((e) => e.type === "dialog");
    const keyDown = dialog?.props.onKeyDown as (e: { key: string }) => void;
    const click = dialog?.props.onClick as (e: { target: unknown; currentTarget: unknown }) => void;
    keyDown({ key: "Enter" });
    expect(closed).toBe(0);
    keyDown({ key: "Escape" });
    expect(closed).toBe(1);
    const self = {};
    click({ target: {}, currentTarget: self });
    expect(closed).toBe(1);
    click({ target: self, currentTarget: self });
    expect(closed).toBe(2);
    const x = all.find((e) => e.props["aria-label"] === "Close image");
    (x?.props.onClick as () => void)();
    expect(closed).toBe(3);
    let prevented = false;
    (dialog?.props.onCancel as (e: { preventDefault: () => void }) => void)({
      preventDefault: () => {
        prevented = true;
      },
    });
    expect(prevented).toBe(true);
  });

  test("a non-image id opens nothing", () => {
    const html = renderToStaticMarkup(
      <UserMessage content="" attachments={[PDF]} defaultImageId="pdf-1" />,
    );
    expect(html).not.toContain('class="lightbox"');
  });
});

describe("legacy and edits", () => {
  test("old inline-fenced turns still render as file cards with no structured strip", () => {
    const content = withAttachments("Summarize", [{ name: "q3.csv", size: 7, text: "a,b\n1,2" }]);
    const html = renderToStaticMarkup(<UserMessage content={content} attachments={[]} />);
    expect(html).toContain('class="msg-file__name">q3.csv</span>');
    expect(html).toContain("CSV · 7 B");
    expect(html).not.toContain("msg-atts");
    expect(html).not.toContain("```");
  });

  test("Edit resends uploaded files unchanged and folds legacy files back into the text", () => {
    expect(editedTurn("  new ask ", [PNG, PDF], [])).toEqual({
      text: "new ask",
      attachments: [PNG, PDF],
    });
    expect(editedTurn("", [PNG], [])).toEqual({ text: "", attachments: [PNG] });
    const legacy = parseAttachments(
      withAttachments("old", [{ name: "a.md", size: 2, text: "hi" }]),
    ).files;
    expect(editedTurn("new", [], legacy)).toEqual({
      text: withAttachments("new", [{ name: "a.md", size: 2, text: "hi" }]),
    });
    expect(editedTurn("  ", [], [])).toBeNull();
  });

  test("the thread passes each turn's attachments and the URL resolver to the message", () => {
    const html = renderToStaticMarkup(
      <ChatThreadView
        thread={{
          ...emptyThread(),
          messages: [
            { id: "u1", role: "user", content: "", status: "done", attachments: [PDF] },
            { id: "a1", role: "assistant", content: "Read it.", status: "done" },
          ],
        }}
        fileUrl={fileUrl}
        onRetry={() => 0}
      />,
    );
    expect(html).toContain('href="https://api.test/v1/files/pdf-1/content"');
    // A files-only turn can still be retried.
    expect(html).toContain('aria-label="Retry"');
  });
});

const staged = (over: Partial<StagedFile>): StagedFile => ({
  id: "f-1",
  name: "shot.png",
  size: 48_000,
  mimeType: "image/png",
  kind: "image",
  status: "ready",
  ...over,
});

describe("composer previews", () => {
  const chips = (files: StagedFile[]) =>
    renderToStaticMarkup(
      <ContextChips
        files={files}
        onRemoveFile={() => 0}
        prisms={[]}
        onRemovePrism={() => 0}
        designSystem={null}
        onClearDesignSystem={() => 0}
        toolCount={0}
        onClearTools={() => 0}
      />,
    );

  test("images are thumbnails with a spinner while uploading; files are typed cards", () => {
    const html = chips([
      staged({ status: "uploading", previewUrl: "blob:shot" }),
      staged({
        id: "f-2",
        name: "scan.pdf",
        kind: "pdf",
        size: 1_258_291,
        uploaded: { ...PDF, pageCount: 3 },
      }),
      staged({ id: "f-3", name: "bad.docx", kind: "document", status: "error", error: "Too big" }),
    ]);
    expect(html).toContain('class="att-thumb is-uploading" aria-busy="true"');
    expect(html).toContain('<img src="blob:shot" alt="shot.png"/>');
    expect(html).toContain('class="att-spin" aria-label="Uploading"');
    expect(html).toContain('data-tone="pdf"');
    expect(html).toContain("1.2 MB · 3p · 2 visual");
    expect(html).toContain('class="att-card is-error" data-tone="docx"');
    expect(html).toContain("Too big");
    expect(html).toContain('aria-label="Remove scan.pdf"');
    expect(html.indexOf("att-thumb")).toBeLessThan(html.indexOf("att-card"));
  });

  test("Send waits for every upload and needs text or a ready file", () => {
    expect(canSendTurn("", [], false)).toBe(false);
    expect(canSendTurn("hi", [], false)).toBe(true);
    expect(canSendTurn("hi", [], true)).toBe(false);
    expect(canSendTurn("", [staged({})], false)).toBe(true);
    expect(canSendTurn("hi", [staged({ status: "uploading" })], false)).toBe(false);
    expect(canSendTurn("", [staged({ status: "error" })], false)).toBe(false);
  });

  test("the modal shows staged files and holds Attach while one is uploading", () => {
    const modal = (files: StagedFile[]) =>
      renderToStaticMarkup(
        <AttachModal
          open
          onClose={() => 0}
          incognito={false}
          catalog={EMPTY_CATALOG}
          loading={false}
          initialTab="upload"
          files={files}
          prismIds={[]}
          kbIds={[]}
          onAttach={() => 0}
        />,
      );
    const busy = modal([staged({ status: "uploading", previewUrl: "blob:p" })]);
    expect(busy).toMatch(/<button[^>]*disabled=""[^>]*>Uploading…<\/button>/);
    expect(busy).toContain('<img src="blob:p" alt=""/>');
    const ready = modal([
      staged({
        name: "scan.pdf",
        kind: "pdf",
        size: 1_258_291,
        uploaded: { ...PDF, pageCount: 4 },
      }),
    ]);
    expect(ready).toContain("PDF · 1.2 MB · 4p · 2 visual");
    expect(ready).toMatch(/<button[^>]*rai-btn--primary[^>]*>Attach to chat<\/button>/);
    expect(ready).not.toMatch(/rai-btn--primary[^>]*disabled/);
  });
});
