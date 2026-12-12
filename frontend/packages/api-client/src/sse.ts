// Incremental `text/event-stream` parser over a Fetch `ReadableStream` (no EventSource), so the
// same code runs in browsers, Bun, and React Native.

export interface SseFrame {
  /** The `id:` field of this frame, or null when the frame carried none (e.g. `done`). */
  id: string | null;
  event: string;
  data: string;
}

/** Feeds arbitrary text chunks and yields complete frames; handles CRLF/CR/LF and split lines. */
export class SseParser {
  private buffer = "";
  private id: string | null = null;
  private event = "";
  private data: string[] = [];
  private sawField = false;

  push(chunk: string): SseFrame[] {
    this.buffer += chunk;
    const frames: SseFrame[] = [];
    for (;;) {
      const match = /\r\n|\r|\n/.exec(this.buffer);
      if (!match) break;
      // A lone trailing CR may be the first half of CRLF split across chunks.
      if (match[0] === "\r" && match.index === this.buffer.length - 1) break;
      const line = this.buffer.slice(0, match.index);
      this.buffer = this.buffer.slice(match.index + match[0].length);
      const frame = this.line(line);
      if (frame) frames.push(frame);
    }
    return frames;
  }

  /**
   * The stream ended. A frame without its closing blank line was cut off, so it is dropped: half a
   * frame would count as received, and a resume would then skip the rest of it.
   */
  end(): SseFrame[] {
    const closing = this.buffer === "\r" ? this.line("") : null;
    this.buffer = "";
    this.id = null;
    this.event = "";
    this.data = [];
    this.sawField = false;
    return closing ? [closing] : [];
  }

  private line(line: string): SseFrame | null {
    if (line === "") return this.dispatch();
    if (line.startsWith(":")) return null;
    const colon = line.indexOf(":");
    const field = colon < 0 ? line : line.slice(0, colon);
    let value = colon < 0 ? "" : line.slice(colon + 1);
    if (value.startsWith(" ")) value = value.slice(1);
    switch (field) {
      case "id":
        if (!value.includes("\0")) this.id = value;
        this.sawField = true;
        break;
      case "event":
        this.event = value;
        this.sawField = true;
        break;
      case "data":
        this.data.push(value);
        this.sawField = true;
        break;
      default:
        break;
    }
    return null;
  }

  private dispatch(): SseFrame | null {
    if (!this.sawField) return null;
    const frame: SseFrame = {
      id: this.id,
      event: this.event || "message",
      data: this.data.join("\n"),
    };
    this.id = null;
    this.event = "";
    this.data = [];
    this.sawField = false;
    return frame;
  }
}

/** Reads a response body to the end, invoking `onFrame` for every complete frame. */
export async function readSseStream(
  body: ReadableStream<Uint8Array>,
  onFrame: (frame: SseFrame) => void,
): Promise<void> {
  const reader = body.getReader();
  const decoder = new TextDecoder();
  const parser = new SseParser();
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      for (const frame of parser.push(decoder.decode(value, { stream: true }))) onFrame(frame);
    }
    for (const frame of parser.push(decoder.decode())) onFrame(frame);
    for (const frame of parser.end()) onFrame(frame);
  } finally {
    reader.releaseLock();
  }
}
