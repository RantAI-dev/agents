// The inspector's state (spec §3): a selected layer, one property group at a time, and edits that
// stay local until Save version. Saving sends allowlist operations against the version they were
// made on; a newer version, a missing approval or an invalid result stops the save and says so.

import { ApiRequestError, type PrismVersionDto, type RantaiApi } from "@rantai/api-client";
import type { SceneCheck } from "./engine";
import {
  type EditGroup,
  type EditOp,
  type Located,
  applyLocal,
  approvalsNeeded,
  groupsFor,
  locate,
  opKey,
  upsert,
} from "./inspectModel";
import type { MotionKey, MotionScene, TransformProperty } from "./scene";

export type EditProblem =
  | { kind: "newer" }
  | { kind: "approval" }
  | { kind: "invalid"; code: string; path: string }
  | { kind: "denied" }
  | { kind: "offline" };

export interface MotionEditor {
  available: boolean;
  open: boolean;
  /** The version the edits apply to; editing starts only on the latest. */
  base: number;
  onLatest: boolean;
  selected: Located | null;
  groups: EditGroup[];
  group: EditGroup;
  /** The film as it would look with the pending edits; null when there are none. */
  scene: MotionScene | null;
  ops: readonly EditOp[];
  /** The body the player shows: the edits applied, only when the engine accepts them. */
  draftBody: string | null;
  /** The engine's objection to the pending edits, shown beside them; Save waits until it clears. */
  draftProblem: Extract<SceneCheck, { ok: false }> | null;
  approvals: ReadonlySet<string>;
  needsApproval: readonly string[];
  saving: boolean;
  problem: EditProblem | null;
  toggleOpen: () => void;
  select: (layerId: string | null) => void;
  setGroup: (group: EditGroup) => void;
  setText: (text: string) => void;
  setStyle: (property: string, value: unknown) => void;
  setKeys: (property: TransformProperty, keys: MotionKey[]) => void;
  setShotDuration: (frames: number) => void;
  approve: (op: string, on: boolean) => void;
  remove: (key: string) => void;
  discard: () => void;
  save: () => Promise<void>;
  /** After a newer version appeared: show it and keep the edits to try there, explicitly. */
  moveToLatest: () => void;
}

export interface EditInputs {
  enabled: boolean;
  canEdit: boolean;
  version: number;
  latest: number;
  sceneFor: (version: number) => MotionScene | null;
  check: ((body: string) => SceneCheck) | null;
  /** Changes whenever the review's versions or engine do, so scenes are read again. */
  stamp: unknown;
}

export interface EditDeps {
  api: RantaiApi;
  prismId: string;
  announce: (message: string) => void;
  showLatest: () => void;
  saved: (version: PrismVersionDto) => void;
}

interface State {
  open: boolean;
  layerId: string | null;
  group: EditGroup | null;
  ops: EditOp[];
  base: number | null;
  approvals: Set<string>;
  saving: boolean;
  problem: EditProblem | null;
}

function problemOf(err: unknown): EditProblem {
  if (!(err instanceof ApiRequestError)) return { kind: "offline" };
  if (err.code === "prism_conflict") return { kind: "newer" };
  if (err.code === "approval_required") return { kind: "approval" };
  if (err.code === "motion_invalid") {
    const code = typeof err.details.code === "string" ? err.details.code : "motion_invalid";
    const path = typeof err.details.path === "string" ? err.details.path : "";
    return { kind: "invalid", code, path };
  }
  if (err.status === 401 || err.status === 403 || err.status === 404) return { kind: "denied" };
  return { kind: "offline" };
}

const CLOSED: State = {
  open: false,
  layerId: null,
  group: null,
  ops: [],
  base: null,
  approvals: new Set(),
  saving: false,
  problem: null,
};

