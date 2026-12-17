import type { DesignSystemDto, PrismKind } from "@rantai/api-client";
import { Button, Modal, SelectMenu } from "@rantai/ui";
import { type FormEvent, useEffect, useRef, useState } from "react";
import { MotionBriefFields } from "./motion/MotionBriefFields";
import { newKey } from "./motion/composer";
import { MOTION_DEFAULTS, motionBrief } from "./motion/starter";
import { PRISM_KINDS } from "./prismModel";
import { BLANK_FORMATS, QUICK_INTENTS } from "./prismTemplates";

export interface PromptBriefInput {
  prompt: string;
  designSystemId: string | null;
  /** The template's kind, as a suggestion; a format the brief names wins on the server. */
  kind?: PrismKind | undefined;
}

/** What a brief from the composer asks the chat for; a template keeps its kind as a hint. */
export function promptBrief(
  prompt: string,
  designSystemId: string,
  kind: PrismKind | undefined,
): PromptBriefInput {
  return { prompt, designSystemId: designSystemId || null, ...(kind ? { kind } : {}) };
}

export function NewPrismModal({
  open,
  initialBrief,
  initialTitle,
  initialKind,
  designSystemChoices,
  onClose,
  onCreate,
  onCreateWithPrompt,
}: {
  open: boolean;
  initialBrief: string;
  /** The kind of the template the brief came from, if any. */
  initialKind?: PrismKind | undefined;
  initialTitle: string;
  designSystemChoices: readonly DesignSystemDto[];
  onClose: () => void;
  onCreate: (input: {
    title: string;
    kind: PrismKind;
    designSystemId?: string | null;
    idempotencyKey?: string;
  }) => Promise<void>;
  onCreateWithPrompt?: ((input: PromptBriefInput) => void) | undefined;
}) {
  const [mode, setMode] = useState<"prompt" | "blank">(onCreateWithPrompt ? "prompt" : "blank");
  const [brief, setBrief] = useState(initialBrief);
  const [title, setTitle] = useState(initialTitle);
  const [kind, setKind] = useState<PrismKind>("react");
  const [designSystemId, setDesignSystemId] = useState<string>("");
  const [motion, setMotion] = useState(MOTION_DEFAULTS);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  /** One key per Motion creation request, reused only to retry that same request. */
  const createSlot = useRef<{ body: string; key: string } | null>(null);

  useEffect(() => {
    if (!open) return;
    setBrief(initialBrief);
    setTitle(initialTitle);
    setMode(onCreateWithPrompt ? "prompt" : "blank");
    setMotion(MOTION_DEFAULTS);
    setError(null);
    createSlot.current = null;
  }, [open, initialBrief, initialTitle, onCreateWithPrompt]);

  const submitPrompt = (e: FormEvent) => {
    e.preventDefault();
    const cleaned = brief.trim();
    if (!cleaned || !onCreateWithPrompt) return;
    onClose();
    const prompt = initialKind === "motion" ? motionBrief(cleaned, motion) : cleaned;
    onCreateWithPrompt(promptBrief(prompt, designSystemId, initialKind));
  };

  const submitBlank = (e: FormEvent) => {
    e.preventDefault();
    if (!title.trim()) return;
    const input = { title, kind, designSystemId: designSystemId || null };
    let idempotencyKey: string | undefined;
    if (kind === "motion") {
      const signature = JSON.stringify(input);
      if (createSlot.current?.body !== signature) {
        createSlot.current = { body: signature, key: newKey() };
      }
      idempotencyKey = createSlot.current.key;
    }
    setBusy(true);
    setError(null);
    onCreate({ ...input, ...(idempotencyKey ? { idempotencyKey } : {}) })
      .then(() => {
        createSlot.current = null;
        setTitle("");
        onClose();
      })
      .catch(() => setError("Couldn't create the Prism. Try again."))
      .finally(() => setBusy(false));
  };

  return (
    <Modal
      open={open}
      onClose={onClose}
      title={mode === "prompt" ? "What would you like to make?" : "New blank Prism"}
    >
      {mode === "prompt" && onCreateWithPrompt ? (
        <form className="cmodal pz-prompt-modal" onSubmit={submitPrompt}>
          <textarea
            ref={textareaRef}
            className="pz-prompt-modal__input"
            rows={4}
            value={brief}
            onChange={(e) => setBrief(e.target.value)}
            placeholder="Describe a dashboard, slide deck, architecture diagram, calculator, or launch brief…"
          />
          {initialKind === "motion" ? (
            <MotionBriefFields value={motion} onChange={setMotion} />
          ) : null}
          <div className="pz-intent-chips" aria-label="Quick ideas">
            {QUICK_INTENTS.map((q) => (
              <button
                key={q.label}
                type="button"
                className="pz-intent-chip"
                onClick={() => {
                  setBrief(q.prompt);
                  textareaRef.current?.focus();
                }}
              >
                {q.label}
              </button>
            ))}
          </div>
          {designSystemChoices.length > 0 ? (
            <div className="cmodal__field">
              <span>Design system (optional)</span>
              <SelectMenu
                ariaLabel="Design system (optional)"
                value={designSystemId}
                options={[
                  { value: "", label: "Default editorial theme" },
                  ...designSystemChoices.map((ds) => ({ value: ds.id, label: ds.name })),
                ]}
                onChange={setDesignSystemId}
              />
            </div>
          ) : null}
          <div className="pz-prompt-modal__foot">
            <button type="button" className="pz-link-btn" onClick={() => setMode("blank")}>
              Start from a blank canvas
            </button>
            <div className="cmodal__actions">
              <Button variant="ghost" size="sm" onClick={onClose}>
                Cancel
              </Button>
              <Button type="submit" variant="primary" size="sm" disabled={!brief.trim()}>
                Create with AI
              </Button>
            </div>
          </div>
        </form>
      ) : (
        <form className="cmodal" onSubmit={submitBlank}>
          <label className="cmodal__field">
            <span>Title</span>
            <input
              className="cmodal__input"
              value={title}
              onChange={(e) => setTitle(e.target.value)}
              placeholder="Q3 pricing overview"
            />
          </label>
          <div className="cmodal__field">
            <span>Deliverable type</span>
            <SelectMenu
              ariaLabel="Deliverable type"
              value={kind}
              options={BLANK_FORMATS.map((f) => ({ value: f.kind, label: f.label }))}
              onChange={(v) => {
                if ((PRISM_KINDS as readonly string[]).includes(v)) setKind(v as PrismKind);
              }}
            />
          </div>
          {designSystemChoices.length > 0 ? (
            <div className="cmodal__field">
              <span>Design system (optional)</span>
              <SelectMenu
                ariaLabel="Design system (optional)"
                value={designSystemId}
                options={[
                  { value: "", label: "Default editorial theme" },
                  ...designSystemChoices.map((ds) => ({ value: ds.id, label: ds.name })),
                ]}
                onChange={setDesignSystemId}
              />
            </div>
          ) : null}
          {error ? (
            <p className="cmodal__error" role="alert">
              {error}
            </p>
          ) : null}
          <div className="pz-prompt-modal__foot">
            {onCreateWithPrompt ? (
              <button type="button" className="pz-link-btn" onClick={() => setMode("prompt")}>
                Describe with AI instead
              </button>
            ) : (
              <span />
            )}
            <div className="cmodal__actions">
              <Button variant="ghost" size="sm" onClick={onClose}>
                Cancel
              </Button>
              <Button type="submit" variant="primary" size="sm" disabled={busy || !title.trim()}>
                {busy ? "Creating…" : "Create"}
              </Button>
            </div>
          </div>
        </form>
      )}
    </Modal>
  );
}
