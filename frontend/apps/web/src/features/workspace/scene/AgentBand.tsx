import { useTheme } from "@rantai/ui";
import { useEffect, useRef, useState } from "react";
import { BAYER, type Rgb, STILL_T, field, poseFor, sceneInks, toInk } from "./field";

const CELL = 3;
const FRAME_MS = 120;
const TRANSITION_MS = 1500;
const DISGUISE_MS = 900;

const easeInOut = (k: number) => (k < 0.5 ? 4 * k * k * k : 1 - (-2 * k + 2) ** 3 / 2);

function prefersReducedMotion(): boolean {
  return (
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

/**
 * The pixel mascot-over-skyline band at the top of New chat. Drawn at 1/3 resolution with a
 * 4×4 Bayer dither and scaled up without smoothing; theme changes cross-fade day to night.
 * In incognito the mascot drops on a fedora and shades and the palette turns dusky.
 * Decorative only: hidden from assistive tech and paused when off screen or reduced motion.
 */
export function AgentBand({
  className,
  incognito = false,
}: { className?: string; incognito?: boolean }) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const { theme } = useTheme();
  const night = theme === "dark";
  const target = useRef(night ? 1 : 0);
  const goTo = useRef<((phase: number) => void) | null>(null);
  const spyTarget = useRef(incognito ? 1 : 0);
  const disguiseTo = useRef<((spy: number) => void) | null>(null);
  const [shown, setShown] = useState(false);

  useEffect(() => {
    target.current = night ? 1 : 0;
    goTo.current?.(target.current);
  }, [night]);

  useEffect(() => {
    spyTarget.current = incognito ? 1 : 0;
    disguiseTo.current?.(spyTarget.current);
  }, [incognito]);

  useEffect(() => {
    const canvas = canvasRef.current;
    const ctx = canvas?.getContext("2d");
    if (!canvas || !ctx) return;
    const reduce = prefersReducedMotion();
    const small = document.createElement("canvas");
    const smallCtx = small.getContext("2d");
    if (!smallCtx) return;

    let dpr = 1;
    let w = 0;
    let h = 0;
    let cols = 0;
    let rows = 0;
    let image = smallCtx.createImageData(1, 1);
    let phase = target.current;
    let spy = spyTarget.current;
    let { inks, base } = sceneInks(phase, spy);
    let turn: { from: number; to: number; t0: number } | null = null;
    let dress: { from: number; to: number; t0: number } | null = null;
    let frame = 0;
    let last = 0;
    let visible = true;

    const resize = () => {
      dpr = Math.min(2, window.devicePixelRatio || 1);
      w = canvas.clientWidth;
      h = canvas.clientHeight;
      canvas.width = Math.max(1, Math.round(w * dpr));
      canvas.height = Math.max(1, Math.round(h * dpr));
      cols = Math.max(1, Math.ceil(w / CELL));
      rows = Math.max(1, Math.ceil(h / CELL));
      small.width = cols;
      small.height = rows;
      image = smallCtx.createImageData(cols, rows);
    };

    const draw = (t: number) => {
      const pose = poseFor(t, reduce);
      const aspect = w / Math.max(1, h);
      const px = image.data;
      for (let j = 0; j < rows; j++) {
        const v = (j + 0.5) / rows;
        const fade = v > 0.78 ? Math.max(0, 1 - (v - 0.78) / 0.22) : 1;
        for (let i = 0; i < cols; i++) {
          const [light, region] = field((i + 0.5) / cols, v, aspect, t, phase, i, j, pose, spy);
          const ink =
            (toInk(light, region, false) * (1 - phase) + toInk(light, region, true) * phase) * fade;
          const c: Rgb = ink > (BAYER[(j % 4) * 4 + (i % 4)] ?? 1) ? (inks[region] ?? base) : base;
          const o = (j * cols + i) * 4;
          px[o] = c[0];
          px[o + 1] = c[1];
          px[o + 2] = c[2];
          px[o + 3] = 255;
        }
      }
      smallCtx.putImageData(image, 0, 0);
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.imageSmoothingEnabled = false;
      ctx.drawImage(small, 0, 0, cols * CELL * dpr, rows * CELL * dpr);
    };

    const now = () => (reduce ? STILL_T : STILL_T + performance.now() / 1000);
    const settle = () => {
      if (turn) phase = turn.to;
      if (dress) spy = dress.to;
      turn = null;
      dress = null;
      ({ inks, base } = sceneInks(phase, spy));
      draw(now());
    };

    const loop = (time: number) => {
      frame = requestAnimationFrame(loop);
      if (turn || dress) {
        if (!visible || document.hidden) return settle();
        if (turn) {
          const k = Math.min(1, (time - turn.t0) / TRANSITION_MS);
          phase = turn.from + (turn.to - turn.from) * easeInOut(k);
          if (k >= 1) turn = null;
        }
        if (dress) {
          // Linear on purpose: spy.ts eases the hat drop and the shades itself.
          const k = Math.min(1, (time - dress.t0) / DISGUISE_MS);
          spy = dress.from + (dress.to - dress.from) * k;
          if (k >= 1) dress = null;
        }
        ({ inks, base } = sceneInks(phase, spy));
        draw(STILL_T + time / 1000);
        return;
      }
      if (reduce || !visible || document.hidden || time - last < FRAME_MS) return;
      last = time;
      draw(STILL_T + time / 1000);
    };

    goTo.current = (to: number) => {
      if (to === phase) return;
      turn = { from: phase, to, t0: performance.now() };
      if (reduce || !visible || document.hidden) return settle();
      if (!frame) frame = requestAnimationFrame(loop);
    };
    disguiseTo.current = (to: number) => {
      if (to === spy && !dress) return;
      dress = { from: spy, to, t0: performance.now() };
      if (reduce || !visible || document.hidden) return settle();
      if (!frame) frame = requestAnimationFrame(loop);
    };

    resize();
    draw(now());
    setShown(true);
    if (!reduce) frame = requestAnimationFrame(loop);

    const ro = new ResizeObserver(() => {
      if (canvas.clientWidth === w && canvas.clientHeight === h) return;
      resize();
      draw(now());
    });
    ro.observe(canvas);
    const io = new IntersectionObserver(([entry]) => {
      visible = entry?.isIntersecting ?? true;
    });
    io.observe(canvas);

    return () => {
      goTo.current = null;
      disguiseTo.current = null;
      cancelAnimationFrame(frame);
      ro.disconnect();
      io.disconnect();
    };
  }, []);

  return (
    <div
      aria-hidden="true"
      data-disguise={incognito ? "spy" : undefined}
      className={`agent-band${incognito ? " agent-band--spy" : ""}${className ? ` ${className}` : ""}`}
    >
      <canvas ref={canvasRef} className={`agent-band__canvas${shown ? " is-shown" : ""}`} />
    </div>
  );
}
