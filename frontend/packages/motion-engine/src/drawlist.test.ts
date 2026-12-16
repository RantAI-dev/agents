import { describe, expect, test } from "bun:test";
import { DrawListError, type DrawNode, decodeDrawList } from "./drawlist";
import { loadSola } from "./sola";
import { diskEngine } from "./testing";

const film = loadSola(diskEngine().fonts);

function kinds(nodes: DrawNode[], out = new Set<string>()): Set<string> {
  for (const n of nodes) {
    out.add(n.type);
    if (n.type === "group") kinds(n.children, out);
    if (n.type === "transition") {
      kinds(n.outgoing.nodes, out);
      kinds(n.incoming.nodes, out);
    }
  }
  return out;
}

describe("the draw-list decoder", () => {
  test("reads every Sola frame to the end, including both kinds of transition", () => {
    const seen = new Set<string>();
    for (let frame = 0; frame < 360; frame++) {
      const list = decodeDrawList(film.drawList(frame));
      expect(list.rootTransform).toHaveLength(6);
      kinds(list.nodes, seen);
    }
    expect(seen.has("transition")).toBe(true);
    expect(seen.has("glyphs")).toBe(true);
    expect(seen.has("fill")).toBe(true);
  });

  test("a wipe carries its reveal rectangle and both shots", () => {
    const list = decodeDrawList(film.drawList(125));
    const [t] = list.nodes;
    if (t?.type !== "transition") throw new Error("frame 125 is inside the wipe");
    expect(t.kind).toBe("wipe");
    expect(t.reveal).not.toBeNull();
    expect(t.outgoing.nodes.length).toBeGreaterThan(0);
    expect(t.incoming.nodes.length).toBeGreaterThan(0);
  });

  test("a damaged buffer fails whole instead of drawing part of a frame", () => {
    const bytes = film.drawList(72);
    expect(() => decodeDrawList(bytes.subarray(0, bytes.length - 3))).toThrow(DrawListError);
    expect(() => decodeDrawList(new Uint8Array([0x4d, 0x44, 0x4c, 2, 0]))).toThrow("version");
    const extra = new Uint8Array(bytes.length + 1);
    extra.set(bytes);
    expect(() => decodeDrawList(extra)).toThrow("trailing");
    const huge = bytes.slice();
    // The root list's node count sits right after the 6 matrix doubles.
    new DataView(huge.buffer).setUint32(5 + 48, 0xffffffff, true);
    expect(() => decodeDrawList(huge)).toThrow(DrawListError);
  });
});
