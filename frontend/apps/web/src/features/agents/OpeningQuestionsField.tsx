import { PhraseListField } from "./PhraseListField";

export interface OpeningQuestionsFieldProps {
  questions: readonly string[];
  onChange: (questions: string[]) => void;
}

/** Starter prompts shown on the agent's welcome screen. */
export function OpeningQuestionsField({ questions, onChange }: OpeningQuestionsFieldProps) {
  return (
    <PhraseListField
      label="Opening questions"
      placeholder="Add a question"
      addLabel="New opening question"
      phrases={questions}
      onChange={onChange}
    />
  );
}
