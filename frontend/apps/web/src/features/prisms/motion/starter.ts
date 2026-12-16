// The blank Motion Prism and the brief the Motion template sends to the chat.

import { MOTION_FORMATS, MOTION_FPS, type MotionFormat, type MotionScene } from "./scene";

/** A three-second title card: valid schema 1, so a blank Prism opens straight into the player. */
export function starterScene(title: string, format: MotionFormat = "16:9"): MotionScene {
  const size = MOTION_FORMATS.find((f) => f.id === format) ?? MOTION_FORMATS[0];
  const { width, height } = size;
  const margin = Math.round(Math.min(width, height) * 0.1);
  const frames = 3 * MOTION_FPS;
  return {
    schema: 1,
    width,
    height,
    fps: MOTION_FPS,
    durationFrames: frames,
    background: "#f4f1ea",
    seed: 1,
    assets: [],
    scenes: [
      {
        id: "title",
        name: "Title",
        startFrame: 0,
        durationFrames: frames,
        layers: [
          {
            id: "rule",
            type: "shape",
            name: "Rule",
            z: 0,
            inFrame: 0,
            outFrameExclusive: frames,
            box: [margin, Math.round(height / 2) + 40, 160, 10],
            shape: "rect",
            fill: "#1f6feb",
            keys: {
              scaleX: [
                { frame: 6, value: 0.01, ease: "outCubic" },
                { frame: 30, value: 1, ease: "hold" },
              ],
            },
          },
          {
            id: "headline",
            type: "text",
            name: "Headline",
            z: 1,
            inFrame: 0,
            outFrameExclusive: frames,
            box: [margin, Math.round(height / 2) - 140, width - margin * 2, 160],
            text: title,
            style: { font: "brand-sans", size: 96, weight: 700, fill: "#16181b" },
            keys: {
              translateY: [
                { frame: 0, value: 36, ease: "outCubic" },
                { frame: 24, value: 0, ease: "hold" },
              ],
              opacity: [
                { frame: 0, value: 0, ease: "linear" },
                { frame: 18, value: 1, ease: "hold" },
              ],
            },
          },
        ],
      },
    ],
  };
}

export const MOTION_DURATIONS = [6, 10, 15, 30] as const;

export interface MotionChoice {
  format: MotionFormat;
  seconds: number;
}

export const MOTION_DEFAULTS: MotionChoice = { format: "16:9", seconds: 10 };

/** The template's choices become plain words in the brief; the agent still asks what is missing. */
export function motionBrief(brief: string, { format, seconds }: MotionChoice): string {
  const size = MOTION_FORMATS.find((f) => f.id === format) ?? MOTION_FORMATS[0];
  return `${brief.trim()}\n\nFormat: ${size.id} (${size.width}×${size.height}), ${seconds} seconds.`;
}
