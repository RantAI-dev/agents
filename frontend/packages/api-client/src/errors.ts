// Maps the `{ "error": { code, message, requestId } }` envelope (and transport failures) to one
// typed error so callers branch on `code`, never on raw upstream text.

import { ERROR_CODES, type ErrorCode } from "@rantai/contracts";

/** Registry codes plus two client-side outcomes the server never sends. */
export type ApiErrorCode = ErrorCode | "network_error" | "unknown";

export interface FieldErrorDetail {
  field: string;
  code: string;
  message: string;
}

export class ApiRequestError extends Error {
  readonly status: number;
  readonly code: ApiErrorCode;
  /**
   * The envelope's `code` exactly as sent, even when this client's registry doesn't know it yet
   * (then `code` falls back to the status's generic code).
   */
  readonly serverCode: string | null;
  readonly requestId: string | null;
  readonly fieldErrors: readonly FieldErrorDetail[];
  /** The envelope's `details` object, when the code documents one. */
  readonly details: Readonly<Record<string, unknown>>;
  /** The server's `Retry-After`, in milliseconds, when it sent one (quota and rate limits). */
  readonly retryAfterMs: number | null;

  constructor(init: {
    status: number;
    code: ApiErrorCode;
    message: string;
    serverCode?: string | null;
    requestId?: string | null;
    fieldErrors?: readonly FieldErrorDetail[];
    details?: Readonly<Record<string, unknown>>;
    retryAfterMs?: number | null;
  }) {
    super(init.message);
    this.name = "ApiRequestError";
    this.status = init.status;
    this.code = init.code;
    this.serverCode = init.serverCode ?? null;
    this.requestId = init.requestId ?? null;
    this.fieldErrors = init.fieldErrors ?? [];
    this.details = init.details ?? {};
    this.retryAfterMs = init.retryAfterMs ?? null;
  }

  get isUnauthenticated(): boolean {
    return this.status === 401;
  }

  get isForbidden(): boolean {
    return this.status === 403;
  }

  /** What is wrong with the one thing that was sent, when the server says so. */
  get detail(): string {
    return this.fieldErrors[0]?.message || this.message;
  }

  get isNetwork(): boolean {
    return this.code === "network_error";
  }
}

export const NETWORK_ERROR_MESSAGE = "We couldn't reach the server. Check your connection.";

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isKnownCode(code: string): code is ErrorCode {
  return Object.hasOwn(ERROR_CODES, code);
}

function codeForStatus(status: number): ApiErrorCode {
  for (const [code, meta] of Object.entries(ERROR_CODES)) {
    if (meta.status === status && isKnownCode(code)) return code;
  }
  return "unknown";
}

function fieldErrorsOf(value: unknown): FieldErrorDetail[] {
  if (!Array.isArray(value)) return [];
  return value.filter(isRecord).map((e) => ({
    field: typeof e.field === "string" ? e.field : "",
    code: typeof e.code === "string" ? e.code : "",
    message: typeof e.message === "string" ? e.message : "",
  }));
}

/** `Retry-After` as delay-seconds; the HTTP-date form is not sent by this API. */
function retryAfterOf(headers: Headers | undefined): number | null {
  const raw = headers?.get("Retry-After");
  if (!raw || !/^\d+$/.test(raw.trim())) return null;
  return Number(raw.trim()) * 1000;
}

/** Builds an `ApiRequestError` from a non-2xx status and its (possibly empty) parsed body. */
export function errorFromEnvelope(
  status: number,
  body: unknown,
  headers?: Headers,
): ApiRequestError {
  const inner = isRecord(body) && isRecord(body.error) ? body.error : null;
  const rawCode = inner && typeof inner.code === "string" ? inner.code : null;
  const code: ApiErrorCode = rawCode && isKnownCode(rawCode) ? rawCode : codeForStatus(status);
  const fallback = code in ERROR_CODES ? ERROR_CODES[code as ErrorCode].message : "Request failed.";
  const message = inner && typeof inner.message === "string" ? inner.message : fallback;
  const requestId = inner && typeof inner.requestId === "string" ? inner.requestId : null;
  return new ApiRequestError({
    status,
    code,
    message,
    serverCode: rawCode,
    requestId,
    fieldErrors: fieldErrorsOf(inner?.errors),
    ...(inner && isRecord(inner.details) ? { details: inner.details } : {}),
    retryAfterMs: retryAfterOf(headers),
  });
}

export function networkError(): ApiRequestError {
  return new ApiRequestError({ status: 0, code: "network_error", message: NETWORK_ERROR_MESSAGE });
}

/** Reads a failed response body without throwing; empty or non-JSON bodies become `null`. */
export async function errorFromResponse(res: Response): Promise<ApiRequestError> {
  let body: unknown = null;
  try {
    const text = await res.text();
    body = text ? JSON.parse(text) : null;
  } catch {
    body = null;
  }
  return errorFromEnvelope(res.status, body, res.headers);
}
