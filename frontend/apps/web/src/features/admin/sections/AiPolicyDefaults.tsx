import type { AiPolicyPromptsDto, DefaultPromptDto, PersonaPromptDto } from "@rantai/api-client";
import { Button, Card } from "@rantai/ui";
import { useEffect, useId, useState } from "react";
import { SectionLink } from "../SectionLink";
import {
  MAX_OVERRIDE_CHARS,
  editorStart,
  overrideStatus,
  overrideToSave,
} from "../defaultBehaviour";
import { followSaved, instructionsLength, isDirty } from "../orgInstructions";
import type { PolicyEditor } from "./AiPolicySection";

const COUNT = new Intl.NumberFormat("en");

type Open = "closed" | "view" | "edit" | "compare";

/** Admin → AI policy → Instructions → Default behaviour: RantAI's defaults, and which are yours. */
export function DefaultBehaviourCard({
  prompts,
  editor,
}: {
  prompts: AiPolicyPromptsDto;
  editor: PolicyEditor;
}) {
  return (
    <Card
      headingLevel="h2"
      title="Default behaviour"
      description="What RantAI tells every agent unless you say otherwise. Defaults improve with updates; a customised one stays as you wrote it."
    >
      <ul className="aip-defaults">
        {prompts.defaults.map((row) =>
          row.overridable ? (
            <OverridableRow key={row.id} row={row} editor={editor} canEdit={prompts.canEdit} />
          ) : (
            <FixedRow key={row.id} row={row} />
          ),
        )}
        {prompts.personas.map((p) => (
          <PersonaRow key={p.agentId} persona={p} />
        ))}
      </ul>
    </Card>
  );
}

const STATUS = {
  default: "RantAI default. Follows our updates.",
  customised: "Customised for your organization.",
  outdated: "Customised. RantAI has updated its default since.",
} as const;

