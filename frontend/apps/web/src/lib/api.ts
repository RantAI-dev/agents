import {
  type FetchLike,
  type RantaiApi,
  createApiClient,
  createRantaiApi,
} from "@rantai/api-client";
import type { components } from "@rantai/contracts";
import { useEffect, useState } from "react";

export type Edition = components["schemas"]["Edition"];
export type HealthResponse = components["schemas"]["HealthResponse"];

export const apiClient = createApiClient({
  baseUrl: "",
  fetch: (input, init) => globalThis.fetch(input, init),
  includeCredentials: true,
});

export type ApiClient = typeof apiClient;

/** Same-origin cookie transport: Vite proxies `/v1` in dev, `agents-server` serves the SPA in prod. */
export const api: RantaiApi = createRantaiApi({
  baseUrl: "",
  fetch: (input, init) => globalThis.fetch(input, init),
  includeCredentials: true,
});

export type { RantaiApi };

/** A cookie-mode typed API against an injected fetch (tests, previews). */
export function apiWithFetch(fetch: FetchLike): RantaiApi {
  return createRantaiApi({ baseUrl: "http://localhost", fetch, includeCredentials: true });
}

export type HealthState =
  | { kind: "loading" }
  | { kind: "online"; health: HealthResponse }
  | { kind: "offline" };

export async function fetchHealth(client: ApiClient): Promise<HealthState> {
  try {
    const res = await client.GET("/v1/health");
    return res.data ? { kind: "online", health: res.data } : { kind: "offline" };
  } catch {
    return { kind: "offline" };
  }
}

/** Builds a client against an injected fetch (tests, previews). */
export function clientWithFetch(fetch: FetchLike): ApiClient {
  return createApiClient({ baseUrl: "http://localhost", fetch });
}

export function useHealth(client: ApiClient = apiClient): HealthState {
  const [state, setState] = useState<HealthState>({ kind: "loading" });
  useEffect(() => {
    let active = true;
    void fetchHealth(client).then((next) => {
      if (active) setState(next);
    });
    return () => {
      active = false;
    };
  }, [client]);
  return state;
}

/** Null until the server answers, so edition-specific UI never guesses. */
export function editionOf(state: HealthState): Edition | null {
  return state.kind === "online" ? state.health.edition : null;
}

export function editionLabel(edition: Edition | null): string {
  if (edition === "onprem") return "On-Premise";
  if (edition === "cloud") return "Cloud";
  return "Unknown edition";
}
