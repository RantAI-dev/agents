import { describe, expect, test } from "bun:test";
import {
  ApiRequestError,
  type ChatAttachmentDto,
  type UploadFileRequest,
} from "@rantai/api-client";
import {
  MAX_ATTACH_BYTES,
  type StagedFile,
  bytesToBase64,
  discardUpload,
  fileBadge,
  fileToBase64,
  inlinedOf,
  kindOf,
  mimeOf,
  pageMeta,
  rejectReason,
  stagedMeta,
  uploadStaged,
  uploadedOf,
} from "./attachments";
import { pastedFiles } from "./composerInput";
import { createStagedStore } from "./useStagedFiles";

function dto(over: Partial<ChatAttachmentDto> = {}): ChatAttachmentDto {
  return {
    id: "srv-1",
    filename: "scan.pdf",
    mimeType: "application/pdf",
    kind: "pdf",
    byteSize: 2048,
    pageCount: 4,
    visualPageCount: 2,
    contentUrl: "/v1/files/srv-1/content",
    createdAt: "2026-11-29T08:30:00.000Z",
    ...over,
  };
}

/** A fake upload API whose requests resolve only when the test says so. */
function uploader() {
  const sent: UploadFileRequest[] = [];
  const deleted: string[] = [];
  const pending: ((d: ChatAttachmentDto) => void)[] = [];
  let n = 0;
  return {
    sent,
    deleted,
    finish: (i: number, over: Partial<ChatAttachmentDto> = {}) => {
      const body = sent[i];
      pending[i]?.(dto({ id: `srv-${i}`, filename: body?.filename ?? "", ...over }));
    },
    api: {
      uploadFile: (body: UploadFileRequest) => {
        sent.push(body);
        n += 1;
        return new Promise<ChatAttachmentDto>((resolve) => pending.push(resolve));
      },
      deleteFile: async (id: string) => {
        deleted.push(id);
      },
    },
    count: () => n,
  };
}

const tick = () => new Promise((r) => setTimeout(r, 0));
const file = (name: string, body = "hello", type = "") => new File([body], name, { type });

