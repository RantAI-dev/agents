import { Segmented, type ThemeMode, cx, tokens, useTheme } from "@rantai/ui";
import { useId, useState } from "react";
import { Row, Section } from "../Row";

const THEMES: ReadonlyArray<{ id: ThemeMode; label: string }> = [
  { id: "dark", label: "Dark" },
  { id: "light", label: "Light" },
];

type Width = "narrow" | "standard" | "wide";
const WIDTHS = [
  { value: "narrow", label: "Narrow" },
  { value: "standard", label: "Standard" },
  { value: "wide", label: "Wide" },
] as const;

export function AppearancePane() {
  const { theme, setTheme } = useTheme();
  const name = useId();
  const [width, setWidth] = useState<Width>("standard");
  return (
    <>
      <Section title="Theme">
        <fieldset className="theme-grid">
          <legend className="sr-only">Theme</legend>
          {THEMES.map((t) => {
            const palette = tokens.color[t.id];
            const on = theme === t.id;
            return (
              <label key={t.id} className={cx("theme-card", on && "is-on")}>
                <input
                  type="radio"
                  className="sr-only"
                  name={name}
                  value={t.id}
                  checked={on}
                  onChange={() => setTheme(t.id)}
                />
                <span
                  className="theme-card__swatch"
                  style={{ background: palette.bgBase }}
                  aria-hidden="true"
                >
                  <span style={{ background: palette.bgSurface }} />
                  <span style={{ background: palette.accent }} />
                </span>
                <span>{t.label}</span>
              </label>
            );
          })}
        </fieldset>
      </Section>
      <Section>
        <Row label="Chat width" description="How wide chats and answers can grow.">
          <Segmented label="Chat width" options={WIDTHS} value={width} onChange={setWidth} />
        </Row>
      </Section>
    </>
  );
}
