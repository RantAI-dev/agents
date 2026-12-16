// Test-only schema-1 films. The Sola fixture is schema 2, so review tests use this twelve-second
// stand-in: three 120-frame shots, a rotating can with a label on it, a slice and an end card.

import type { MotionLayer, MotionScene } from "./scene";

const rect = (
  id: string,
  name: string,
  z: number,
  box: [number, number, number, number],
  keys: MotionLayer["keys"] = {},
  span: [number, number] = [0, 120],
): MotionLayer => ({
  id,
  name,
  type: "shape",
  shape: "rect",
  fill: "#ff5611",
  z,
  inFrame: span[0],
  outFrameExclusive: span[1],
  box,
  keys,
});

/** 1920 × 1080, 30 fps, 360 frames: reveal [0,120), citrus [120,240), end [240,360). */
export function reviewFilm(): MotionScene {
  return {
    schema: 1,
    width: 1920,
    height: 1080,
    fps: 30,
    durationFrames: 360,
    background: "#ffc486",
    seed: 819,
    assets: [],
    scenes: [
      {
        id: "reveal",
        name: "Reveal",
        startFrame: 0,
        durationFrames: 120,
        layers: [
          rect("reveal_can", "Can", 2, [1240, 180, 300, 720], {
            rotation: [
              { frame: 0, value: -14, ease: "linear" },
              { frame: 119, value: 14, ease: "hold" },
            ],
            translateY: [
              { frame: 0, value: 40, ease: "outCubic" },
              { frame: 60, value: 0, ease: "hold" },
            ],
          }),
          rect("reveal_label", "Can label", 3, [1290, 420, 200, 240], {
            rotation: [
              { frame: 0, value: -14, ease: "linear" },
              { frame: 119, value: 14, ease: "hold" },
            ],
          }),
          {
            id: "reveal_headline",
            name: "Headline",
            type: "text",
            z: 1,
            inFrame: 0,
            outFrameExclusive: 120,
            box: [120, 320, 1040, 240],
            text: "Bright by nature.",
            style: { font: "brand-sans", size: 108, weight: 800, fill: "#952311" },
          },
          rect("reveal_hidden", "Ghost", 4, [0, 0, 200, 200], {
            opacity: [{ frame: 0, value: 0, ease: "hold" }],
          }),
        ],
      },
      {
        id: "citrus",
        name: "Citrus",
        startFrame: 120,
        durationFrames: 120,
        layers: [
          {
            id: "citrus_slice",
            name: "Slice",
            type: "shape",
            shape: "ellipse",
            fill: "#e93f19",
            z: 1,
            inFrame: 0,
            outFrameExclusive: 120,
            box: [100, 400, 300, 300],
            keys: {
              translateX: [
                { frame: 0, value: 0, ease: "linear" },
                { frame: 119, value: 1400, ease: "hold" },
              ],
              rotation: [
                { frame: 0, value: 0, ease: "linear" },
                { frame: 119, value: 360, ease: "hold" },
              ],
            },
          },
          rect("citrus_can", "Can", 2, [900, 200, 280, 680], {}, [30, 120]),
        ],
      },
      {
        id: "end",
        name: "End card",
        startFrame: 240,
        durationFrames: 120,
        layers: [rect("end_logo", "Logo", 1, [760, 400, 400, 280])],
      },
    ],
  };
}
