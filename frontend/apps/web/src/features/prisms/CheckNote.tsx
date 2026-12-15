import type { PrismDto, PrismVersionDto } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { asPrismKind, shownVersion } from "./prismModel";

export interface CheckNoteProps {
  prism: PrismDto;
  version: PrismVersionDto;
  onFix?: ((error: string) => void) | undefined;
}

/**
 * What is wrong with a version that failed the server's check. An app or page says so itself, in the
 * console under its preview; a graphic or deck would just look odd.
 */
export function CheckNote({ prism, version, onFix }: CheckNoteProps) {
  const kind = asPrismKind(prism.kind);
  if (version.validationStatus !== "invalid" || (kind !== "svg" && kind !== "deck")) return null;
  const found = [...new Set(version.validationDiagnostics)];
  const shown = shownVersion(prism);
  return (
    <section className="pc-check" aria-label="Check result">
      <div className="pc-check__text">
        <p className="pc-check__title">
          v{version.version} has errors.
          {shown === null
            ? " Nothing is published until a version passes."
            : shown < version.version
              ? ` The gallery keeps showing v${shown}.`
              : null}
        </p>
        {found.length > 0 ? (
          <ul className="pc-check__list">
            {found.map((line) => (
              <li key={line}>{line}</li>
            ))}
          </ul>
        ) : null}
      </div>
      {onFix ? (
        <Button
          size="sm"
          variant="primary"
          icon={<Icon name="sparkle" size={13} />}
          onClick={() => onFix(found.join("\n") || "The document is not valid.")}
        >
          Fix with AI
        </Button>
      ) : null}
    </section>
  );
}
