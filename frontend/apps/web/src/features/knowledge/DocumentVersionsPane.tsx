import type { KbDocumentDto, KbDocumentVersionsResponse } from "@rantai/api-client";
import { Badge, Button } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";

const REINDEX_NOTES: Record<string, string> = {
  indexing: "Indexing again. The list shows when it is ready.",
  ready: "Indexed again.",
};

export function DocumentVersionsPane({
  api,
  kbId,
  doc,
  onChanged,
}: {
  api: RantaiApi;
  kbId: string;
  doc: KbDocumentDto;
  onChanged: (doc: KbDocumentDto) => void;
}) {
  const [data, setData] = useState<KbDocumentVersionsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [reindexing, setReindexing] = useState(false);
  const [note, setNote] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    setLoading(true);
    setError(null);
    api
      .listKbDocumentVersions(kbId, doc.id)
      .then((res) => {
        if (alive) setData(res);
      })
      .catch((err) => {
        if (alive) setError(failureOf(err).message);
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [api, kbId, doc.id]);

  const handleReindex = () => {
    setReindexing(true);
    setError(null);
    setNote(null);
    api
      .reindexKbDocument(kbId, doc.id)
      .then((updated) => {
        onChanged(updated);
        // A ready document with a message is the earlier version: the new one failed at once.
        if (updated.status === "failed" || updated.errorMessage) {
          setError(updated.errorMessage ?? "Reindexing failed.");
        } else {
          setNote(REINDEX_NOTES[updated.status] ?? null);
        }
      })
      .catch((err) => setError(failureOf(err).message))
      .finally(() => setReindexing(false));
  };

  return (
    <div className="kbi-versions">
      <div className="kbi__bar">
        <span className="kb-note">
          {data?.docKey ? `Version timeline for ${data.docKey}` : "Document version history"}
        </span>
        <Button size="sm" variant="secondary" disabled={reindexing} onClick={handleReindex}>
          {reindexing ? "Reindexing…" : "Reindex document"}
        </Button>
      </div>
      {note ? <p className="kb-note">{note}</p> : null}
      {error ? (
        <p className="kb-doc__error" role="alert">
          {error}
        </p>
      ) : null}
      {loading ? <p className="kb-note">Loading version timeline…</p> : null}
      {!loading && data ? (
        <ul className="kb-cols__list">
          {data.versions.map((v) => (
            <li key={v.docId} className="kb-col">
              <div className="kb-col__main">
                <span className="kb-col__meta">
                  <span className="kb-col__name">
                    {v.title} {v.docVersion ? `(${v.docVersion})` : ""}
                  </span>
                  <span className="kb-col__desc">
                    {v.effectiveFrom
                      ? `Effective ${v.effectiveFrom.slice(0, 10)}`
                      : new Date(v.createdAt).toLocaleDateString()}
                    {v.effectiveTo ? ` → ${v.effectiveTo.slice(0, 10)}` : ""} · {v.pageCount}p
                  </span>
                </span>
                <Badge tone={v.docId === doc.id ? "accent" : "neutral"}>
                  {v.docId === doc.id ? "Current" : v.status}
                </Badge>
              </div>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