export function createEditStore(depsOf: () => EditDeps, initial: EditInputs) {
  let s: State = CLOSED;
  let inputs = initial;
  let snapshot: MotionEditor | null = null;
  const listeners = new Set<() => void>();
  const deps = depsOf;

  const set = (patch: Partial<State>) => {
    s = { ...s, ...patch };
    snapshot = null;
    for (const l of [...listeners]) l();
  };
  const base = () => s.base ?? inputs.latest;
  const baseScene = () => inputs.sceneFor(base());
  const draft = () => {
    const scene = baseScene();
    return scene && s.ops.length > 0 ? applyLocal(scene, s.ops) : null;
  };
  const shown = () => draft() ?? baseScene();
  const located = () => {
    const scene = shown();
    return scene && s.layerId ? locate(scene, s.layerId) : null;
  };

  const edit = (op: EditOp) => {
    if (!s.open || inputs.version !== base()) return;
    // A field set back to what the version has is no longer an edit.
    const original = baseScene();
    const without = s.ops.filter((o) => opKey(o) !== opKey(op));
    const same =
      original &&
      JSON.stringify(applyLocal(original, without)) ===
        JSON.stringify(applyLocal(original, [...without, op]));
    set({ ops: same ? without : upsert(s.ops, op), problem: null, base: base() });
  };
  const layerOp = () => {
    const at = located();
    return at ? { sceneId: at.shot.id, layerId: at.layer.id } : null;
  };

  const save = async () => {
    if (s.saving || s.ops.length === 0) return;
    const needed = approvalsNeeded(s.ops);
    if (needed.some((n) => !s.approvals.has(n))) {
      set({ problem: { kind: "approval" } });
      return;
    }
    set({ saving: true, problem: null });
    try {
      const version = await deps().api.createPrismVersion(deps().prismId, {
        expectedBaseVersion: base(),
        operations: s.ops,
        ...(needed.length ? { approvedOperations: needed } : {}),
      });
      set({ ...CLOSED, open: true, layerId: s.layerId, group: s.group });
      deps().saved(version);
      deps().announce(`Saved v${version.version}.`);
    } catch (err) {
      set({ saving: false, problem: problemOf(err) });
    }
  };

  const actions = {
    toggleOpen: () => set({ open: !s.open, problem: null }),
    select: (layerId: string | null) => set({ layerId, group: null, open: true }),
    setGroup: (group: EditGroup) => set({ group }),
    setText: (text: string) => {
      const at = layerOp();
      if (at) edit({ op: "replaceText", ...at, text });
    },
    setStyle: (property: string, value: unknown) => {
      const at = layerOp();
      if (at) edit({ op: "setStyle", ...at, property, value });
    },
    setKeys: (property: TransformProperty, keys: MotionKey[]) => {
      const at = layerOp();
      if (at) edit({ op: "replaceKeys", ...at, property, keys });
    },
    setShotDuration: (durationFrames: number) => {
      const at = located();
      if (at) edit({ op: "setShotDuration", sceneId: at.shot.id, durationFrames });
    },
    approve: (op: string, on: boolean) => {
      const approvals = new Set(s.approvals);
      if (on) approvals.add(op);
      else approvals.delete(op);
      set({ approvals, problem: s.problem?.kind === "approval" ? null : s.problem });
    },
    remove: (key: string) => {
      const ops = s.ops.filter((o) => opKey(o) !== key);
      set({ ops, problem: null, ...(ops.length ? {} : { base: null }) });
    },
    discard: () => {
      set({ ops: [], approvals: new Set(), problem: null, base: null });
      deps().announce("Edits discarded. The film is unchanged.");
    },
    save,
    moveToLatest: () => {
      // The edits wait for the person to look at them on the newer cut and save again.
      set({ base: null, problem: null });
      deps().showLatest();
    },
  };

  function build(): MotionEditor {
    const d = draft();
    const body = d ? JSON.stringify(d) : null;
    const checked = body && inputs.check ? inputs.check(body) : null;
    const at = located();
    const groups = at ? groupsFor(at.layer) : [];
    const group = s.group && groups.includes(s.group) ? s.group : (groups[0] ?? "shot");
    const onBase = inputs.version === base();
    return {
      ...actions,
      available: inputs.enabled && inputs.canEdit,
      open: s.open,
      base: base(),
      onLatest: inputs.version === inputs.latest,
      selected: at,
      groups,
      group,
      scene: d,
      ops: s.ops,
      draftBody: onBase && checked?.ok ? body : null,
      draftProblem: checked && !checked.ok ? checked : null,
      approvals: s.approvals,
      needsApproval: approvalsNeeded(s.ops),
      saving: s.saving,
      problem: s.problem,
    };
  }

  return {
    getSnapshot: () => {
      snapshot ??= build();
      return snapshot;
    },
    subscribe: (listener: () => void) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    sync: (next: EditInputs) => {
      const same =
        next.enabled === inputs.enabled &&
        next.canEdit === inputs.canEdit &&
        next.version === inputs.version &&
        next.latest === inputs.latest &&
        next.sceneFor === inputs.sceneFor &&
        next.check === inputs.check &&
        next.stamp === inputs.stamp;
      inputs = next;
      if (!same) snapshot = null;
    },
  };
}

export type EditStore = ReturnType<typeof createEditStore>;
