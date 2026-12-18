import { Icon } from "@rantai/ui";
import type { RantaiApi } from "../../lib/api";
import { AssetThumb } from "./AssetPicker";
import type { AssetPick } from "./assetBrowser";
import { assetUseLabel } from "./assetCopy";
import "./assets.css";

/** Picked images above the composer: each shows how the next turn may use it, and toggles. */
export function AssetChips({
  api,
  picks,
  onChange,
}: {
  api: Pick<RantaiApi, "assetThumbnailUrl">;
  picks: readonly AssetPick[];
  onChange: (picks: AssetPick[]) => void;
}) {
  if (picks.length === 0) return null;
  return (
    <ul className="asset-chips" aria-label="Images for the next message">
      {picks.map((p) => {
        const other = p.use === "place" ? "reference_only" : "place";
        return (
          <li key={p.id} className="asset-chip">
            <AssetThumb api={api} url={p.thumbnailUrl} />
            <span className="asset-chip__name" title={p.label}>
              {p.label}
            </span>
            <button
              type="button"
              className="asset-chip__use"
              aria-label={`${p.label}: ${assetUseLabel(p.use)}. Switch to ${assetUseLabel(other)}`}
              onClick={() => onChange(picks.map((x) => (x.id === p.id ? { ...x, use: other } : x)))}
            >
              {assetUseLabel(p.use)}
            </button>
            <button
              type="button"
              className="asset-chip__x"
              aria-label={`Remove ${p.label}`}
              onClick={() => onChange(picks.filter((x) => x.id !== p.id))}
            >
              <Icon name="x" size={11} />
            </button>
          </li>
        );
      })}
    </ul>
  );
}
