import { Button } from "@rantai/ui";
import { type ChangeEvent, type ReactNode, useRef, useState } from "react";
import { PhotoError, squarePhoto } from "../lib/photo";
import { failureOf } from "../lib/resource";
import "./photoField.css";

export interface PhotoFieldProps {
  /** Whose photo this is, for screen readers: "your profile", the agent's name. */
  subject: string;
  /** The current photo or its stand-in. */
  avatar: ReactNode;
  children: ReactNode;
  hasPhoto: boolean;
  disabled?: boolean;
  /** Receives a small square `data:` URL. */
  onPick: (dataUrl: string) => Promise<void> | void;
  onRemove: () => Promise<void> | void;
  /** True while a picked photo is being prepared, for a form that must not submit the old one. */
  onBusy?: ((busy: boolean) => void) | undefined;
}

/** A photo with Upload, Change and Remove. Changes apply at once; there is no separate save. */
export function PhotoField({
  subject,
  avatar,
  children,
  hasPhoto,
  disabled = false,
  onPick,
  onRemove,
  onBusy,
}: PhotoFieldProps) {
  const input = useRef<HTMLInputElement>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    onBusy?.(true);
    setError(null);
    try {
      await action();
    } catch (err) {
      setError(err instanceof PhotoError ? err.message : failureOf(err).message);
    } finally {
      setBusy(false);
      onBusy?.(false);
    }
  };

  const picked = (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    // Cleared so picking the same file again after an error still fires.
    e.target.value = "";
    if (file) void run(async () => onPick(await squarePhoto(file)));
  };

  return (
    <div className="ph-field">
      {avatar}
      <div className="ph-field__text">{children}</div>
      <div className="ph-field__actions">
        <input
          ref={input}
          type="file"
          accept="image/*"
          hidden
          aria-label={`Photo for ${subject}`}
          onChange={picked}
        />
        <Button
          size="sm"
          disabled={busy || disabled}
          aria-busy={busy}
          aria-label={`${hasPhoto ? "Change" : "Upload"} photo for ${subject}`}
          onClick={() => input.current?.click()}
        >
          {busy ? "Saving…" : hasPhoto ? "Change photo" : "Upload photo"}
        </Button>
        {hasPhoto ? (
          <Button
            size="sm"
            variant="ghost"
            disabled={busy || disabled}
            aria-label={`Remove photo for ${subject}`}
            onClick={() => void run(async () => onRemove())}
          >
            Remove
          </Button>
        ) : null}
      </div>
      {error ? (
        <p className="ph-field__error" role="alert">
          {error}
        </p>
      ) : null}
    </div>
  );
}
