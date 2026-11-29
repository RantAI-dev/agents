import { describe, expect, test } from "bun:test";
import {
  ATTACH_ACCEPT,
  MAX_ATTACH_BYTES,
  formatBytes,
  isAcceptedFile,
  readAttachment,
  withAttachment,
} from "./attachments";

function file(name: string, text: string, size = text.length) {
  return { name, size, text: async () => text };
}

describe("composer file attachment", () => {
  test("accepts images, PDF, Office documents, then the plain-text types", () => {
    expect(ATTACH_ACCEPT).toBe(
      ".png,.jpg,.jpeg,.webp,.gif,.pdf,.docx,.xlsx,.pptx," +
        ".txt,.md,.json,.csv,.ts,.tsx,.js,.py,.html,.css,.sql,.yaml,.yml,.xml",
    );
    expect(isAcceptedFile("schema.SQL")).toBe(true);
    expect(isAcceptedFile("app.tsx")).toBe(true);
    expect(isAcceptedFile("notes.MD")).toBe(true);
    expect(isAcceptedFile("data.csv")).toBe(true);
    expect(isAcceptedFile("contract.pdf")).toBe(true);
    expect(isAcceptedFile("Shot.PNG")).toBe(true);
    expect(isAcceptedFile("deck.pptx")).toBe(true);
    expect(isAcceptedFile("legacy.doc")).toBe(false);
    expect(isAcceptedFile("archive.json.zip")).toBe(false);
  });

  test("inline reading still takes only text files under 200 KB", async () => {
    expect(await readAttachment(file("a.txt", "hello"))).toEqual({
      ok: true,
      attachment: { name: "a.txt", size: 5, text: "hello" },
    });
    const pdf = await readAttachment(file("a.pdf", "%PDF"));
    expect(pdf.ok).toBe(false);
    const big = await readAttachment(file("big.txt", "x", MAX_ATTACH_BYTES + 1));
    expect(big).toEqual({ ok: false, error: "big.txt is larger than 200 KB." });
    const broken = await readAttachment({
      name: "x.md",
      size: 3,
      text: () => Promise.reject(new Error("io")),
    });
    expect(broken).toEqual({ ok: false, error: "x.md could not be read." });
  });

  test("prepends the file as a fenced block before the typed prompt", () => {
    const attachment = { name: "q3.csv", size: 9, text: "a,b\n1,2\n\n" };
    expect(withAttachment("Summarize this", attachment)).toBe(
      "Attached file: q3.csv\n```csv\na,b\n1,2\n```\n\nSummarize this",
    );
    expect(withAttachment("", attachment)).toBe("Attached file: q3.csv\n```csv\na,b\n1,2\n```");
    expect(withAttachment("plain", null)).toBe("plain");
  });

  test("a file containing a code fence cannot close the wrapping fence", () => {
    const sent = withAttachment("", { name: "r.md", size: 1, text: "```js\nx\n```" });
    expect(sent.startsWith("Attached file: r.md\n````markdown\n")).toBe(true);
    expect(sent.endsWith("\n````")).toBe(true);
  });

  test("sizes read in bytes, then KB, then MB (binary, like the 15 MB cap)", () => {
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(2_458)).toBe("2.4 KB");
    expect(formatBytes(49_152)).toBe("48 KB");
    expect(formatBytes(1_047_000)).toBe("1.0 MB");
    expect(formatBytes(Math.round(2.4 * 1024 * 1024))).toBe("2.4 MB");
    expect(formatBytes(15 * 1024 * 1024)).toBe("15 MB");
  });
});