function OverridableRow({
  row,
  editor,
  canEdit,
}: {
  row: DefaultPromptDto;
  editor: PolicyEditor;
  canEdit: boolean;
}) {
  const { policy, saving, save } = editor;
  const status = overrideStatus(row);
  const saved = editorStart(row);
  const [open, setOpen] = useState<Open>("closed");
  const [state, setState] = useState({ draft: saved, base: saved, stale: false });
  const hintId = useId();

  useEffect(() => {
    setState((s) => followSaved(s.draft, s.base, saved));
  }, [saved]);

  const store = (artDirection: { text: string; acknowledgeUpdate?: boolean } | null) =>
    save({ ...policy, defaults: { ...policy.defaults, artDirection } });

  const length = instructionsLength(state.draft);
  const over = length > MAX_OVERRIDE_CHARS;
  const dirty = isDirty(state.draft, saved);
  const toggle = (next: Open) => setOpen((o) => (o === next ? "closed" : next));

  return (
    <li className="aip-default">
      <div className="aip-default__head">
        <div className="aip-default__text">
          <span className="aip-default__title">{row.title}</span>
          <span
            className="aip-default__status"
            data-tone={status === "outdated" ? "warning" : undefined}
          >
            {STATUS[status]}
          </span>
        </div>
        <div className="aip-default__actions">
          {status === "outdated" ? (
            <Button size="sm" variant="ghost" onClick={() => toggle("compare")}>
              Compare
            </Button>
          ) : null}
          {open !== "edit" ? (
            <Button
              size="sm"
              variant="ghost"
              onClick={() => toggle("view")}
              aria-expanded={open === "view"}
            >
              {open === "view" ? "Hide" : "View"}
            </Button>
          ) : null}
          {canEdit && open !== "edit" ? (
            <Button size="sm" variant="secondary" onClick={() => setOpen("edit")}>
              {status === "default" ? "Customise" : "Edit"}
            </Button>
          ) : null}
        </div>
      </div>

      {open === "view" ? <pre className="aip-default__body">{saved}</pre> : null}

      {open === "compare" && row.override ? (
        <div className="aip-compare">
          <div>
            <span className="aip-compare__label">Yours</span>
            <pre className="aip-default__body">{row.override.text}</pre>
          </div>
          <div>
            <span className="aip-compare__label">RantAI's latest</span>
            <pre className="aip-default__body">{row.text}</pre>
          </div>
          {canEdit ? (
            <div className="aip-sub__actions aip-compare__actions">
              <Button size="sm" variant="ghost" disabled={saving} onClick={() => store(null)}>
                Use RantAI's default
              </Button>
              <Button
                size="sm"
                variant="secondary"
                disabled={saving}
                onClick={() => {
                  store({ text: row.override?.text ?? "", acknowledgeUpdate: true });
                  setOpen("closed");
                }}
              >
                Keep my version
              </Button>
            </div>
          ) : null}
        </div>
      ) : null}

      {open === "edit" ? (
        <div className="aip-default__edit">
          <label className="field aip-instructions">
            <span className="sr-only">{row.title}</span>
            <textarea
              className="field__input"
              rows={12}
              value={state.draft}
              aria-invalid={over}
              aria-describedby={hintId}
              onChange={(e) => {
                const draft = e.target.value;
                setState((s) => ({ ...s, draft }));
              }}
            />
            <span id={hintId} className="aip-instructions__foot">
              <span className="aip-instructions__note" role={state.stale ? "status" : undefined}>
                {state.stale
                  ? "Someone else saved a new version. Saving replaces it with yours."
                  : "Text identical to RantAI's default is saved as the default."}
              </span>
              <span className="aip-instructions__count" data-over={over || undefined}>
                {COUNT.format(length)} / {COUNT.format(MAX_OVERRIDE_CHARS)}
              </span>
            </span>
          </label>
          <div className="aip-sub__actions">
            {status !== "default" ? (
              <Button
                size="sm"
                variant="ghost"
                className="aip-default__reset"
                disabled={saving}
                onClick={() => {
                  store(null);
                  setOpen("closed");
                }}
              >
                Use RantAI's default
              </Button>
            ) : null}
            <Button
              size="sm"
              variant="ghost"
              disabled={saving}
              onClick={() => {
                setState({ draft: saved, base: saved, stale: false });
                setOpen("closed");
              }}
            >
              {dirty ? "Discard" : "Close"}
            </Button>
            {dirty ? (
              <Button
                size="sm"
                variant="primary"
                disabled={saving || over || state.draft.trim() === ""}
                onClick={() => {
                  store(overrideToSave(state.draft, row));
                  setOpen("closed");
                }}
              >
                {saving ? "Saving…" : "Save"}
              </Button>
            ) : null}
          </div>
        </div>
      ) : null}
    </li>
  );
}

function FixedRow({ row }: { row: DefaultPromptDto }) {
  const [open, setOpen] = useState(false);
  return (
    <li className="aip-default">
      <div className="aip-default__head">
        <div className="aip-default__text">
          <span className="aip-default__title">{row.title}</span>
          <span className="aip-default__status">
            Set by RantAI so agents pick the right canvas and never invent reviews or figures.
          </span>
        </div>
        <div className="aip-default__actions">
          <Button size="sm" variant="ghost" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
            {open ? "Hide" : "View"}
          </Button>
        </div>
      </div>
      {open ? <pre className="aip-default__body">{row.text}</pre> : null}
    </li>
  );
}

function PersonaRow({ persona }: { persona: PersonaPromptDto }) {
  const [open, setOpen] = useState(false);
  return (
    <li className="aip-default">
      <div className="aip-default__head">
        <div className="aip-default__text">
          <span className="aip-default__title">{persona.name}</span>
          <span className="aip-default__status">
            {persona.usesDefault
              ? "RantAI default. Follows our updates."
              : "Customised in the agent's own instructions."}
          </span>
        </div>
        <div className="aip-default__actions">
          <Button size="sm" variant="ghost" onClick={() => setOpen((o) => !o)} aria-expanded={open}>
            {open ? "Hide" : "View default"}
          </Button>
          <SectionLink section="agents" agentId={persona.agentId} className="aip-default__link">
            Edit agent
          </SectionLink>
        </div>
      </div>
      {open ? <pre className="aip-default__body">{persona.text}</pre> : null}
    </li>
  );
}
