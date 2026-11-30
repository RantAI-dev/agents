import type { KbDto } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import type { FormEvent } from "react";

export function ProjectTextSubpanel({
  title,
  body,
  busy,
  onTitleChange,
  onBodyChange,
  onCancel,
  onSubmit,
}: {
  title: string;
  body: string;
  busy: boolean;
  onTitleChange: (v: string) => void;
  onBodyChange: (v: string) => void;
  onCancel: () => void;
  onSubmit: (e: FormEvent) => void;
}) {
  return (
    <form className="pw-subpanel" onSubmit={onSubmit}>
      <label className="cmodal__field">
        <span>Title</span>
        <input
          className="cmodal__input"
          value={title}
          onChange={(e) => onTitleChange(e.target.value)}
          placeholder="e.g. Product messaging brief"
          required
        />
      </label>
      <label className="cmodal__field">
        <span>Text content</span>
        <div className="cmodal__box">
          <textarea
            className="cmodal__textarea"
            rows={5}
            value={body}
            onChange={(e) => onBodyChange(e.target.value)}
            placeholder="Paste reference notes, specs, glossary, or data…"
            required
          />
        </div>
      </label>
      <div className="cmodal__actions">
        <span className="cmodal__spacer" />
        <Button variant="ghost" size="sm" onClick={onCancel}>
          Cancel
        </Button>
        <Button
          variant="primary"
          size="sm"
          type="submit"
          disabled={busy || !title.trim() || !body.trim()}
        >
          Add content
        </Button>
      </div>
    </form>
  );
}

export function ProjectKbSubpanel({
  availableKbs,
  busy,
  onClose,
  onLink,
}: {
  availableKbs: readonly KbDto[];
  busy: boolean;
  onClose: () => void;
  onLink: (kbId: string) => void;
}) {
  return (
    <div className="pw-subpanel">
      <div className="pw-recents__head">
        <strong style={{ fontSize: 13 }}>Link a Knowledge Base</strong>
        <Button variant="ghost" size="sm" onClick={onClose}>
          Close
        </Button>
      </div>
      {availableKbs.length === 0 ? (
        <p className="pj-muted" style={{ margin: 0 }}>
          No additional Knowledge Bases available to link.
        </p>
      ) : (
        <div className="pw-share-list" style={{ margin: 0 }}>
          {availableKbs.map((kb) => (
            <div key={kb.id} className="pw-share-row">
              <div className="pw-share-row__text">
                <span className="pw-share-row__name">{kb.name}</span>
                <span className="pw-share-row__sub">
                  {kb.documentCount} {kb.documentCount === 1 ? "doc" : "docs"}
                </span>
              </div>
              <Button variant="secondary" size="sm" disabled={busy} onClick={() => onLink(kb.id)}>
                Link
              </Button>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
