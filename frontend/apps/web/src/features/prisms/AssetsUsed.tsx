import { ApiRequestError, type PrismVersionAssetDto, type RantaiApi } from "@rantai/api-client";
import { Button, cx } from "@rantai/ui";
import { useCallback, useEffect, useRef, useState } from "react";
import { AssetApprovalDialog, useApprovalFlow } from "../assets/AssetApprovalDialog";
import { AssetThumb } from "../assets/AssetPicker";
import { originLabel, placementLabel, roleLabel } from "../assets/assetCopy";
import { Popover } from "./CanvasMenus";
import { CanvasGlyph } from "./canvasGlyphs";
import { invalidateRenderCacheForAssetRevocation } from "./prismRuntime";

export type AssetsUsedApi = Pick<
  RantaiApi,
  "listPrismVersionAssets" | "assetThumbnailUrl" | "revokeAsset"
>;

export type Load =
  | { kind: "loading" }
  | { kind: "ready"; items: PrismVersionAssetDto[] }
  | { kind: "error"; message: string; retry: boolean };

/** `Logo · Hero · This chat`, plus whether it is only a visual reference. */
export function pinMeta(pin: PrismVersionAssetDto): string {
  return [
    roleLabel(pin.role),
    placementLabel(pin.placement),
    originLabel(pin.origin),
    pin.allowedUse === "reference_only" ? "Reference only" : null,
  ]
    .filter(Boolean)
    .join(" · ");
}

/** The images one saved version pins, opened from the canvas toolbar. */
export function AssetsUsed({
  api,
  prismId,
  version,
  canEdit,
}: {
  api: AssetsUsedApi;
  prismId: string;
  version: number;
  /** Editors see the revoke action; the server still decides who may revoke. */
  canEdit: boolean;
}) {
  const [open, setOpen] = useState(false);
  return (
    <Popover
      open={open}
      onClose={() => setOpen(false)}
      className="pz-share-anchor"
      anchor={
        <Button
          size="sm"
          variant={open ? "secondary" : "ghost"}
          aria-expanded={open}
          disabled={version < 1}
          icon={<CanvasGlyph name="image" size={14} />}
          onClick={() => setOpen((v) => !v)}
        >
          Assets
        </Button>
      }
    >
      <AssetsUsedPanel api={api} prismId={prismId} version={version} canEdit={canEdit} />
    </Popover>
  );
}

export function AssetsUsedPanel({
  api,
  prismId,
  version,
  canEdit,
  initial,
}: {
  api: AssetsUsedApi;
  prismId: string;
  version: number;
  canEdit: boolean;
  /** A first answer to render without fetching (tests). */
  initial?: Load | undefined;
}) {
  const [load, setLoad] = useState<Load>(initial ?? { kind: "loading" });
  const seq = useRef(0);
  const fetchPins = useCallback(() => {
    const mine = ++seq.current;
    setLoad({ kind: "loading" });
    api.listPrismVersionAssets(prismId, version).then(
      (page) => {
        if (mine === seq.current) setLoad({ kind: "ready", items: page.data });
      },
      (err: unknown) => {
        if (mine !== seq.current) return;
        const gone = err instanceof ApiRequestError && (err.status === 404 || err.status === 403);
        setLoad({
          kind: "error",
          message: gone
            ? "You can’t see the images in this version."
            : "Couldn’t load the images in this version.",
          retry: !gone,
        });
      },
    );
  }, [api, prismId, version]);
  const onRevoked = useCallback(() => {
    invalidateRenderCacheForAssetRevocation();
    fetchPins();
  }, [fetchPins]);
  useEffect(() => {
    if (initial) return;
    fetchPins();
    return () => {
      seq.current++;
    };
  }, [fetchPins, initial]);

  return (
    <section className="pz-sh assets-used" aria-label={`Assets used in v${version}`}>
      <h3 className="assets-used__title">
        Assets used <span>v{version}</span>
      </h3>
      {load.kind === "loading" ? (
        <output className="assets-used__quiet" aria-live="polite">
          Loading images…
        </output>
      ) : load.kind === "error" ? (
        <div className="assets-used__quiet" role="alert">
          {load.message}
          {load.retry ? (
            <Button size="sm" variant="ghost" onClick={fetchPins}>
              Try again
            </Button>
          ) : null}
        </div>
      ) : load.items.length === 0 ? (
        <p className="assets-used__quiet">This version doesn’t use any uploaded images.</p>
      ) : (
        <ul className="assets-used__list">
          {load.items.map((pin) => (
            <PinRow
              key={pin.handle}
              api={api}
              pin={pin}
              canRevoke={canEdit && Boolean(pin.assetId) && pin.isAvailable}
              onRevoked={onRevoked}
            />
          ))}
        </ul>
      )}
    </section>
  );
}

function PinRow({
  api,
  pin,
  canRevoke,
  onRevoked,
}: {
  api: AssetsUsedApi;
  pin: PrismVersionAssetDto;
  canRevoke: boolean;
  onRevoked: () => void;
}) {
  const assetId = pin.assetId ?? "";
  const [flow, state] = useApprovalFlow<void>({
    send: (token) => api.revokeAsset(assetId, token),
    copy: {
      forbidden: "Only the person who uploaded this image or an admin can revoke it.",
      gone: "This image was already removed.",
    },
  });
  const done = state.phase === "done";
  const reported = useRef(false);
  useEffect(() => {
    if (!done || reported.current) return;
    reported.current = true;
    onRevoked();
  }, [done, onRevoked]);
  const thumb = pin.isAvailable && pin.assetId ? pin.assetId : null;
  return (
    <li className={cx("assets-used__row", !pin.isAvailable && "is-off")}>
      <AssetThumb api={api} url={thumb} />
      <span className="asset-row__text">
        <span className="asset-row__title">{pin.label}</span>
        <span className="asset-row__meta">{pinMeta(pin)}</span>
        {pin.isAvailable ? null : (
          <span className="assets-used__off">
            Unavailable. Access was removed, so replace it before sharing or exporting.
          </span>
        )}
      </span>
      {canRevoke ? (
        <>
          <Button size="sm" variant="ghost" disabled={state.phase !== "idle"} onClick={flow.start}>
            Revoke…
          </Button>
          <AssetApprovalDialog kind="revoke" flow={flow} state={state} label={pin.label} />
        </>
      ) : null}
    </li>
  );
}
