import { Button, Icon } from "@rantai/ui";
import "./oldVersionFix.css";

export interface OldVersionFixProps {
  /** The version the fix was asked for. */
  version: number;
  /** The Prism's current version, newer than `version`. */
  head: number;
  onFixHead: () => void;
  onRestore: () => void;
  onCancel: () => void;
}

/** Fixing an older version replaces what is current, so the person picks which one to fix. */
export function OldVersionFix({
  version,
  head,
  onFixHead,
  onRestore,
  onCancel,
}: OldVersionFixProps) {
  return (
    <section className="pc-oldfix" aria-label="Choose a version to fix">
      <p className="pc-oldfix__text">
        v{version} is older than the current v{head}. A fix becomes v{head + 1}.
      </p>
      <div className="pc-oldfix__actions">
        <Button size="sm" variant="primary" onClick={onFixHead}>
          Fix v{head}
        </Button>
        <Button size="sm" variant="secondary" onClick={onRestore}>
          Restore v{version} and fix
        </Button>
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          aria-label="Cancel"
          title="Cancel"
          icon={<Icon name="x" size={14} />}
          onClick={onCancel}
        />
      </div>
    </section>
  );
}
