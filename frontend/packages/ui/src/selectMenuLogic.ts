export interface Rect {
  top: number;
  left: number;
  right: number;
  bottom: number;
  width: number;
}

export interface MenuPlacement {
  top: number;
  left: number;
  side: "below" | "above";
}

const GAP = 6;
const EDGE = 8;

/**
 * Places a menu under its trigger, flipping above when the viewport has no room below,
 * and clamps it horizontally so it never spills off-screen.
 */
export function placeMenu(
  trigger: Rect,
  menu: { width: number; height: number },
  viewport: { width: number; height: number },
  align: "start" | "end" = "start",
): MenuPlacement {
  const roomBelow = viewport.height - trigger.bottom - GAP - EDGE;
  const roomAbove = trigger.top - GAP - EDGE;
  const side = menu.height > roomBelow && roomAbove > roomBelow ? "above" : "below";
  const top = side === "below" ? trigger.bottom + GAP : trigger.top - GAP - menu.height;
  const wanted = align === "end" ? trigger.right - menu.width : trigger.left;
  const maxLeft = Math.max(EDGE, viewport.width - menu.width - EDGE);
  const left = Math.min(Math.max(wanted, EDGE), maxLeft);
  return { top: Math.max(EDGE, top), left, side };
}

/** Next active index for a keyboard key, or null when the key does not move the cursor. */
export function moveActive(key: string, current: number, count: number): number | null {
  if (count === 0) return null;
  switch (key) {
    case "ArrowDown":
      return current < 0 ? 0 : (current + 1) % count;
    case "ArrowUp":
      return current < 0 ? count - 1 : (current - 1 + count) % count;
    case "Home":
    case "PageUp":
      return 0;
    case "End":
    case "PageDown":
      return count - 1;
    default:
      return null;
  }
}

/** Type-ahead: the next option after `from` whose label starts with `char`, wrapping around. */
export function typeahead(labels: readonly string[], char: string, from: number): number | null {
  if (char.length !== 1 || char === " ") return null;
  const needle = char.toLowerCase();
  for (let step = 1; step <= labels.length; step++) {
    const i = (from + step) % labels.length;
    if (labels[i]?.toLowerCase().startsWith(needle)) return i;
  }
  return null;
}
