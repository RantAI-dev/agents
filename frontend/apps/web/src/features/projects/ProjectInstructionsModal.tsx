import type { ProjectDetailDto, ProjectDto, RantaiApi } from "@rantai/api-client";
import { Button, Modal } from "@rantai/ui";
import { type FormEvent, useState } from "react";

export interface ProjectInstructionsModalProps {
  api: RantaiApi;
  project: ProjectDetailDto;
  onClose: () => void;
  onSaved: (updated: ProjectDto) => void;
  onOpenAccountSettings?: () => void;
}

/** Claude-style "Set project instructions" modal; read-only for View-only members. */
export function ProjectInstructionsModal({
  api,
  project,
  onClose,
  onSaved,
  onOpenAccountSettings,
}: ProjectInstructionsModalProps) {
  const [draft, setDraft] = useState(project.instructions);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const readOnly = !project.canEdit;
  const dirty = draft !== project.instructions;

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (readOnly || !dirty) return;
    setBusy(true);
    setError(null);
    try {
      const updated = await api.updateProject(project.id, { instructions: draft });
      onSaved(updated);
      onClose();
    } catch {
      setError("Couldn't save project instructions.");
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal open onClose={onClose} title="Set project instructions" className="pw-modal">
      <form className="cmodal" onSubmit={(e) => void submit(e)}>
        <p className="pw-modal-desc">
          Provide RantAI with relevant instructions and information for chats within{" "}
          <strong>{project.name}</strong>.{" "}
          {onOpenAccountSettings ? (
            <>
              These work alongside your{" "}
              <button
                type="button"
                className="pw-modal-link"
                onClick={() => {
                  onClose();
                  onOpenAccountSettings();
                }}
              >
                personal instructions
              </button>
              .
            </>
          ) : (
            "Shared with every chat in this project."
          )}
        </p>
        <div className="cmodal__box">
          <textarea
            className="cmodal__textarea"
            aria-label="Project instructions"
            rows={10}
            value={draft}
            readOnly={readOnly}
            onChange={(e) => setDraft(e.target.value)}
            placeholder="Describe the role, tone, constraints, or conventions for every chat in this project…"
          />
        </div>
        {readOnly ? <p className="pj-muted">You have view-only access to this project.</p> : null}
        {error ? (
          <p className="cmodal__error" role="alert">
            {error}
          </p>
        ) : null}
        <div className="cmodal__actions">
          <span className="cmodal__spacer" />
          <Button variant="ghost" size="sm" onClick={onClose}>
            {readOnly ? "Close" : "Cancel"}
          </Button>
          {readOnly ? null : (
            <Button variant="primary" size="sm" type="submit" disabled={busy || !dirty}>
              Save instructions
            </Button>
          )}
        </div>
      </form>
    </Modal>
  );
}
