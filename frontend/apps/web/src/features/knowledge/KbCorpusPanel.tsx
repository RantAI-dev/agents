import type { KbConnectorDto, KbDiagnosticsDto, KbDto, KbSyncRunDto } from "@rantai/api-client";
import { Badge, Button } from "@rantai/ui";
import { type FormEvent, useCallback, useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";

/** The only kind that works: callers push items to it. Older kinds were never fetched. */
const FEED_KIND = "webhook_feed";

function runSummary(run: KbSyncRunDto): string {
  return `Latest sync ${run.status}: ${run.itemsIndexed} indexed, ${run.itemsDeduped} already there, ${run.itemsFailed} failed.`;
}

export function FeedRow({
  connector: c,
  runs,
  canEdit,
  busy,
  onLatest,
  onRemove,
}: {
  connector: KbConnectorDto;
  runs: readonly KbSyncRunDto[] | undefined;
  canEdit: boolean;
  busy: boolean;
  onLatest: () => void;
  onRemove: () => void;
}) {
  const isFeed = c.kind === FEED_KIND;
  return (
    <li className="kb-col">
      <div className="kb-col__main">
        <span className="kb-col__meta">
          <span className="kb-col__name">{c.name}</span>
          <span className="kb-col__desc rai-mono">
            {isFeed ? `POST /v1/kb/${c.kbId}/connectors/${c.id}/sync` : (c.sourceHost ?? c.kind)}
          </span>
          <span className="kb-col__desc">
            {isFeed
              ? c.lastSyncAt
                ? `Last synced ${new Date(c.lastSyncAt).toLocaleString()}`
                : "Nothing received yet"
              : "This source was never fetched. Remove it and use a feed."}
          </span>
        </span>
        {c.status === "error" ? <Badge tone="danger">Last sync failed</Badge> : null}
      </div>
      <div className="kb-col__acts">
        <Button size="sm" variant="ghost" onClick={() => onLatest()}>
          Latest sync
        </Button>
        {canEdit ? (
          <Button size="sm" variant="ghost" disabled={busy} onClick={() => onRemove()}>
            Remove
          </Button>
        ) : null}
      </div>
      {runs ? (
        <p className="kb-note kb-feed__run">
          {runs[0] ? runSummary(runs[0]) : "No syncs yet."}
          {runs[0]?.errorSummary ? ` ${runs[0].errorSummary}` : ""}
        </p>
      ) : null}
    </li>
  );
}

/** Collection diagnostics, waiting remote deletions, and the feeds that push documents in. */
export function KbCorpusPanel({
  api,
  kb,
}: {
  api: RantaiApi;
  kb: KbDto;
}) {
  const [diag, setDiag] = useState<KbDiagnosticsDto | null>(null);
  const [connectors, setConnectors] = useState<KbConnectorDto[]>([]);
  const [runsByConnector, setRunsByConnector] = useState<Record<string, KbSyncRunDto[]>>({});
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [name, setName] = useState("");

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [dRes, cRes] = await Promise.all([
        api.getKbDiagnostics(kb.id),
        api.listKbConnectors(kb.id),
      ]);
      setDiag(dRes);
      setConnectors(cRes.data);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setLoading(false);
    }
  }, [api, kb.id]);

  useEffect(() => {
    void load();
  }, [load]);

  const handleReconcile = async () => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      const res = await api.reconcileKb(kb.id);
      setNote(
        res.remaining === 0
          ? "Nothing is waiting to be deleted."
          : `${res.succeeded} deleted. ${res.remaining} still waiting; they are retried automatically.`,
      );
      await load();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const handleCreateConnector = async (event: FormEvent) => {
    event.preventDefault();
    if (!name.trim() || busy) return;
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      const created = await api.createKbConnector(kb.id, {
        kind: FEED_KIND,
        name: name.trim(),
        configJson: {},
      });
      setConnectors((cur) => [created, ...cur]);
      setName("");
      setNote(`Feed "${created.name}" added.`);
      await load();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const handleDeleteConnector = async (connectorId: string) => {
    setBusy(true);
    setError(null);
    try {
      await api.deleteKbConnector(kb.id, connectorId);
      setConnectors((cur) => cur.filter((c) => c.id !== connectorId));
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const loadRuns = async (connectorId: string) => {
    try {
      const res = await api.listKbSyncRuns(kb.id, connectorId);
      setRunsByConnector((cur) => ({ ...cur, [connectorId]: res.data }));
    } catch (err) {
      setError(failureOf(err).message);
    }
  };

  return (
    <section className="kb-corpus" aria-label="Diagnostics and feeds">
      {loading ? <p className="kb-note">Loading diagnostics…</p> : null}
      {error ? (
        <p className="kb-doc__error" role="alert">
          {error}
        </p>
      ) : null}
      {note ? <p className="kb-note">{note}</p> : null}

      {diag ? (
        <div className="kb-diag">
          <div className="kb-diag__head">
            <strong>Collection diagnostics</strong>
            <span className="rai-mono">{diag.backendKind}</span>
            {kb.canEdit !== false && diag.pendingOutboxDeletions > 0 ? (
              <Button
                size="sm"
                variant="secondary"
                disabled={busy}
                onClick={() => void handleReconcile()}
              >
                Finish deletions ({diag.pendingOutboxDeletions})
              </Button>
            ) : null}
          </div>
          <div className="kb-diag__stats">
            <Badge tone="success">Ready: {diag.readyDocuments}</Badge>
            <Badge tone="neutral">Indexing: {diag.indexingDocuments}</Badge>
            <Badge tone={diag.failedDocuments > 0 ? "danger" : "neutral"}>
              Failed: {diag.failedDocuments}
            </Badge>
            <Badge tone={diag.duplicateDocuments > 0 ? "warning" : "neutral"}>
              Duplicates: {diag.duplicateDocuments}
            </Badge>
            <Badge tone="neutral">Max pages: {diag.maxPages}</Badge>
          </div>
        </div>
      ) : null}

      <div className="kb-connectors">
        <strong>Feeds ({connectors.length})</strong>
        <p className="kb-note">
          Your systems push documents to a feed through the API. Nothing is fetched from a source.
        </p>
        {kb.canEdit !== false ? (
          <form className="kb-feed-new" onSubmit={(e) => void handleCreateConnector(e)}>
            <label className="field">
              <span className="field__label">Feed name</span>
              <input
                className="field__input"
                placeholder="Policy wiki"
                value={name}
                onChange={(e) => setName(e.target.value)}
              />
            </label>
            <Button type="submit" variant="secondary" disabled={busy || !name.trim()}>
              Add feed
            </Button>
          </form>
        ) : null}

        {connectors.length > 0 ? (
          <ul className="kb-cols__list">
            {connectors.map((c) => (
              <FeedRow
                key={c.id}
                connector={c}
                runs={runsByConnector[c.id]}
                canEdit={kb.canEdit !== false}
                busy={busy}
                onLatest={() => void loadRuns(c.id)}
                onRemove={() => void handleDeleteConnector(c.id)}
              />
            ))}
          </ul>
        ) : null}
      </div>
    </section>
  );
}
