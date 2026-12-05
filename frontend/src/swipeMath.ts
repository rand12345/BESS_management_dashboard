export type SwipeAxis = "pending" | "horizontal" | "vertical";

/** Decide once at 12px; an ambiguous diagonal belongs to native vertical pan. */
export function lockSwipeAxis(axis: SwipeAxis, dx: number, dy: number): SwipeAxis {
  if (axis !== "pending" || Math.hypot(dx, dy) < 12) return axis;
  return Math.abs(dx) > 1.5 * Math.abs(dy) ? "horizontal" : "vertical";
}

export function swipeStartAllowed(x: number, width: number): boolean {
  return x >= 20 && x <= width - 20;
}

/** Direction, thresholds, no-wrap and feedback share this pure calculation. */
export function swipeResult({ axis, dx, dy, elapsed, index, count, width, reducedMotion = false }: {
  axis: SwipeAxis; dx: number; dy: number; elapsed: number;
  index: number; count: number; width: number; reducedMotion?: boolean;
}) {
  const horizontal = axis === "horizontal" && Math.abs(dx) > 1.5 * Math.abs(dy);
  const candidate = index + (dx < 0 ? 1 : -1);
  const inBounds = index >= 0 && candidate >= 0 && candidate < count;
  const enough = Math.abs(dx) >= 60 || (Math.abs(dx) >= 30 && Math.abs(dx) / Math.max(1, elapsed) >= 0.5);
  return {
    next: horizontal && enough && inBounds ? candidate : index,
    translation: reducedMotion || !horizontal ? 0
      : Math.sign(dx) * Math.min(Math.abs(dx) * (inBounds ? 0.55 : 0.12), width * (inBounds ? 0.3 : 0.06)),
    duration: reducedMotion ? 0 : 200,
  };
}
