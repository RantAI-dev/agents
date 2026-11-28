import { cx } from "@rantai/ui";
import { type HealthState, editionLabel } from "../../lib/api";

export function healthSummary(state: HealthState): {
  tone: "ok" | "down" | "pending";
  text: string;
} {
  if (state.kind === "loading") return { tone: "pending", text: "Connecting…" };
  if (state.kind === "offline") return { tone: "down", text: "Can't reach the server" };
  const { health } = state;
  const ok = health.status === "ok";
  return {
    tone: ok ? "ok" : "down",
    text: `${ok ? "Online" : "Degraded"} · ${editionLabel(health.edition)} · v${health.version}`,
  };
}

export function HealthIndicator({ state }: { state: HealthState }) {
  const { tone, text } = healthSummary(state);
  return (
    <output className={cx("health", `health--${tone}`)} aria-live="polite">
      <span className="health__dot" aria-hidden="true" />
      {text}
    </output>
  );
}
