import type {
  CustomRecognizer,
  DenyTopic,
  PiiAction,
  RecognizerValidator,
} from "@rantai/api-client";
import { Button, Icon, Modal, SelectMenu } from "@rantai/ui";
import { type FormEvent, useEffect, useRef, useState } from "react";
import { ACTION_OPTIONS, blankRecognizer, entityFrom, fromPresidio, linesOf } from "../aiPolicy";

/** A pattern row with a stable key, so removing one row never re-labels the others' inputs. */
interface PatternRow {
  key: number;
  regex: string;
  score: number;
}

const VALIDATORS: { value: RecognizerValidator; label: string; hint?: string }[] = [
  { value: "none", label: "None" },
  { value: "luhn", label: "Luhn", hint: "Card-style check digit" },
  { value: "nik", label: "NIK", hint: "Indonesian population ID" },
  { value: "npwp", label: "NPWP", hint: "Indonesian tax ID" },
  { value: "iban", label: "IBAN", hint: "mod-97" },
  { value: "mod11", label: "mod-11", hint: "Weighted check digit" },
];

/** Add or edit one recognizer: patterns with scores, context words, validator, terms, actions. */
export function RecognizerModal({
  open,
  initial,
  taken,
  onClose,
  onSave,
}: {
  open: boolean;
  initial: CustomRecognizer | undefined;
  /** Entity labels other recognizers already use. */
  taken: readonly string[];
  onClose: () => void;
  onSave: (recognizer: CustomRecognizer) => void;
}) {
  const [draft, setDraft] = useState<CustomRecognizer>(initial ?? blankRecognizer());
  const [entityTouched, setEntityTouched] = useState(Boolean(initial));
  const [context, setContext] = useState("");
  const [terms, setTerms] = useState("");
  const [error, setError] = useState<string | null>(null);
  const nextKey = useRef(0);
  const row = (regex: string, score: number): PatternRow => ({
    key: nextKey.current++,
    regex,
    score,
  });
  const [rows, setRows] = useState<PatternRow[]>([]);

  useEffect(() => {
    if (!open) return;
    const start = initial ?? blankRecognizer();
    setDraft(start);
    setRows(
      start.patterns.map((p) => ({ key: nextKey.current++, regex: p.regex, score: p.score })),
    );
    setEntityTouched(Boolean(initial));
    setContext(start.context.join(", "));
    setTerms(start.denyList.join("\n"));
    setError(null);
  }, [open, initial]);

  const entity = entityTouched ? draft.entity : entityFrom(draft.name);
  const set = (change: Partial<CustomRecognizer>) => setDraft((d) => ({ ...d, ...change }));
  const setPattern = (key: number, change: Partial<Omit<PatternRow, "key">>) =>
    setRows((cur) => cur.map((r) => (r.key === key ? { ...r, ...change } : r)));

  const submit = (e: FormEvent) => {
    e.preventDefault();
    const patterns = rows
      .filter((r) => r.regex.trim())
      .map((r) => ({ regex: r.regex, score: r.score }));
    const denyList = linesOf(terms);
    if (!draft.name.trim()) return setError("Give the recognizer a name.");
    if (patterns.length === 0 && denyList.length === 0) {
      return setError("Add a pattern or at least one term to match.");
    }
    if (taken.includes(entity)) return setError(`Another recognizer already uses [${entity}].`);
    for (const p of patterns) {
      try {
        // A quick browser-side check; the server compiles every pattern again with its own engine.
        new RegExp(p.regex, "u");
      } catch {
        return setError(`This pattern doesn't compile: ${p.regex}`);
      }
    }
    onSave({
      ...draft,
      name: draft.name.trim(),
      entity,
      patterns,
      denyList,
      context: context
        .split(",")
        .map((w) => w.trim())
        .filter(Boolean),
    });
  };

  return (
    <Modal
      open={open}
      onClose={onClose}
      title={initial ? "Edit recognizer" : "Add recognizer"}
      size="lg"
    >
      <form className="adm-form" aria-label="Recognizer" onSubmit={submit}>
        <div className="adm-form__grid">
          <label className="field">
            <span className="field__label">Name</span>
            <input
              className="field__input"
              placeholder="Employee number"
              value={draft.name}
              onChange={(e) => set({ name: e.target.value })}
            />
          </label>
          <label className="field">
            <span className="field__label">Shown as</span>
            <input
              className="field__input rai-mono"
              placeholder="EMPLOYEE_NUMBER"
              value={entity}
              onChange={(e) => {
                setEntityTouched(true);
                set({ entity: e.target.value.toUpperCase() });
              }}
            />
          </label>
        </div>

        <fieldset className="aip-patterns">
          <legend className="field__label">Patterns</legend>
          {rows.map((p, i) => (
            <div key={p.key} className="aip-pattern">
              <input
                className="field__input rai-mono"
                aria-label={`Pattern ${i + 1}`}
                placeholder={String.raw`\bEMP-\d{6}\b`}
                value={p.regex}
                onChange={(e) => setPattern(p.key, { regex: e.target.value })}
              />
              <input
                className="field__input rai-mono aip-score"
                aria-label={`Pattern ${i + 1} score`}
                type="number"
                min={0}
                max={1}
                step={0.05}
                value={p.score}
                onChange={(e) => setPattern(p.key, { score: Number(e.target.value) })}
              />
              <Button
                size="sm"
                variant="ghost"
                iconOnly
                aria-label={`Remove pattern ${i + 1}`}
                icon={<Icon name="x" size={14} />}
                onClick={() => setRows((cur) => cur.filter((r) => r.key !== p.key))}
              />
            </div>
          ))}
          <Button
            size="sm"
            variant="ghost"
            icon={<Icon name="plus" size={14} />}
            onClick={() => setRows((cur) => [...cur, row("", 0.6)])}
          >
            Add pattern
          </Button>
        </fieldset>

        <div className="adm-form__grid">
          <label className="field">
            <span className="field__label">Context words</span>
            <input
              className="field__input"
              placeholder="NIP, karyawan"
              value={context}
              onChange={(e) => setContext(e.target.value)}
            />
            <span className="field__hint">Raise the score when they appear near a match.</span>
          </label>
          <div className="field">
            <span className="field__label">Check</span>
            <SelectMenu<RecognizerValidator>
              ariaLabel="Check"
              value={draft.validator}
              options={VALIDATORS}
              onChange={(validator) => set({ validator })}
            />
          </div>
          <label className="field adm-form__full">
            <span className="field__label">Always match these terms</span>
            <textarea
              className="field__input"
              rows={3}
              placeholder={"One per line, e.g. a project codename"}
              value={terms}
              onChange={(e) => setTerms(e.target.value)}
            />
          </label>
          <div className="field">
            <span className="field__label">In prompts</span>
            <SelectMenu<PiiAction>
              ariaLabel="In prompts"
              value={draft.input}
              options={ACTION_OPTIONS}
              onChange={(input) => set({ input })}
            />
          </div>
          <div className="field">
            <span className="field__label">In answers</span>
            <SelectMenu<PiiAction>
              ariaLabel="In answers"
              value={draft.output}
              options={ACTION_OPTIONS}
              onChange={(output) => set({ output })}
            />
          </div>
        </div>

        {error ? (
          <p className="adm-alert" role="alert">
            {error}
          </p>
        ) : null}
        <div className="adm-form__actions">
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant="primary">
            {initial ? "Save recognizer" : "Add recognizer"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}

/** Paste or upload Presidio ad-hoc recognizer JSON. */
export function PresidioImportModal({
  open,
  onClose,
  onImport,
}: {
  open: boolean;
  onClose: () => void;
  onImport: (recognizers: CustomRecognizer[]) => void;
}) {
  const [text, setText] = useState("");
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    if (open) {
      setText("");
      setError(null);
    }
  }, [open]);

  const submit = (e: FormEvent) => {
    e.preventDefault();
    const parsed = fromPresidio(text);
    if (!parsed.ok) return setError(parsed.message);
    onImport(parsed.recognizers);
  };

  return (
    <Modal open={open} onClose={onClose} title="Import from Presidio" size="lg">
      <form className="adm-form" aria-label="Import recognizers" onSubmit={submit}>
        <p className="adm-modal-lede">
          Paste ad-hoc recognizer JSON, or choose a file. Imported recognizers mask in prompts and
          answers; change that after import.
        </p>
        <input
          className="aip-file"
          type="file"
          accept="application/json,.json"
          aria-label="Recognizer file"
          onChange={(e) => void e.target.files?.[0]?.text().then(setText)}
        />
        <textarea
          className="field__input rai-mono aip-json"
          aria-label="Recognizer JSON"
          rows={10}
          placeholder={
            '[{ "name": "Employee number", "supported_entity": "EMPLOYEE_NUMBER", "patterns": [{ "regex": "EMP-\\\\d{6}", "score": 0.6 }] }]'
          }
          value={text}
          onChange={(e) => setText(e.target.value)}
        />
        {error ? (
          <p className="adm-alert" role="alert">
            {error}
          </p>
        ) : null}
        <div className="adm-form__actions">
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant="primary" disabled={!text.trim()}>
            Import
          </Button>
        </div>
      </form>
    </Modal>
  );
}

