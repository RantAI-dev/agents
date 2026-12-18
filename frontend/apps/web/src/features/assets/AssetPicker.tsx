import type { AssetDto, AssetUse } from "@rantai/api-client";
import { Button, Icon, Segmented, cx } from "@rantai/ui";
import { type ReactNode, useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { RantaiApi } from "../../lib/api";
import { AssetApprovalDialog, AssetConfirmDialog, useApprovalFlow } from "./AssetApprovalDialog";
import {
  type AssetBrowseApi,
  type AssetPick,
  type AssetScope,
  createAssetBrowser,
  pickOf,
} from "./assetBrowser";
import { USE_OPTIONS, assetMeta, defaultUse, originLabel } from "./assetCopy";
import "./assets.css";

export type AssetPickerApi = AssetBrowseApi &
  Pick<
    RantaiApi,
    "promoteAssetToProject" | "removeProjectAsset" | "assetThumbnailUrl" | "getAssetUsage"
  >;

/** The project the chat belongs to, as far as the person's access goes. */
export interface AssetProject {
  id: string;
  name: string;
  canEdit: boolean;
}

export interface AssetPickerProps {
  api: AssetPickerApi;
  /** The saved chat; `null` before the first message or in Incognito. */
  chatId: string | null;
  project: AssetProject | null;
  incognito: boolean;
  /** The modal's search box; matches names and roles on the server. */
  query: string;
  picks: readonly AssetPick[];
  onPicksChange: (picks: AssetPick[]) => void;
}

/** One browser per mounted list; the caller keys the list by scope. */
function useAssetBrowser(api: AssetBrowseApi, scope: AssetScope, query: string) {
  const [browser] = useState(() => createAssetBrowser({ api, scope, query }));
  const first = useRef(query);
  useEffect(() => {
    browser.start();
    return () => browser.stop();
  }, [browser]);
  useEffect(() => {
    // The first page already used the opening query; later edits search after a pause.
    if (first.current === query) return;
    first.current = query;
    browser.search(query);
  }, [browser, query]);
  const state = useSyncExternalStore(browser.subscribe, browser.get, browser.get);
  return { browser, state };
}

/** Reusable images from this chat and its project, picked with how the next turn may use them. */
export function AssetPicker(props: AssetPickerProps) {
  const { chatId, project, incognito } = props;
  const scopes: AssetScope[] = [
    ...(chatId ? [{ kind: "chat", id: chatId } as const] : []),
    ...(project ? [{ kind: "project", id: project.id } as const] : []),
  ];
  const [kind, setKind] = useState<AssetScope["kind"]>(scopes[0]?.kind ?? "chat");
  if (incognito) {
    return <p className="attach__quiet">Saved images are off in Incognito.</p>;
  }
  const scope = scopes.find((s) => s.kind === kind) ?? scopes[0];
  if (!scope) {
    return (
      <p className="attach__quiet">Images you send in a saved chat show up here, ready to reuse.</p>
    );
  }
  return (
    <div className="asset-picker">
      {scopes.length > 1 ? (
        <Segmented
          label="Where to look"
          className="asset-picker__scope"
          options={[
            { value: "chat", label: "This chat" },
            { value: "project", label: project?.name ?? "Project" },
          ]}
          value={scope.kind}
          onChange={setKind}
        />
      ) : null}
      <ScopeList key={`${scope.kind}:${scope.id}`} {...props} scope={scope} />
    </div>
  );
}

function ScopeList(props: AssetPickerProps & { scope: AssetScope }) {
  const { api, scope, query, picks, onPicksChange, project } = props;
  const { browser, state } = useAssetBrowser(api, scope, query);
  const [notice, setNotice] = useState<string | null>(null);
  const toggle = (asset: AssetDto) =>
    onPicksChange(
      picks.some((p) => p.id === asset.id)
        ? picks.filter((p) => p.id !== asset.id)
        : [...picks, pickOf(asset, defaultUse(asset))],
    );
  const setUse = (id: string, use: AssetUse) =>
    onPicksChange(picks.map((p) => (p.id === id ? { ...p, use } : p)));
  const canEditProject = Boolean(project?.canEdit);
  const where = scope.kind === "chat" ? "this chat" : "this project";

  if (state.blocked) {
    return (
      <output className="attach__quiet">
        {state.blocked === "denied"
          ? "You no longer have access to these images."
          : scope.kind === "chat"
            ? "Images appear here once this chat is saved."
            : "This project is no longer available."}
      </output>
    );
  }
  if (state.error && state.items.length === 0) {
    return (
      <div className="asset-picker__state" role="alert">
        <span>{state.error}</span>
        <Button size="sm" variant="ghost" onClick={browser.retry}>
          Try again
        </Button>
      </div>
    );
  }
  if (state.loading && state.items.length === 0) {
    return (
      <p className="attach__quiet" aria-live="polite">
        Loading images…
      </p>
    );
  }
  if (state.items.length === 0) {
    return (
      <p className="attach__quiet">
        {query.trim()
          ? `No images in ${where} match “${query.trim()}”.`
          : scope.kind === "chat"
            ? "No images in this chat yet. Send one and it shows up here."
            : "No images in this project yet."}
      </p>
    );
  }
  return (
    <section
      className="attach__section"
      aria-label={`Images in ${where}`}
      aria-busy={state.loading}
    >
      <output className="asset-picker__notice" aria-live="polite">
        {notice ?? ""}
      </output>
      <ul className="asset-picker__rows">
        {state.items.map((asset) => {
          const pick = picks.find((p) => p.id === asset.id) ?? null;
          return (
            <AssetRow
              key={asset.id}
              api={api}
              asset={asset}
              scopeKind={scope.kind}
              pick={pick}
              onToggle={() => toggle(asset)}
              onUse={(use) => setUse(asset.id, use)}
              actions={
                scope.kind === "chat" && project && canEditProject ? (
                  <PromoteButton
                    api={api}
                    asset={asset}
                    project={project}
                    onDone={() => setNotice(`Added “${asset.label}” to “${project.name}”.`)}
                  />
                ) : scope.kind === "project" && canEditProject ? (
                  <RemoveButton
                    api={api}
                    asset={asset}
                    projectId={scope.id}
                    onDone={() => {
                      browser.drop(asset.id);
                      onPicksChange(picks.filter((p) => p.id !== asset.id));
                      setNotice(`Removed “${asset.label}” from the project.`);
                    }}
                  />
                ) : null
              }
            />
          );
        })}
      </ul>
      {state.error ? (
        <p className="asset-picker__error" role="alert">
          {state.error}
        </p>
      ) : null}
      {state.nextCursor ? (
        <Button
          size="sm"
          variant="ghost"
          className="asset-picker__more"
          disabled={state.loadingMore}
          onClick={() => void browser.loadMore()}
        >
          {state.loadingMore ? "Loading…" : "Show more"}
        </Button>
      ) : null}
    </section>
  );
}

export function AssetThumb({
  api,
  url,
  className,
}: {
  api: Pick<RantaiApi, "assetThumbnailUrl">;
  url: string | null | undefined;
  className?: string;
}) {
  const [broken, setBroken] = useState(false);
  return (
    <span className={cx("asset-thumb", className)} aria-hidden="true">
      {url && !broken ? (
        <img
          src={api.assetThumbnailUrl(url)}
          alt=""
          loading="lazy"
          onError={() => setBroken(true)}
        />
      ) : (
        <Icon name="image" size={15} />
      )}
    </span>
  );
}

function AssetRow({
  api,
  asset,
  pick,
  onToggle,
  onUse,
  actions,
  scopeKind,
}: {
  api: AssetPickerApi;
  scopeKind: AssetScope["kind"];
  asset: AssetDto;
  pick: AssetPick | null;
  onToggle: () => void;
  onUse: (use: AssetUse) => void;
  actions: ReactNode;
}) {
  const ready = asset.status === "ready";
  return (
    <li className={cx("asset-row", pick && "is-on", !ready && "is-pending")}>
      <label className="asset-row__main">
        <input
          type="checkbox"
          className="attach-row__check"
          checked={pick !== null}
          disabled={!ready && !pick}
          onChange={onToggle}
        />
        <span className="attach-row__box" aria-hidden="true">
          {pick ? <Icon name="check" size={11} /> : null}
        </span>
        <AssetThumb api={api} url={asset.thumbnailUrl} />
        <span className="asset-row__text">
          <span className="asset-row__title">{asset.label}</span>
          <span className="asset-row__meta">{assetMeta(asset)}</span>
        </span>
        {asset.origin === scopeKind ? null : (
          <span className="attach-row__kind">{originLabel(asset.origin)}</span>
        )}
      </label>
      {pick ? (
        <div className="asset-row__tools">
          <Segmented
            label={`How to use ${asset.label}`}
            className="asset-row__use"
            options={USE_OPTIONS}
            value={pick.use}
            onChange={onUse}
          />
          {actions}
        </div>
      ) : null}
    </li>
  );
}

function PromoteButton({
  api,
  asset,
  project,
  onDone,
}: {
  api: AssetPickerApi;
  asset: AssetDto;
  project: AssetProject;
  onDone: () => void;
}) {
  const [flow, state] = useApprovalFlow<AssetDto>({
    send: (confirmToken, key) =>
      api.promoteAssetToProject(project.id, { assetId: asset.id, confirmToken }, key),
    copy: {
      forbidden: "You can’t add this image to the project. Ask someone who can edit it.",
      gone: "This image or project is no longer available.",
    },
  });
  const done = state.phase === "done";
  const reported = useRef(false);
  useEffect(() => {
    if (!done || reported.current) return;
    reported.current = true;
    onDone();
  }, [done, onDone]);
  return (
    <>
      <Button
        size="sm"
        variant="ghost"
        disabled={asset.status !== "ready" || done || state.phase !== "idle"}
        onClick={flow.start}
      >
        {done ? "In project" : "Add to project"}
      </Button>
      <AssetApprovalDialog
        kind="promote"
        flow={flow}
        state={state}
        label={asset.label}
        projectName={project.name}
      />
    </>
  );
}

type RemoveState =
  | { phase: "idle" }
  | { phase: "review"; lines: string[]; busy: boolean; error: string | null };

/** Removal has no server token: it is one explicit click on what the removal will do. */
function RemoveButton({
  api,
  asset,
  projectId,
  onDone,
}: {
  api: AssetPickerApi;
  asset: AssetDto;
  projectId: string;
  onDone: () => void;
}) {
  const [state, setState] = useState<RemoveState>({ phase: "idle" });
  const base = [
    "Project members can no longer pick it.",
    "Saved artifacts that use it show it as unavailable.",
  ];
  const open = () => {
    setState({ phase: "review", lines: base, busy: false, error: null });
    // Only the uploader or an admin may read the counts; everyone else sees the general impact.
    void api.getAssetUsage(asset.id).then(
      (usage) =>
        setState((s) =>
          s.phase === "review" && !s.busy
            ? {
                ...s,
                lines: [
                  "Project members can no longer pick it.",
                  usage.affectedPrisms.length > 0
                    ? `${usage.affectedPrisms.length} saved artifact${usage.affectedPrisms.length === 1 ? "" : "s"} will show it as unavailable.`
                    : "No saved artifact uses it.",
                ],
              }
            : s,
        ),
      () => undefined,
    );
  };
  const confirm = async () => {
    if (state.phase !== "review" || state.busy) return;
    setState({ ...state, busy: true, error: null });
    try {
      await api.removeProjectAsset(projectId, asset.id);
      setState({ phase: "idle" });
      onDone();
    } catch (err) {
      const status = (err as { status?: number }).status;
      setState({
        ...state,
        busy: false,
        error:
          status === 403
            ? "You can’t remove images from this project."
            : status === 404
              ? "This image is already gone from the project."
              : "Couldn’t remove the image. Try again.",
      });
    }
  };
  return (
    <>
      <Button size="sm" variant="ghost" onClick={open}>
        Remove
      </Button>
      <AssetConfirmDialog
        open={state.phase === "review"}
        title={`Remove “${asset.label}” from the project?`}
        lines={state.phase === "review" ? state.lines : []}
        busy={state.phase === "review" && state.busy}
        error={state.phase === "review" ? state.error : null}
        confirmLabel="Remove from project"
        busyLabel="Removing…"
        danger
        onConfirm={() => void confirm()}
        onClose={() => setState({ phase: "idle" })}
      />
    </>
  );
}
