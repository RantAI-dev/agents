import type { KbConnectorDto, KbDiagnosticsDto, KbDto, KbSyncRunDto } from "@rantai/api-client";
import { Badge, Button } from "@rantai/ui";
import { type FormEvent, useCallback, useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";

const CONNECTOR_KINDS = [
  { value: "url_crawl", label: "Website / URL crawl" },
  { value: "s3_bucket", label: "S3 / RustFS bucket" },
  { value: "webhook_feed", label: "Webhook feed" },
  { value: "git_repo", label: "Git repository" },
] as const;

/** Collection diagnostics, outbox reconciliation, and enterprise corpus connectors (Wave 2 & 3). */
export function KbCorpusPanel({
  api,
  kb,
  onDocumentsChanged,
}: {
  api: RantaiApi;
  kb: KbDto;
  onDocumentsChanged: () => void;
}) {
  const [diag, setDiag] = useState<KbDiagnosticsDto | null>(null);
  const [connectors, setConnectors] = useState<KbConnectorDto[]>([]);
  const [runsByConnector, setRunsByConnector] = useState<Record<string, KbSyncRunDto[]>>({});
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [kind, setKind] = useState<string>("webhook_feed");
  const [name, setName] = useState("");
  const [sourceUrl, setSourceUrl] = useState("");
  const [scheduleCron, setScheduleCron] = useState("");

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
        `Reconciled outbox: ${res.succeeded}/${res.processed} succeeded, ${res.remaining} remaining.`,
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
        kind,
        name: name.trim(),
        configJson: sourceUrl.trim() ? { url: sourceUrl.trim() } : {},
        ...(scheduleCron.trim() ? { scheduleCron: scheduleCron.trim() } : {}),
      });
      setConnectors((cur) => [created, ...cur]);
      setName("");
      setSourceUrl("");
      setScheduleCron("");
      setNote(`Connector "${created.name}" added.`);
      await load();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const handleSync = async (connector: KbConnectorDto) => {
    setBusy(true);
    setError(null);
    setNote(null);
    try {
      const run = await api.triggerKbSync(kb.id, connector.id, {
        idempotencyKey: `ui-${connector.id}-${Date.now()}`,
      });
      setNote(
        `Sync ${run.status}: ${run.itemsIndexed} indexed, ${run.itemsDeduped} deduped, ${run.itemsFailed} failed.`,
      );
      const runs = await api.listKbSyncRuns(kb.id, connector.id);
      setRunsByConnector((cur) => ({ ...cur, [connector.id]: runs.data }));
      onDocumentsChanged();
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
    <section className="kb-corpus" aria-label="Diagnostics and connectors">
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
            {kb.canEdit !== false ? (
              <Button
                size="sm"
                variant="secondary"
                disabled={busy}
                onClick={() => void handleReconcile()}
              >
                Reconcile outbox ({diag.pendingOutboxDeletions})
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
        <strong>Enterprise corpus connectors ({connectors.length})</strong>
        {kb.canEdit !== false ? (
          <form className="kb-new" onSubmit={(e) => void handleCreateConnector(e)}>
            <div className="grid-2">
              <label className="field">
                <span className="field__label">Connector name</span>
                <input
                  className="field__input"
                  placeholder="Policy wiki feed"
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                />
              </label>
              <label className="field">
                <span className="field__label">Source type</span>
                <select
                  className="field__input"
                  value={kind}
                  onChange={(e) => setKind(e.target.value)}
                >
                  {CONNECTOR_KINDS.map((c) => (
                    <option key={c.value} value={c.value}>
                      {c.label}
                    </option>
                  ))}
                </select>
              </label>
            </div>
            <div className="grid-2">
              <label className="field">
                <span className="field__label">Source URL / URI (optional)</span>
                <input
                  className="field__input rai-mono"
                  placeholder="https://docs.company.com"
                  value={sourceUrl}
                  onChange={(e) => setSourceUrl(e.target.value)}
                />
              </label>
              <label className="field">
                <span className="field__label">Schedule cron (optional)</span>
                <input
                  className="field__input rai-mono"
                  placeholder="0 */6 * * *"
                  value={scheduleCron}
                  onChange={(e) => setScheduleCron(e.target.value)}
                />
              </label>
            </div>
            <div className="kb-new__actions">
              <Button type="submit" size="sm" variant="primary" disabled={busy || !name.trim()}>
                Add connector
              </Button>
            </div>
          </form>
        ) : null}

        {connectors.length === 0 ? (
          <p className="kb-note">No external connectors configured for this collection yet.</p>
        ) : (
          <ul className="kb-cols__list">
            {connectors.map((c) => {
              const runs = runsByConnector[c.id];
              return (
                <li key={c.id} className="kb-col">
                  <div className="kb-col__main">
                    <span className="kb-col__meta">
                      <span className="kb-col__name">{c.name}</span>
                      <span className="kb-col__desc rai-mono">
                        {c.kind}
                        {c.scheduleCron ? ` · ${c.scheduleCron}` : ""}
                        {c.lastSyncAt
                          ? ` · synced ${new Date(c.lastSyncAt).toLocaleString()}`
                          : " · never synced"}
                      </span>
                    </span>
                    <Badge tone={c.status === "error" ? "danger" : "neutral"}>{c.status}</Badge>
                  </div>
                  <div className="kb-col__acts">
                    {kb.canEdit !== false ? (
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={busy}
                        onClick={() => void handleSync(c)}
                      >
                        Sync now
                      </Button>
                    ) : null}
                    <Button size="sm" variant="ghost" onClick={() => void loadRuns(c.id)}>
                      History
                    </Button>
                    {kb.canEdit !== false ? (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={busy}
                        onClick={() => void handleDeleteConnector(c.id)}
                      >
                        Remove
                      </Button>
                    ) : null}
                  </div>
                  {runs && runs.length > 0 ? (
                    <div className="kb-note">
                      Latest run: {runs[0]?.status} ({runs[0]?.itemsIndexed} indexed,{" "}
                      {runs[0]?.itemsDeduped} deduped, {runs[0]?.itemsFailed} failed)
                    </div>
                  ) : null}
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </section>
  );
}
