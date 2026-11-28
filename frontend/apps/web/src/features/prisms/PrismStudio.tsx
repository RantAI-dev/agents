import type { PrismDetailDto, RantaiApi } from "@rantai/api-client";
import { Badge, Button, Icon, Modal } from "@rantai/ui";
import { useCallback, useEffect, useState } from "react";
import { type Resource, failureCopy, settle } from "../../lib/resource";
import { PrismPreview } from "./PrismPreview";
import { SourcePane } from "./SourcePane";
import {
  type DeckCheck,
  KIND_LABELS,
  type ShareLinks,
  asPrismKind,
  latestVersion,
  sharePrism,
  validatePrismDeck,
  violationText,
} from "./prismModel";

type StudioTab = "preview" | "source";

export interface PrismStudioProps {
  api: RantaiApi;
  prismId: string;
  onBack: () => void;
  onDeleted: () => void;
  /** Preloaded detail (tests); otherwise fetched on mount. */
  initialDetail?: PrismDetailDto;
  initialTab?: StudioTab;
}

export function PrismStudio({
  api,
  prismId,
  onBack,
  onDeleted,
  initialDetail,
  initialTab = "preview",
}: PrismStudioProps) {
  const [detail, setDetail] = useState<Resource<PrismDetailDto>>(
    initialDetail ? { kind: "ready", data: initialDetail } : { kind: "loading" },
  );
  const [selected, setSelected] = useState<number | null>(null);
  const [tab, setTab] = useState<StudioTab>(initialTab);
  const [share, setShare] = useState<ShareLinks | null>(null);
  const [deck, setDeck] = useState<DeckCheck | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  const load = useCallback(
    () => void settle(() => api.getPrism(prismId)).then(setDetail),
    [api, prismId],
  );
  useEffect(() => {
    if (!initialDetail) load();
  }, [load, initialDetail]);

  if (detail.kind !== "ready") {
    return (
      <section className="pz-studio" aria-label="Prism">
        <header className="pz-topbar">
          <Button
            variant="ghost"
            size="sm"
            icon={<Icon name="chevron-left" size={15} />}
            onClick={onBack}
          >
            Prisms
          </Button>
        </header>
        <p className="pz-note" role={detail.kind === "error" ? "alert" : "status"}>
          {detail.kind === "error" ? failureCopy(detail.reason) : "Loading…"}
        </p>
      </section>
    );
  }

  const { prism, versions } = detail.data;
  const kind = asPrismKind(prism.kind);
  const latest = latestVersion(detail.data);
  const current = versions.find((v) => v.version === selected) ?? latest;
  const body = current?.bodyContent ?? "";
  const nextVersion = Math.max(prism.latestVersion, latest?.version ?? 0) + 1;

  const run = <T,>(work: Promise<T>, done: (v: T) => void, failure: string) =>
    work.then(done).catch(() => setNotice(failure));

  const onSaved = () => {
    setSelected(null);
    setNotice(`Saved v${nextVersion}.`);
    load();
  };

  return (
    <section className="pz-studio" aria-label={prism.title}>
      <header className="pz-topbar">
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label="Back to Prisms"
          icon={<Icon name="chevron-left" size={16} />}
          onClick={onBack}
        />
        <span className="pz-topbar__title">{prism.title}</span>
        <Badge tone="neutral">{KIND_LABELS[kind]}</Badge>
        <select
          className="pz-version"
          aria-label="Version"
          value={current?.version ?? ""}
          onChange={(e) => setSelected(Number(e.target.value))}
        >
          {[...versions]
            .sort((a, b) => b.version - a.version)
            .map((v) => (
              <option key={v.id} value={v.version}>
                v{v.version}
              </option>
            ))}
        </select>
        <span className="pz-spacer" />
        {notice ? <output className="pz-notice">{notice}</output> : null}
        {kind === "deck" ? (
          <Button
            size="sm"
            onClick={() =>
              run(validatePrismDeck(api, body), setDeck, "Couldn't validate the deck.")
            }
          >
            Validate Deck
          </Button>
        ) : null}
        <Button
          size="sm"
          icon={<Icon name="external" size={14} />}
          disabled={!current}
          onClick={() =>
            current &&
            run(sharePrism(api, prism.id, current.version), setShare, "Couldn't create a link.")
          }
        >
          Share
        </Button>
        <Button
          variant="ghost"
          size="sm"
          iconOnly
          aria-label="Delete Prism"
          icon={<Icon name="x" size={15} />}
          onClick={() => setConfirming(true)}
        />
      </header>

      {share ? <SharePanel links={share} onClose={() => setShare(null)} /> : null}
      {deck ? <DeckResult check={deck} onClose={() => setDeck(null)} /> : null}

      <div className="pz-tabs" role="tablist" aria-label="Studio">
        {(["preview", "source"] as const).map((t) => (
          <button
            key={t}
            type="button"
            role="tab"
            aria-selected={tab === t}
            className="pz-tab"
            onClick={() => setTab(t)}
          >
            {t === "preview" ? "Preview" : "Source & Patch"}
          </button>
        ))}
      </div>
      <div className="pz-work" role="tabpanel">
        {tab === "preview" ? (
          <PrismPreview kind={kind} title={prism.title} body={body} />
        ) : (
          <SourcePane
            key={current?.id ?? "none"}
            api={api}
            prismId={prism.id}
            kind={kind}
            body={body}
            nextVersion={nextVersion}
            onSaved={onSaved}
          />
        )}
      </div>

      <Modal open={confirming} onClose={() => setConfirming(false)} title="Delete Prism?">
        <p className="pz-note">
          <b>{prism.title}</b> and all its versions and links will be removed.
        </p>
        <div className="pz-form__actions">
          <Button onClick={() => setConfirming(false)}>Cancel</Button>
          <Button
            variant="danger"
            onClick={() =>
              run(api.deletePrism(prism.id), onDeleted, "Couldn't delete the Prism.").finally(() =>
                setConfirming(false),
              )
            }
          >
            Delete
          </Button>
        </div>
      </Modal>
    </section>
  );
}

