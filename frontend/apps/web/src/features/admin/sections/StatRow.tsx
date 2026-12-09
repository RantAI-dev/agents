import { cx } from "@rantai/ui";

export interface Stat {
  label: string;
  value: string;
  /** Short context in words, e.g. "Carries over"; never filler. */
  sub?: string;
}

/** Inline figures split by hairlines; lives inside a card, never as cards of its own. */
export function StatRow({ stats, label }: { stats: readonly Stat[]; label: string }) {
  return (
    <dl className={cx("adm-stats", `adm-stats--${Math.min(stats.length, 4)}`)} aria-label={label}>
      {stats.map((s) => (
        <div key={s.label} className="adm-stat">
          <dt className="adm-stat__label">{s.label}</dt>
          <dd className="adm-stat__value">{s.value}</dd>
          {s.sub ? <dd className="adm-stat__sub">{s.sub}</dd> : null}
        </div>
      ))}
    </dl>
  );
}
