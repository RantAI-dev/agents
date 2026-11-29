import type { ChatCitationDto } from "@rantai/api-client";
import { Badge, Icon } from "@rantai/ui";
import "../../styles/knowledge.css";
import { formatScore } from "./citations";
import { type SearchInsights, confidenceBand, versionWarningText } from "./kbSearch";

/** What the engine thinks of its own answer: confidence band, version clashes, degraded paths. */
export function SearchInsightsStrip({ insights }: { insights: SearchInsights }) {
  const band = confidenceBand(insights.confidence);
  const warnings = insights.multiVersionWarning;
  const tables = insights.tables.length;
  if (!band && warnings.length === 0 && insights.degrades.length === 0 && tables === 0) {
    return null;
  }
  return (
    <div className="kb-insights">
      {band || tables > 0 ? (
        <div className="kb-insights__row">
          {band ? (
            <Badge tone={band.tone} dot>
              {band.label}
            </Badge>
          ) : null}
          {tables > 0 ? (
            <span className="kb-insights__meta">
              {tables} {tables === 1 ? "table" : "tables"} referenced
            </span>
          ) : null}
        </div>
      ) : null}
      {warnings.length > 0 ? (
        <div className="kb-callout" role="note">
          <Icon name="alert" size={14} />
          <div>
            <b>Several versions matched.</b> Results mix versions of the same document; set an as-of
            date to pin one.
            <ul className="kb-callout__list">
              {warnings.map((w) => (
                <li key={w.docKey} className="rai-mono">
                  {versionWarningText(w)}
                </li>
              ))}
            </ul>
          </div>
        </div>
      ) : null}
      {insights.degrades.map((d) => (
        <p key={d} className="kb-degrade">
          {d}
        </p>
      ))}
    </div>
  );
}

/** Ranked retrieval hits as they would be cited in chat: page, score and the quoted passage. */
export function PassageHits({
  hits,
  onOpen,
}: {
  hits: readonly ChatCitationDto[];
  onOpen?: (hit: ChatCitationDto) => void;
}) {
  return (
    <ol className="kb-hits">
      {hits.map((h, i) => (
        <li key={`${h.docId}-${h.index}-${i.toString()}`} className="kb-hit">
          <div className="kb-hit__head">
            <span className="kb-hit__rank">{i + 1}</span>
            <span className="kb-hit__title">{h.title || h.filename}</span>
            <span className="kb-hit__page rai-mono">p.{h.page}</span>
            <span className="kb-hit__score rai-mono" title="Relevance score">
              {formatScore(h.score)}
            </span>
            {onOpen ? (
              <button
                type="button"
                className="kb-hit__open"
                aria-label={`Open ${h.title || h.filename}`}
                onClick={() => onOpen(h)}
              >
                <Icon name="external" size={13} />
              </button>
            ) : null}
          </div>
          <q className="kb-hit__quote">{h.snippet}</q>
        </li>
      ))}
    </ol>
  );
}
