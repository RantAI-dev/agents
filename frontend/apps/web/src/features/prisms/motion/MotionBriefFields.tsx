import { Segmented } from "@rantai/ui";
import "./motionPlayer.css";
import { MOTION_FORMATS, type MotionFormat } from "./scene";
import { MOTION_DURATIONS, type MotionChoice } from "./starter";

const FORMAT_OPTIONS = MOTION_FORMATS.map((f) => ({ value: f.id, label: f.label }));
const LENGTH_OPTIONS = MOTION_DURATIONS.map((s) => ({ value: String(s), label: `${s}s` }));

/** Output format and length for the Motion template; the brief carries everything else. */
export function MotionBriefFields({
  value,
  onChange,
}: {
  value: MotionChoice;
  onChange: (next: MotionChoice) => void;
}) {
  return (
    <div className="mb-fields">
      <div className="mb-field">
        <span className="mb-field__label" aria-hidden="true">
          Format
        </span>
        <Segmented<MotionFormat>
          label="Format"
          options={FORMAT_OPTIONS}
          value={value.format}
          onChange={(format) => onChange({ ...value, format })}
        />
      </div>
      <div className="mb-field">
        <span className="mb-field__label" aria-hidden="true">
          Length
        </span>
        <Segmented
          label="Length"
          options={LENGTH_OPTIONS}
          value={String(value.seconds)}
          onChange={(s) => onChange({ ...value, seconds: Number(s) })}
        />
      </div>
    </div>
  );
}
