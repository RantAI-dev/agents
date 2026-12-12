import { Button, Icon } from "@rantai/ui";
import { useId, useState } from "react";

export interface PhraseListFieldProps {
  /** Left out where the heading above already says it. */
  label?: string;
  /** One line under the label explaining what the phrases are for. */
  hint?: string;
  placeholder: string;
  /** Accessible name of the add input, e.g. "New opening question". */
  addLabel: string;
  phrases: readonly string[];
  onChange: (phrases: string[]) => void;
  /** Cap on how many phrases can be added. */
  max?: number;
}

/** A short list of phrases with remove buttons and an add row; Enter adds, duplicates are ignored. */
export function PhraseListField({
  label,
  hint,
  placeholder,
  addLabel,
  phrases,
  onChange,
  max,
}: PhraseListFieldProps) {
  const [phrase, setPhrase] = useState("");
  const hintId = useId();
  const full = max !== undefined && phrases.length >= max;
  const add = () => {
    const p = phrase.trim();
    if (!p || phrases.includes(p) || full) return;
    onChange([...phrases, p]);
    setPhrase("");
  };
  return (
    <div className="ag-field">
      {label ? <span>{label}</span> : null}
      {hint ? (
        <span id={hintId} className="ag-hint">
          {hint}
        </span>
      ) : null}
      <ul className="ag-list">
        {phrases.map((p) => (
          <li key={p} className="ag-list__row">
            <span className="ag-list__text">{p}</span>
            <Button
              variant="ghost"
              size="sm"
              iconOnly
              aria-label={`Remove ${p}`}
              icon={<Icon name="x" size={14} />}
              onClick={() => onChange(phrases.filter((x) => x !== p))}
            />
          </li>
        ))}
      </ul>
      {full ? null : (
        <div className="ag-inline">
          <input
            value={phrase}
            placeholder={placeholder}
            aria-label={addLabel}
            aria-describedby={hint ? hintId : undefined}
            onChange={(e) => setPhrase(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                add();
              }
            }}
          />
          <Button size="sm" icon={<Icon name="plus" size={14} />} onClick={add}>
            Add
          </Button>
        </div>
      )}
    </div>
  );
}
