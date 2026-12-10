import { Button } from "@rantai/ui";
import { useState } from "react";
import { PROMPT_VARIABLES, insertVariable } from "./agentDraft";
import { type DefaultPromptState, draftUsesDefault } from "./defaultPrompt";

/**
 * An agent's instructions. Built-in agents start on RantAI's maintained default, shown as a
 * state rather than as text to edit; "Customise" replaces it and "Use RantAI's default" goes back.
 */
export function InstructionsField({
  value,
  onChange,
  defaults,
}: {
  value: string;
  onChange: (value: string) => void;
  defaults?: DefaultPromptState | undefined;
}) {
  const [customising, setCustomising] = useState(false);
  const onDefault = defaults ? draftUsesDefault(defaults, value) : false;

  if (defaults && onDefault && !customising) {
    return (
      <div className="ag-field">
        <span>Instructions</span>
        <div className="ag-default-prompt">
          <p>
            Uses RantAI's default instructions, which improve with updates. Your organization's
            instructions still apply.
          </p>
          <Button size="sm" variant="secondary" onClick={() => setCustomising(true)}>
            Customise
          </Button>
        </div>
      </div>
    );
  }

  return (
    <div className="ag-field">
      <label htmlFor="ag-instructions">Instructions</label>
      <div className="ag-prompt">
        <textarea
          id="ag-instructions"
          rows={9}
          value={value}
          placeholder={
            defaults ? "Write the instructions to use instead of RantAI's default." : undefined
          }
          onChange={(e) => onChange(e.target.value)}
        />
        <div className="ag-prompt__bar">
          <span className="ag-label">Insert</span>
          {PROMPT_VARIABLES.map((v) => (
            <button
              key={v}
              type="button"
              className="ag-var"
              onClick={() => onChange(insertVariable(value, v))}
            >
              {v}
            </button>
          ))}
          {defaults ? (
            <button
              type="button"
              className="ag-prompt__reset"
              onClick={() => {
                setCustomising(false);
                onChange("");
              }}
            >
              Use RantAI's default
            </button>
          ) : null}
        </div>
      </div>
    </div>
  );
}
