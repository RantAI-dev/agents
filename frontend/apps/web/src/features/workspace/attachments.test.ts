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
  test("accepts only the plain-text types the picker offers", () => {
    expect(ATTACH_ACCEPT).toBe(
      ".txt,.md,.json,.csv,.ts,.tsx,.js,.py,.html,.css,.sql,.yaml,.yml,.xml",
    );
    expect(isAcceptedFile("schema.SQL")).toBe(true);
    expect(isAcceptedFile("app.tsx")).toBe(true);
    expect(isAcceptedFile("notes.MD")).toBe(true);
    expect(isAcceptedFile("data.csv")).toBe(true);
    expect(isAcceptedFile("contract.pdf")).toBe(false);
    expect(isAcceptedFile("archive.json.zip")).toBe(false);
  });

  test("reads an accepted file and rejects wrong types or oversize files", async () => {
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

  test("sizes read in bytes, then KB", () => {
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(2_400)).toBe("2.4 KB");
    expect(formatBytes(48_000)).toBe("48 KB");
  });
});