function copy(text: string) {
  void navigator.clipboard?.writeText(text).catch(() => undefined);
}

function SharePanel({ links, onClose }: { links: ShareLinks; onClose: () => void }) {
  return (
    <div className="pz-panel" aria-label="Share links">
      {[
        { label: "Public link", url: links.publicUrl },
        { label: "Signed preview", url: links.previewUrl },
      ].map((row) => (
        <div key={row.label} className="pz-link">
          <span className="pz-link__label">{row.label}</span>
          <input readOnly value={row.url} aria-label={row.label} className="pz-link__url" />
          <Button
            size="sm"
            iconOnly
            aria-label={`Copy ${row.label.toLowerCase()}`}
            icon={<Icon name="copy" size={14} />}
            onClick={() => copy(row.url)}
          />
        </div>
      ))}
      {links.expiresAt ? (
        <span className="pz-muted">Expires {new Date(links.expiresAt).toLocaleString()}</span>
      ) : null}
      <Button variant="ghost" size="sm" onClick={onClose}>
        Done
      </Button>
    </div>
  );
}

function DeckResult({ check, onClose }: { check: DeckCheck; onClose: () => void }) {
  const lines: string[] =
    check.kind === "invalid-json"
      ? ["The source isn't a valid deck JSON document."]
      : [
          ...(check.result.deckError ?? []).map((e) => `${e.field}: ${e.message}`),
          ...check.result.layoutViolations.map(violationText),
        ];
  const passed = check.kind === "checked" && check.result.valid && check.result.layoutOk;
  return (
    <output className="pz-panel" aria-label="Deck validation">
      <Badge tone={passed ? "success" : "danger"} dot>
        {passed ? "Deck passes" : "Deck has problems"}
      </Badge>
      {lines.length > 0 ? (
        <ul className="pz-violations">
          {lines.map((l) => (
            <li key={l}>{l}</li>
          ))}
        </ul>
      ) : null}
      <Button variant="ghost" size="sm" onClick={onClose}>
        Done
      </Button>
    </output>
  );
}
