// Test-only miniature hook renderer: runs real component functions, persists hook state across
// rerenders, runs effect cleanup/setup and exposes the returned element tree to drive callbacks.

import { Fragment, type ReactElement, type ReactNode, isValidElement } from "react";
import * as React from "react";

type Deps = readonly unknown[] | undefined;
interface EffectSlot {
  kind: "effect";
  create: () => unknown;
  deps: Deps;
  ran: boolean;
  cleanup?: (() => void) | undefined;
}
interface StateSlot {
  kind: "state";
  value: unknown;
  set: (next: unknown) => void;
}
interface ReducerSlot {
  kind: "reducer";
  value: unknown;
  dispatch: (action: unknown) => void;
}
interface RefSlot {
  kind: "ref";
  ref: { current: unknown };
}
interface MemoSlot {
  kind: "memo";
  deps: Deps;
  value: unknown;
}
interface IdSlot {
  kind: "id";
  id: string;
}
type HookSlot = EffectSlot | StateSlot | ReducerSlot | RefSlot | MemoSlot | IdSlot;

interface Instance {
  slots: HookSlot[];
  index: number;
  visited: boolean;
}

interface Dispatcher {
  useState: (init: unknown) => [unknown, (next: unknown) => void];
  useReducer: (
    reducer: (state: unknown, action: unknown) => unknown,
    init: unknown,
  ) => [unknown, (action: unknown) => void];
  useRef: (init: unknown) => { current: unknown };
  useEffect: (create: () => unknown, deps?: Deps) => void;
  useLayoutEffect: (create: () => unknown, deps?: Deps) => void;
  useInsertionEffect: (create: () => unknown, deps?: Deps) => void;
  useMemo: (create: () => unknown, deps: Deps) => unknown;
  useCallback: (callback: unknown, deps: Deps) => unknown;
  useId: () => string;
  useSyncExternalStore: (
    subscribe: (cb: () => void) => () => void,
    getSnapshot: () => unknown,
  ) => unknown;
  useDebugValue: () => void;
}

const internals = (
  React as unknown as {
    __CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE?: { H: Dispatcher | null };
  }
).__CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE;

let idCounter = 0;

function depsChanged(prev: Deps, next: Deps): boolean {
  if (prev === undefined || next === undefined) return prev !== next;
  return prev.length !== next.length || prev.some((d, i) => !Object.is(d, next[i]));
}

