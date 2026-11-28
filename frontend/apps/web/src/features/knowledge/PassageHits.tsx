import type { ChatCitationDto } from "@rantai/api-client";
import { Icon } from "@rantai/ui";
import "../../styles/knowledge.css";
import { formatScore } from "./citations";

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