describe("multimodal acceptance", () => {
  test("online accepts images, PDF and Office up to 15 MB; offline only small text", () => {
    const at = (name: string, size: number, online = true) => rejectReason({ name, size }, online);
    expect(at("shot.png", 10)).toBeNull();
    expect(at("contract.pdf", MAX_ATTACH_BYTES)).toBeNull();
    expect(at("sheet.xlsx", 1)).toBeNull();
    expect(at("huge.pdf", MAX_ATTACH_BYTES + 1)).toBe("huge.pdf is larger than 15 MB.");
    expect(at("song.mp3", 10)).toBe("song.mp3: images, PDF, Office documents and text files only.");
    expect(at("empty.txt", 0)).toBe("empty.txt is empty.");
    expect(at("contract.pdf", 10, false)).toBe(
      "contract.pdf: only text and code files can be attached offline.",
    );
    expect(at("big.md", 200_001, false)).toBe("big.md is larger than 200 KB.");
  });

  test("kind, mime and badge come from the browser type, else the extension", () => {
    expect(kindOf("a.PNG")).toBe("image");
    expect(kindOf("clipboard", "image/png")).toBe("image");
    expect(kindOf("r.pdf")).toBe("pdf");
    expect(kindOf("d.docx")).toBe("document");
    expect(kindOf("q.csv")).toBe("text");
    expect(mimeOf("deck.pptx")).toBe(
      "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    );
    expect(mimeOf("a.jpg", "")).toBe("image/jpeg");
    expect(mimeOf("a.ts")).toBe("text/plain");
    expect(mimeOf("a.bin", "image/webp")).toBe("image/webp");
    expect(
      ["x.pdf", "x.docx", "x.xlsx", "x.pptx", "x.jpeg", "x.csv", "x.txt", "x.yaml"].map((n) =>
        fileBadge(n, kindOf(n)),
      ),
    ).toEqual(["PDF", "DOCX", "XLSX", "PPTX", "JPG", "CSV", "TXT", "YAML"]);
    expect(pageMeta({ kind: "pdf", pageCount: 3, visualPageCount: 2 })).toBe("3p · 2 visual");
    expect(pageMeta({ kind: "document", pageCount: 0, visualPageCount: 0 })).toBe("");
    // The server reports one "page" for images and text files; that is not worth showing.
    expect(pageMeta({ kind: "image", pageCount: 1, visualPageCount: 0 })).toBe("");
    expect(pageMeta({ kind: "text", pageCount: 1, visualPageCount: 0 })).toBe("");
  });
});

describe("base64 upload", () => {
  test("large buffers encode without overflowing the stack and match Buffer", async () => {
    const bytes = new Uint8Array(3 * 1024 * 1024 + 7);
    for (let i = 0; i < bytes.length; i++) bytes[i] = (i * 31) & 0xff;
    expect(bytesToBase64(bytes)).toBe(Buffer.from(bytes).toString("base64"));
    expect(await fileToBase64(new Blob(["hi!"]))).toBe("aGkh");
  });

  test("uploads with filename, mime, base64 body and the Incognito flag", async () => {
    const up = uploader();
    const staged: StagedFile = {
      id: "f-x",
      name: "scan.pdf",
      size: 3,
      mimeType: "application/pdf",
      kind: "pdf",
      status: "uploading",
    };
    const done = uploadStaged(up.api, staged, file("scan.pdf", "hi!"), true);
    await tick();
    expect(up.sent).toEqual([
      { filename: "scan.pdf", mimeType: "application/pdf", dataBase64: "aGkh", isIncognito: true },
    ]);
    up.finish(0);
    const ready = await done;
    expect(ready.status).toBe("ready");
    expect(ready.uploaded?.id).toBe("srv-0");
    expect(stagedMeta({ ...ready, size: 1_258_291 })).toBe("PDF · 1.2 MB · 4p · 2 visual");

    const failing = { uploadFile: () => Promise.reject(new Error("File type not supported.")) };
    const failed = await uploadStaged(failing, staged, file("scan.pdf"), false);
    expect(failed).toMatchObject({ status: "error", error: "File type not supported." });
    expect(stagedMeta(failed)).toBe("File type not supported.");

    const unreadable = new ApiRequestError({
      status: 400,
      code: "invalid_request",
      message: "Invalid request.",
      fieldErrors: [
        { field: "file", code: "unreadable_file", message: "The file could not be read." },
      ],
    });
    const named = await uploadStaged(
      { uploadFile: () => Promise.reject(unreadable) },
      staged,
      file("scan.pdf"),
      false,
    );
    expect(named.error).toBe("The file could not be read.");
  });

  test("only server-accepted files are sent; offline text is inlined instead", () => {
    const base = { size: 1, mimeType: "text/plain", kind: "text" as const };
    const files: StagedFile[] = [
      { ...base, id: "1", name: "a.pdf", status: "ready", uploaded: dto() },
      { ...base, id: "2", name: "b.png", status: "uploading" },
      { ...base, id: "3", name: "c.md", status: "ready", text: "# hi" },
      { ...base, id: "4", name: "d.md", status: "error", error: "x" },
    ];
    expect(uploadedOf(files).map((f) => f.id)).toEqual(["srv-1"]);
    expect(inlinedOf(files)).toEqual([{ name: "c.md", size: 1, text: "# hi" }]);
  });

  test("discarding deletes the server copy, once, and swallows failures", async () => {
    const deleted: string[] = [];
    const api = {
      deleteFile: async (id: string) => {
        deleted.push(id);
        throw new Error("gone");
      },
    };
    const f: StagedFile = {
      id: "l",
      name: "a.pdf",
      size: 1,
      mimeType: "",
      kind: "pdf",
      status: "ready",
    };
    discardUpload(api, f);
    discardUpload(undefined, { ...f, uploaded: dto() });
    discardUpload(api, { ...f, uploaded: dto({ id: "srv-9" }) });
    await tick();
    expect(deleted).toEqual(["srv-9"]);
  });
});

describe("staged file store", () => {
  test("uploads at once, blocks on uploading, and lands each file by id", async () => {
    const up = uploader();
    const store = createStagedStore({ api: up.api, incognito: false });
    store.add([file("a.pdf"), file("b.png", "img", "image/png"), file("x.exe")]);
    expect(store.get().files.map((f) => [f.name, f.kind, f.status])).toEqual([
      ["a.pdf", "pdf", "uploading"],
      ["b.png", "image", "uploading"],
    ]);
    expect(store.get().errors).toEqual([
      "x.exe: images, PDF, Office documents and text files only.",
    ]);
    await tick();
    expect(up.sent.map((s) => s.isIncognito)).toEqual([false, false]);
    up.finish(1, { kind: "image", mimeType: "image/png" });
    await tick();
    expect(store.get().files.map((f) => f.status)).toEqual(["uploading", "ready"]);
    expect(store.get().files[1]?.previewUrl).toStartWith("blob:");
  });

  test("a file removed mid-upload is deleted on the server when its upload returns", async () => {
    const up = uploader();
    const store = createStagedStore({ api: up.api, incognito: false });
    store.add([file("a.pdf")]);
    const id = store.get().files[0]?.id ?? "";
    store.remove(id);
    expect(store.get().files).toEqual([]);
    await tick();
    up.finish(0);
    await tick();
    expect(up.deleted).toEqual(["srv-0"]);
    expect(store.get().files).toEqual([]);
  });

  test("removing, replacing by name and closing delete orphans; release hands files on", async () => {
    const up = uploader();
    const store = createStagedStore({ api: up.api, incognito: true });
    store.add([file("a.pdf"), file("b.pdf"), file("c.pdf")]);
    await tick();
    up.finish(0);
    up.finish(1);
    up.finish(2);
    await tick();
    store.remove(store.get().files[0]?.id ?? "");
    expect(up.deleted).toEqual(["srv-0"]);
    store.add([file("b.pdf", "v2")]);
    expect(up.deleted).toEqual(["srv-0", "srv-1"]);
    expect(store.get().files.map((f) => f.name)).toEqual(["b.pdf", "c.pdf"]);
    const sent = store.release({ revokePreviews: true });
    expect(sent.map((f) => f.name)).toEqual(["b.pdf", "c.pdf"]);
    store.dispose();
    await tick();
    // A file still uploading at release was never sent (only ready files are), so it is an orphan.
    up.finish(3);
    await tick();
    expect(up.deleted).toEqual(["srv-0", "srv-1", "srv-3"]);
  });

  test("the modal never deletes the composer's files unless it hands back without them", async () => {
    const up = uploader();
    const owned: StagedFile = {
      id: "f-owned",
      name: "keep.pdf",
      size: 1,
      mimeType: "application/pdf",
      kind: "pdf",
      status: "ready",
      uploaded: dto({ id: "srv-owned" }),
    };
    const modal = createStagedStore({ api: up.api, incognito: false, initial: [owned] });
    modal.remove("f-owned");
    modal.add([file("new.pdf")]);
    await tick();
    up.finish(0);
    await tick();
    modal.dispose(); // closed without Attach
    expect(up.deleted).toEqual(["srv-0"]);

    const composer = createStagedStore({ api: up.api, incognito: false, initial: [owned] });
    composer.replace([]); // Attach after removing it in the modal
    expect(up.deleted).toEqual(["srv-0", "srv-owned"]);
  });

  test("uploads follow the surface's current Incognito flag", async () => {
    const up = uploader();
    const store = createStagedStore({ api: up.api, incognito: false });
    store.sync({ api: up.api, incognito: true });
    store.add([file("secret.pdf")]);
    await tick();
    expect(up.sent.map((s) => s.isIncognito)).toEqual([true]);
  });

  test("Up to five files per turn", () => {
    const store = createStagedStore({ api: uploader().api, incognito: false });
    store.add(["1", "2", "3", "4", "5", "6"].map((n) => file(`${n}.pdf`)));
    expect(store.get().files).toHaveLength(5);
    expect(store.get().errors).toEqual(["Up to 5 files per message; 6.pdf was skipped."]);
  });

  test("offline, text files are read for inlining and binaries are refused", async () => {
    const store = createStagedStore({ incognito: false });
    store.add([file("notes.md", "# hi"), file("scan.pdf")]);
    await tick();
    expect(store.get().files.map((f) => [f.name, f.status, f.text])).toEqual([
      ["notes.md", "ready", "# hi"],
    ]);
    expect(store.get().errors).toEqual([
      "scan.pdf: only text and code files can be attached offline.",
    ]);
  });
});

describe("clipboard paste", () => {
  test("screenshots get unique names so a second paste does not replace the first", () => {
    const shot = file("image.png", "px", "image/png");
    const [a] = pastedFiles({ files: [shot] });
    const [b] = pastedFiles({ files: [], items: [{ kind: "file", getAsFile: () => shot }] });
    expect(a?.name).toMatch(/^Pasted image \d+\.png$/);
    expect(b?.name).toMatch(/^Pasted image \d+\.png$/);
    expect(a?.name).not.toBe(b?.name);
    const named = file("diagram.png", "px", "image/png");
    expect(pastedFiles({ files: [named] })[0]?.name).toBe("diagram.png");
    expect(pastedFiles({ files: [], items: [{ kind: "string", getAsFile: () => null }] })).toEqual(
      [],
    );
  });
});