export function createHookHarness<P>(render: (props: P) => ReactNode, initial: P) {
  if (!internals) throw new Error("React client internals unavailable");
  let props = initial;
  let tree: ReactNode = null;
  let dirty = false;
  let mounted = true;
  const instances = new Map<string, Instance>();
  let current: { inst: Instance; path: string } | null = null;

  const markDirty = () => {
    dirty = true;
  };

  const slotAt = <T extends HookSlot>(make: () => T): T => {
    if (!current) throw new Error("hook outside render");
    const inst = current.inst;
    const index = inst.index++;
    const known = inst.slots[index];
    if (!known) {
      const created = make();
      inst.slots[index] = created;
      return created;
    }
    return known as T;
  };

  const makeDispatcher = (path: string): Dispatcher => {
    const inst = instances.get(path);
    if (!inst) throw new Error("instance missing");
    const hook = (): Instance => {
      if (!current) throw new Error("hook outside render");
      return current.inst;
    };
    const pushEffect = (create: () => unknown, deps: Deps) => {
      const target = hook();
      const index = target.index++;
      const existing = target.slots[index];
      if (!existing) {
        target.slots[index] = { kind: "effect", create, deps, ran: false };
        return;
      }
      if (existing.kind !== "effect") throw new Error("hook kind changed");
      if (depsChanged(existing.deps, deps)) {
        existing.create = create;
        existing.deps = deps;
        existing.ran = false;
      }
    };
    return {
      useState(init) {
        const target = hook();
        const index = target.index++;
        let slot = target.slots[index];
        if (!slot) {
          const value = typeof init === "function" ? (init as () => unknown)() : init;
          const created: StateSlot = {
            kind: "state",
            value,
            set: () => undefined,
          };
          created.set = (next: unknown) => {
            const nextValue =
              typeof next === "function"
                ? (next as (prev: unknown) => unknown)(created.value)
                : next;
            if (Object.is(nextValue, created.value)) return;
            created.value = nextValue;
            markDirty();
          };
          slot = created;
          target.slots[index] = slot;
        }
        if (slot.kind !== "state") throw new Error("hook kind changed");
        return [slot.value, slot.set];
      },
      useReducer(reducer, init) {
        const target = hook();
        const index = target.index++;
        let slot = target.slots[index];
        if (!slot) {
          const created: ReducerSlot = {
            kind: "reducer",
            value: init,
            dispatch: () => undefined,
          };
          created.dispatch = (action: unknown) => {
            const next = reducer(created.value, action);
            if (Object.is(next, created.value)) return;
            created.value = next;
            markDirty();
          };
          slot = created;
          target.slots[index] = slot;
        }
        if (slot.kind !== "reducer") throw new Error("hook kind changed");
        return [slot.value, slot.dispatch];
      },
      useRef(init) {
        const slot = slotAt<RefSlot>(() => ({ kind: "ref", ref: { current: init } }));
        return slot.ref;
      },
      useEffect: pushEffect,
      useLayoutEffect: pushEffect,
      useInsertionEffect: pushEffect,
      useMemo(create, deps) {
        const target = hook();
        const index = target.index++;
        const known = target.slots[index];
        if (!known) {
          const value = create();
          target.slots[index] = { kind: "memo", deps, value };
          return value;
        }
        if (known.kind !== "memo") throw new Error("hook kind changed");
        if (depsChanged(known.deps, deps)) {
          known.value = create();
          known.deps = deps;
        }
        return known.value;
      },
      useCallback(callback, deps) {
        return (this.useMemo as unknown as (c: () => unknown, d: Deps) => unknown)(
          () => callback,
          deps,
        );
      },
      useId() {
        const slot = slotAt<IdSlot>(() => ({ kind: "id", id: `h${++idCounter}` }));
        return slot.id;
      },
      useSyncExternalStore(subscribe, getSnapshot) {
        const value = getSnapshot();
        const target = hook();
        const index = target.index++;
        const existing = target.slots[index];
        const create = () => subscribe(markDirty);
        if (!existing) {
          target.slots[index] = {
            kind: "effect",
            create,
            deps: [subscribe],
            ran: false,
          };
        } else if (existing.kind !== "effect") throw new Error("hook kind changed");
        else if (depsChanged(existing.deps, [subscribe])) {
          existing.create = create;
          existing.deps = [subscribe];
          existing.ran = false;
        }
        return value;
      },
      useDebugValue() {
        return undefined;
      },
    };
  };

  const renderNode = (node: ReactNode, path: string): ReactNode => {
    if (Array.isArray(node)) return node.map((child, i) => renderNode(child, `${path}.${i}`));
    if (!isValidElement(node)) return node;
    const el = node as ReactElement<Record<string, unknown>>;
    if (el.type === Fragment) return renderNode(el.props.children as ReactNode, `${path}.f`);
    if (typeof el.type === "function") {
      const key = `${path}:${String(el.key ?? "")}`;
      let inst = instances.get(key);
      if (!inst) {
        inst = { slots: [], index: 0, visited: false };
        instances.set(key, inst);
      }
      inst.index = 0;
      inst.visited = true;
      current = { inst, path: key };
      internals.H = makeDispatcher(key);
      let out: ReactNode;
      try {
        out = (el.type as (props: P) => ReactNode)(el.props as P);
      } finally {
        internals.H = null;
        current = null;
      }
      return renderNode(out, `${key}.r`);
    }
    const children = el.props.children as ReactNode;
    if (children === undefined) return el;
    const cloned = React.cloneElement(el, {}, renderNode(children, `${path}.c`));
    return cloned;
  };

  const runEffects = () => {
    for (const inst of instances.values()) {
      if (!inst.visited) continue;
      for (const slot of inst.slots) {
        if (slot.kind !== "effect" || slot.ran) continue;
        slot.cleanup?.();
        const cleanup = slot.create();
        slot.cleanup = typeof cleanup === "function" ? (cleanup as () => void) : undefined;
        slot.ran = true;
      }
    }
  };

  const cleanupGone = () => {
    for (const [key, inst] of [...instances]) {
      if (inst.visited) continue;
      for (const slot of inst.slots) {
        if (slot.kind === "effect") slot.cleanup?.();
      }
      instances.delete(key);
    }
  };

  const flushSync = () => {
    if (!mounted) return;
    for (let round = 0; round < 30; round++) {
      dirty = false;
      for (const inst of instances.values()) inst.visited = false;
      tree = renderNode(
        React.createElement(
          render as unknown as (p: Record<string, unknown>) => ReactElement,
          props as Record<string, unknown>,
        ),
        "0",
      );
      cleanupGone();
      runEffects();
      if (!dirty) return;
    }
    throw new Error("hook harness did not settle");
  };

  flushSync();
  return {
    get tree() {
      return tree;
    },
    rerender(next: P) {
      props = next;
      flushSync();
    },
    async flush() {
      for (let i = 0; i < 4; i++) {
        await new Promise((r) => setTimeout(r, 0));
        if (dirty) flushSync();
      }
    },
    unmount() {
      mounted = false;
      for (const inst of instances.values()) {
        for (const slot of inst.slots) {
          if (slot.kind === "effect") slot.cleanup?.();
        }
      }
      instances.clear();
    },
  };
}

export function findElement<T extends { type: unknown }>(
  tree: ReactNode,
  predicate: (el: ReactElement<Record<string, unknown>>) => boolean,
): ReactElement<Record<string, unknown>> | null {
  if (Array.isArray(tree)) {
    for (const child of tree) {
      const found = findElement(child as ReactNode, predicate);
      if (found) return found;
    }
    return null;
  }
  if (!isValidElement(tree)) return null;
  const el = tree as ReactElement<Record<string, unknown>>;
  if (typeof el.type !== "function" && predicate(el)) return el;
  const children = el.props.children as ReactNode;
  if (children === undefined) return null;
  return findElement(children, predicate);
}

export type { ReactElement };
