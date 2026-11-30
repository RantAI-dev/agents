import { useEffect, useRef, useState } from "react";

interface PixelStar {
  id: number;
  left: number;
  top: number;
  size: number;
  delay: number;
}

/** Deterministic integer-hashed pixel starfield (no hydration or test drift). */
export const PIXEL_STARS: readonly PixelStar[] = Array.from({ length: 44 }, (_, i) => {
  const hash = (salt: number) => {
    let x = Math.imul(i + 1, 374761393) ^ Math.imul(salt, 668265263);
    x = Math.imul(x ^ (x >>> 13), 1274126177);
    return ((x ^ (x >>> 16)) >>> 0) / 4294967296;
  };
  return {
    id: i,
    left: Math.round(hash(1) * 960) / 10 + 2,
    top: Math.round(hash(2) * 520) / 10 + 2,
    size: hash(3) > 0.84 ? 4 : hash(3) > 0.45 ? 3 : 2,
    delay: Math.round(hash(4) * 32) / 10,
  };
});

/** Crisp 24×20 pixel-art RantAI Agent mascot echoing BrandMark's twin-eye chassis + sky fin. */
export function PixelMascot({
  size = 240,
  trackPointer = false,
  className,
}: {
  size?: number;
  trackPointer?: boolean;
  className?: string;
}) {
  const hostRef = useRef<SVGSVGElement | null>(null);
  const [gaze, setGaze] = useState<{ x: number; y: number }>({ x: 0, y: 0 });

  useEffect(() => {
    if (!trackPointer || typeof window === "undefined") return;
    if (window.matchMedia?.("(prefers-reduced-motion: reduce)").matches) return;
    const onMove = (event: PointerEvent) => {
      const rect = hostRef.current?.getBoundingClientRect();
      if (!rect) return;
      const cx = rect.left + rect.width / 2;
      const cy = rect.top + rect.height / 2;
      const dx = event.clientX - cx;
      const dy = event.clientY - cy;
      const nx = Math.abs(dx) < 40 ? 0 : dx > 0 ? 1 : -1;
      const ny = Math.abs(dy) < 40 ? 0 : dy > 0 ? 1 : -1;
      setGaze((prev) => (prev.x === nx && prev.y === ny ? prev : { x: nx, y: ny }));
    };
    window.addEventListener("pointermove", onMove, { passive: true });
    return () => window.removeEventListener("pointermove", onMove);
  }, [trackPointer]);

  const height = Math.round((size * 20) / 24);

  return (
    <svg
      ref={hostRef}
      width={size}
      height={height}
      viewBox="0 0 24 20"
      fill="none"
      shapeRendering="crispEdges"
      aria-hidden="true"
      focusable="false"
      className={className}
    >
      {/* Antenna / crown spark */}
      <rect x="17" y="1" width="2" height="2" fill="var(--rai-brand-sky)" />
      <rect x="15" y="2" width="1" height="1" fill="var(--rai-brand-sky)" opacity="0.6" />

      {/* Outer chassis frame */}
      <path d="M5 3h11v1h2v1h1v9h-1v1h-2v1H5v-1H3v-1H2V5h1V4h2V3z" fill="var(--lp-mascot-shell)" />
      {/* Inner chassis bevel highlight */}
      <path d="M5 4h11v1H5V4zM3 5h2v1H3V5z" fill="var(--lp-mascot-highlight)" opacity="0.28" />
      {/* Visor bay */}
      <path d="M4 6h13v7H4V6z" fill="var(--lp-mascot-visor)" />
      {/* Subtle scanline pixels inside visor */}
      <rect x="4" y="6" width="13" height="1" fill="var(--rai-brand-sky)" opacity="0.14" />
      <rect x="4" y="12" width="13" height="1" fill="var(--rai-brand-sky)" opacity="0.1" />

      {/* Left & right pixel eyes with quantized pointer gaze */}
      <rect
        x={6 + gaze.x * 0.5}
        y={8 + gaze.y * 0.5}
        width="3"
        height="3"
        fill="var(--lp-mascot-eye)"
      />
      <rect
        x={12 + gaze.x * 0.5}
        y={8 + gaze.y * 0.5}
        width="3"
        height="3"
        fill="var(--lp-mascot-eye)"
      />
      {/* Crisp glint pixel inside each eye */}
      <rect
        x={6 + gaze.x * 0.5}
        y={8 + gaze.y * 0.5}
        width="1"
        height="1"
        fill="var(--rai-brand-sky)"
      />
      <rect
        x={12 + gaze.x * 0.5}
        y={8 + gaze.y * 0.5}
        width="1"
        height="1"
        fill="var(--rai-brand-sky)"
      />

      {/* Signature RantAI brand-sky tail & side fin */}
      <path d="M19 6h2v2h1v4h-1v2h-2v2h-3v2h-5v-1h4v-1h3v-2h1V6z" fill="var(--rai-brand-sky)" />
      <rect x="20" y="8" width="1" height="4" fill="#ffffff" opacity="0.35" />

      {/* Bottom base foot */}
      <rect x="5" y="16" width="5" height="2" fill="var(--lp-mascot-shell)" />
      <rect x="11" y="16" width="6" height="2" fill="var(--rai-brand-sky)" />
    </svg>
  );
}

/** Stepped pixel wave horizon divider echoing Lakehouse's waterline in crisp 8-bit form. */
export function PixelHorizonWaves({ className }: { className?: string }) {
  return (
    <svg
      viewBox="0 0 120 12"
      preserveAspectRatio="none"
      shapeRendering="crispEdges"
      aria-hidden="true"
      focusable="false"
      className={className}
    >
      <path
        d="M0 6h6V5h8V4h10v1h8v1h10V5h12V4h10v1h8v1h12V5h10V4h10v1h8v1h8v6H0V6z"
        fill="var(--rai-brand-sky)"
        opacity="0.16"
      />
      <path
        d="M0 8h10V7h12V6h14v1h10v1h14V7h12V6h14v1h12v1h14V7h8v5H0V8z"
        fill="var(--rai-brand-sky)"
        opacity="0.28"
      />
      <rect x="18" y="4" width="4" height="1" fill="var(--rai-brand-sky)" opacity="0.7" />
      <rect x="56" y="4" width="6" height="1" fill="var(--rai-brand-sky)" opacity="0.85" />
      <rect x="92" y="4" width="4" height="1" fill="var(--rai-brand-sky)" opacity="0.7" />
    </svg>
  );
}

/** Pixelated grid backdrop used in both the Landing Hero and the Login Showcase panel. */
export function PixelStarfield({ compact = false }: { compact?: boolean }) {
  const stars = compact ? PIXEL_STARS.slice(0, 22) : PIXEL_STARS;
  return (
    <div className="lp-stars" aria-hidden="true">
      {stars.map((s) => (
        <span
          key={s.id}
          className="lp-star"
          style={{
            left: `${s.left}%`,
            top: `${s.top}%`,
            width: `${s.size}px`,
            height: `${s.size}px`,
            animationDelay: `${s.delay}s`,
          }}
        />
      ))}
    </div>
  );
}
