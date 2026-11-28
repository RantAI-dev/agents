//! Server origin normalization. Every credential, cursor, and push registration on mobile is keyed
//! by the normalized origin, so `https://cloud.rantai.id` and `https://agents.company.corp` never
//! share state.

export type ServerOrigin = string & { readonly __brand: "ServerOrigin" };

export class InvalidOriginError extends Error {
  override readonly name = "InvalidOriginError";
}

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "[::1]"]);

export function isLoopbackHost(hostname: string): boolean {
  return LOOPBACK_HOSTS.has(hostname);
}

/**
 * Accepts `https://host[:port][/]` only (plain `http:` solely for loopback dev servers).
 * Paths, query strings, fragments, and embedded credentials are rejected rather than stripped,
 * so a mistyped server URL fails loudly instead of silently aliasing another server.
 */
export function normalizeServerOrigin(input: string): ServerOrigin {
  let url: URL;
  try {
    url = new URL(input.trim());
  } catch {
    throw new InvalidOriginError("server URL is not a valid absolute URL");
  }
  if (url.protocol !== "https:" && !(url.protocol === "http:" && isLoopbackHost(url.hostname))) {
    throw new InvalidOriginError("server URL must use https");
  }
  if (url.username !== "" || url.password !== "") {
    throw new InvalidOriginError("server URL must not embed credentials");
  }
  if ((url.pathname !== "/" && url.pathname !== "") || url.search !== "" || url.hash !== "") {
    throw new InvalidOriginError("server URL must be a bare origin");
  }
  return url.origin as ServerOrigin;
}

/**
 * Maps an origin onto the `[A-Za-z0-9._-]` alphabet `expo-secure-store` accepts for keys.
 * Hex keeps the mapping injective, so two distinct origins can never collide on one key.
 */
export function originStorageSuffix(origin: ServerOrigin): string {
  let hex = "";
  for (const byte of new TextEncoder().encode(origin)) {
    hex += byte.toString(16).padStart(2, "0");
  }
  return hex;
}
