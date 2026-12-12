import type { RantaiApi } from "@rantai/api-client";

type OffApi = Pick<RantaiApi, "listOffAgents" | "turnAgentOff" | "turnAgentOn">;

/** What the switches show. `ids` is `null` until the person's choices are known. */
export interface OffState {
  ids: ReadonlySet<string> | null;
  /** The agent whose last change was not saved. */
  failedId: string | null;
}

export function changed(ids: ReadonlySet<string>, id: string, off: boolean): ReadonlySet<string> {
  const next = new Set(ids);
  if (off) next.add(id);
  else next.delete(id);
  return next;
}

/**
 * The agents a person turned off. A change shows at once, but an agent has one write on its way
 * at a time: two that overtake each other would leave the server on the older choice.
 */
export class OffAgentsStore {
  #state: OffState = { ids: null, failedId: null };
  /** What the server last said it holds. */
  #saved: ReadonlySet<string> = new Set();
  #saving = new Set<string>();
  /** Counts changes, so a list read before one is not shown over it. */
  #changes = 0;
  #listeners = new Set<() => void>();

  constructor(private readonly api: OffApi) {}

  get = (): OffState => this.#state;

  subscribe = (listener: () => void) => {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  };

  /** Reads the list again; `false` when it could not be read. */
  load = async (): Promise<boolean> => {
    const changes = this.#changes;
    try {
      const { agentIds } = await this.api.listOffAgents();
      if (changes === this.#changes && this.#saving.size === 0) {
        this.#saved = new Set(agentIds);
        this.#show({ ids: this.#saved });
      }
      return true;
    } catch {
      return false;
    }
  };

  set = (id: string, off: boolean): void => {
    if (!this.#state.ids) return;
    this.#changes += 1;
    this.#show({ ids: changed(this.#state.ids, id, off), failedId: null });
    if (!this.#saving.has(id)) void this.#save(id);
  };

  #wanted = (id: string) => this.#state.ids?.has(id) === true;

  async #save(id: string) {
    this.#saving.add(id);
    while (this.#wanted(id) !== this.#saved.has(id)) {
      const off = this.#wanted(id);
      try {
        await (off ? this.api.turnAgentOff(id) : this.api.turnAgentOn(id));
        this.#saved = changed(this.#saved, id, off);
      } catch {
        // A lost reply does not say whether the change was kept, so the server is asked.
        const held = await this.api.listOffAgents().then(
          (r) => r.agentIds.includes(id),
          () => this.#saved.has(id),
        );
        this.#saved = changed(this.#saved, id, held);
        const kept = held === this.#wanted(id);
        this.#show({
          ids: changed(this.#state.ids ?? this.#saved, id, held),
          failedId: kept ? this.#state.failedId : id,
        });
        break;
      }
    }
    this.#saving.delete(id);
  }

  #show(next: Partial<OffState>) {
    this.#state = { ...this.#state, ...next };
    for (const listener of this.#listeners) listener();
  }
}
