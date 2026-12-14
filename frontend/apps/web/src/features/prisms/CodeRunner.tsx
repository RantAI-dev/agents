import type { CodeLanguage, RantaiApi, RunPrismCodeResponse } from "@rantai/api-client";
import { Badge, Button, Icon, cx } from "@rantai/ui";
import { useState } from "react";
import { languageName } from "../workspace/artifacts";
import { CodeView } from "./SourceViews";
import { CanvasGlyph } from "./canvasGlyphs";
import { runCode, runFailed, runSummary, skipReason } from "./prismRuntime";

const LANGUAGES: readonly CodeLanguage[] = ["python", "javascript", "typescript"];

export interface CodeRunnerProps {
  api: RantaiApi;
  prismId: string;
  version: number;
  body: string;
  initialLanguage: CodeLanguage;
  fileUrl: (contentUrl: string) => string;
  onFix?: ((error: string) => void) | undefined;
  /** A finished run to show at once (tests). */
  initialResult?: RunPrismCodeResponse;
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

/** Source, a runtime switcher and "Run in Sandbox" with a terminal for the run's output. */
export function CodeRunner({
  api,
  prismId,
  version,
  body,
  initialLanguage,
  fileUrl,
  onFix,
  initialResult,
}: CodeRunnerProps) {
  const [language, setLanguage] = useState<CodeLanguage>(initialLanguage);
  const [result, setResult] = useState<RunPrismCodeResponse | null>(initialResult ?? null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const run = (resetSession = false) => {
    setBusy(true);
    setError(null);
    runCode(api, prismId, version, language, { sessionId: prismId, resetSession })
      .then(setResult, () => setError("The sandbox couldn't run this code. Try again."))
      .finally(() => setBusy(false));
  };

  const failed = result ? runFailed(result) : false;
  const skipped = result?.skippedOutputs ?? [];
  const images = result?.outputs.filter((o) => o.mimeType.startsWith("image/")) ?? [];

  return (
    <div className="pc-run">
      <div className="pc-run__bar">
        <fieldset className="pc-seg">
          <legend className="sr-only">Language</legend>
          {LANGUAGES.map((l) => (
            <button
              key={l}
              type="button"
              aria-pressed={language === l}
              className="pc-seg__btn"
              onClick={() => setLanguage(l)}
            >
              {languageName(l)}
            </button>
          ))}
        </fieldset>
        <span className="pc-grow" />
        {result?.backend === "cubesandbox" ? (
          <Button
            variant="ghost"
            size="sm"
            disabled={busy}
            onClick={() => run(true)}
            title="Start a fresh KVM microVM for this session"
          >
            Reset VM
          </Button>
        ) : null}
        <Button
          variant="primary"
          size="sm"
          className="pc-run__go"
          disabled={busy}
          icon={<CanvasGlyph name="play" size={13} />}
          onClick={() => run(false)}
        >
          {busy ? "Running…" : "Run in Sandbox"}
        </Button>
      </div>
      <div className="pc-run__code">
        <CodeView body={body} label={`${languageName(language)} source`} />
      </div>
      <section
        className={cx("pc-term", busy && "pc-term--busy")}
        aria-label="Output"
        aria-live="polite"
      >
        <header className="pc-term__head">
          <CanvasGlyph name="terminal" size={13} />
          <span>Output</span>
          {result ? (
            <Badge tone={failed ? "danger" : "success"} dot className="rai-mono">
              {runSummary(result)}
            </Badge>
          ) : null}
          {result?.backend === "cubesandbox" ? (
            <Badge tone="neutral" className="rai-mono">
              {result.sessionReused ? "KVM · Reused" : "KVM · Fresh"}
            </Badge>
          ) : null}
          <span className="pc-grow" />
          {result && failed && onFix ? (
            <Button
              size="sm"
              variant="primary"
              className="pc-fix"
              icon={<Icon name="sparkle" size={13} />}
              onClick={() =>
                onFix(
                  [
                    `${runSummary(result)} (${result.language})`,
                    result.stderr.trim() || result.stdout.trim(),
                  ].join("\n"),
                )
              }
            >
              Fix with AI
            </Button>
          ) : null}
        </header>
        {error ? (
          <p className="pc-term__err" role="alert">
            {error}
          </p>
        ) : null}
        {!result && !error ? (
          <p className="pc-term__idle">
            {busy
              ? "Starting an isolated, offline sandbox…"
              : "Run the code to see its output here."}
          </p>
        ) : null}
        {result ? (
          <div className="pc-term__body">
            {result.stdout ? <pre className="pc-term__out">{result.stdout}</pre> : null}
            {result.stderr ? (
              <pre className="pc-term__out pc-term__out--err">{result.stderr}</pre>
            ) : null}
            {result.isIncomplete ? (
              <p className="pc-term__note">
                The connection to the sandbox was lost, so this output may not be everything. Run it
                again.
              </p>
            ) : null}
            {!result.stdout &&
            !result.stderr &&
            result.outputs.length === 0 &&
            !result.isIncomplete &&
            !result.isPartial ? (
              <p className="pc-term__idle">The program finished without printing anything.</p>
            ) : null}
            {images.length > 0 ? (
              <div className="pc-term__images">
                {images.map((o) => (
                  <figure key={o.fileId} className="pc-term__figure">
                    <img src={fileUrl(o.contentUrl)} alt={o.filename} loading="lazy" />
                    <figcaption className="rai-mono">{o.filename}</figcaption>
                  </figure>
                ))}
              </div>
            ) : null}
            {result.outputs.length > 0 ? (
              <ul className="pc-term__files" aria-label="Generated files">
                {result.outputs.map((o) => (
                  <li key={o.fileId}>
                    <a href={fileUrl(o.contentUrl)} download={o.filename} className="pc-term__file">
                      <CanvasGlyph name="download" size={12} />
                      <span className="rai-mono">{o.filename}</span>
                      <span className="pc-muted">{formatBytes(o.sizeBytes)}</span>
                    </a>
                  </li>
                ))}
              </ul>
            ) : null}
            {skipped.length > 0 ? (
              <div className="pc-term__note">
                <p>Some files weren't kept:</p>
                <ul>
                  {skipped.map((s) => (
                    <li key={s.filename}>
                      <span className="rai-mono">{s.filename}</span> ({skipReason(s.reason)})
                    </li>
                  ))}
                </ul>
              </div>
            ) : result.isPartial ? (
              <p className="pc-term__note">The files this run made couldn't be listed.</p>
            ) : null}
          </div>
        ) : null}
      </section>
    </div>
  );
}
