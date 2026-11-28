//! Minimal state holder shared by the screen controllers; a React view binds it with
//! `useSyncExternalStore(controller.subscribe, () => controller.state)`.

export type Listener<S> = (state: S) => void;

/** Something that holds per-account data and must forget it on account switch or sign-out. */
export interface AccountScoped {
  reset(): void;
}

export class Observable<S> {
  private value: S;
  private readonly listeners = new Set<Listener<S>>();

  constructor(initial: S) {
    this.value = initial;
  }

  get state(): S {
    return this.value;
  }

  readonly subscribe = (listener: Listener<S>): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  protected set(next: S): void {
    this.value = next;
    for (const listener of this.listeners) listener(next);
  }

  protected patch(partial: Partial<S>): void {
    this.set({ ...this.value, ...partial });
  }
}
