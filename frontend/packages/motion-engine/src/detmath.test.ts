// E02, WebAssembly half: every reference input gives the native build's exact bits, each within
// 1 ulp of the correctly rounded value. `detmath.rs` records the native outputs' SHA-256.

import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { detmath } from "./index";
import { diskEngine, repoText } from "./testing";

diskEngine();

const bitsOf = (x: number) => {
  const view = new DataView(new ArrayBuffer(8));
  view.setFloat64(0, x, true);
  return view;
};

/** Distance in units in the last place, over the ordered integer line of doubles. */
function ulps(a: number, b: number): bigint {
  const ordered = (x: number) => {
    const v = bitsOf(x).getBigInt64(0, true);
    return v < 0n ? -(2n ** 63n) - v : v;
  };
  const d = ordered(a) - ordered(b);
  return d < 0n ? -d : d;
}

test("E02: 10,000 reference inputs, within 1 ulp and bit-identical to the native build", () => {
  const rows = repoText("backend/crates/agents-motion/tests/detmath-reference.tsv")
    .split("\n")
    .filter(Boolean);
  expect(rows.length).toBe(10_000);
  const hash = createHash("sha256");
  const kinds = new Set<string>();
  const off: string[] = [];
  for (const row of rows) {
    const [kind = "", x = "", want = ""] = row.split("\t");
    kinds.add(kind);
    const got = detmath(kind, Number(x));
    if (ulps(got, Number(want)) > 1n) off.push(`${kind}(${x}) = ${got}, want ${want}`);
    hash.update(new Uint8Array(bitsOf(got).buffer));
  }
  expect(off).toEqual([]);
  expect([...kinds].sort()).toEqual(["cos", "cos_deg", "exp", "sin", "sin_deg"]);
  const native = repoText("backend/crates/agents-motion/tests/detmath-outputs.sha256").trim();
  expect(hash.digest("hex")).toBe(native);
});

test("E02: whole multiples of 90° are exact; an unknown name is refused", () => {
  expect(detmath("sin_deg", 90)).toBe(1);
  expect(detmath("cos_deg", 90)).toBe(0);
  expect(detmath("sin_deg", -180)).toBe(0);
  expect(detmath("cos_deg", 360)).toBe(1);
  expect(() => detmath("tan", 1)).toThrow("unknown_function");
});
