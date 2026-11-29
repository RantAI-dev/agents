import { Button, Icon } from "@rantai/ui";
import { useState } from "react";

export interface OpeningQuestionsFieldProps {
  questions: readonly string[];
  onChange: (questions: string[]) => void;
}

/** Starter prompts shown on the agent's welcome screen: a removable list plus an add row. */
export function OpeningQuestionsField({ questions, onChange }: OpeningQuestionsFieldProps) {
  const [question, setQuestion] = useState("");
  const add = () => {
    const q = question.trim();
    if (!q || questions.includes(q)) return;
    onChange([...questions, q]);
    setQuestion("");
  };
  return (
    <div className="ag-field">
      <span>Opening questions</span>
      <ul className="ag-list">
        {questions.map((q) => (
          <li key={q} className="ag-list__row">
            <span className="ag-list__text">{q}</span>
            <Button
              variant="ghost"
              size="sm"
              iconOnly
              aria-label={`Remove ${q}`}
              icon={<Icon name="x" size={14} />}
              onClick={() => onChange(questions.filter((x) => x !== q))}
            />
          </li>
        ))}
      </ul>
      <div className="ag-inline">
        <input
          value={question}
          placeholder="Add a question"
          aria-label="New opening question"
          onChange={(e) => setQuestion(e.target.value)}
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
    </div>
  );
}
