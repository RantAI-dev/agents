import { Icon, cx } from "@rantai/ui";
import { useEffect, useId, useRef, useState } from "react";
import { MODEL_OPTIONS, type ModelOption, withDefaultModes } from "./data";

export interface ModelPickerProps {
  value: string;
  onChange: (id: string) => void;
  options?: readonly ModelOption[];
}

export function ModelPicker({ value, onChange, options: given = MODEL_OPTIONS }: ModelPickerProps) {
  const options = withDefaultModes(given);
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const name = useId();
  const current = options.find((o) => o.id === value) ?? options[0];

  useEffect(() => {
    if (!open) return;
    const onPointer = (event: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) setOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onPointer);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onPointer);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);

  return (
    <div className="picker" ref={rootRef}>
      <button
        type="button"
        className="picker__trigger"
        aria-expanded={open}
        aria-label={`Model: ${current?.label ?? "Auto"}`}
        onClick={() => setOpen((v) => !v)}
      >
        <Icon name="sparkle" size={14} />
        <span>{current?.label ?? "Auto"}</span>
        <Icon name="chevron-down" size={13} className="rai-muted" />
      </button>
      {open ? (
        <fieldset className="picker__pop">
          <legend className="sr-only">Model</legend>
          {options.map((option, i) => (
            <label
              key={option.id}
              className={cx(
                "picker__option",
                option.defaultMode && !options[i + 1]?.defaultMode && "picker__option--group-end",
              )}
            >
              <input
                type="radio"
                className="sr-only"
                name={name}
                value={option.id}
                checked={option.id === value}
                onChange={() => {
                  onChange(option.id);
                  setOpen(false);
                }}
              />
              <span className="picker__option-text">
                <b>{option.label}</b>
                <span>{option.hint}</span>
              </span>
              {option.id === value ? <Icon name="check" size={15} /> : null}
            </label>
          ))}
        </fieldset>
      ) : null}
    </div>
  );
}