/** Add or edit a topic the organization doesn't want agents to discuss. */
export function TopicModal({
  open,
  initial,
  onClose,
  onSave,
}: {
  open: boolean;
  initial: DenyTopic | undefined;
  onClose: () => void;
  onSave: (description: string, examples: string[]) => void;
}) {
  const [description, setDescription] = useState("");
  const [examples, setExamples] = useState("");
  useEffect(() => {
    if (!open) return;
    setDescription(initial?.description ?? "");
    setExamples(initial?.examples.join("\n") ?? "");
  }, [open, initial]);

  return (
    <Modal open={open} onClose={onClose} title={initial ? "Edit topic" : "Add topic"}>
      <form
        className="adm-form"
        aria-label="Blocked topic"
        onSubmit={(e) => {
          e.preventDefault();
          if (description.trim()) onSave(description.trim(), linesOf(examples).slice(0, 8));
        }}
      >
        <label className="field">
          <span className="field__label">Topic</span>
          <textarea
            className="field__input"
            rows={2}
            placeholder="Our pricing negotiations with specific clients"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
          />
        </label>
        <label className="field">
          <span className="field__label">Example prompts</span>
          <textarea
            className="field__input"
            rows={4}
            placeholder={
              "Berapa diskon yang kita kasih ke klien X?\nWhat discount did we give client X?"
            }
            value={examples}
            onChange={(e) => setExamples(e.target.value)}
          />
          <span className="field__hint">
            One per line, up to 8. Examples in both languages help most.
          </span>
        </label>
        <div className="adm-form__actions">
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant="primary" disabled={!description.trim()}>
            {initial ? "Save topic" : "Add topic"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
