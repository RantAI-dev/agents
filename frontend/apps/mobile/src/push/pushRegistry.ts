//! Push device registration bound to one bearer session (`push_devices.user_session_id`).
//!
//! Account switch and sign-out deactivate the previous session's device before anything else
//! happens, and all transitions are serialized, so two sessions are never registered at once.
//! Notification payloads carry opaque IDs only; anything that could be message text or PII is
//! rejected, and payloads addressed to a device other than the current one are dropped.

import type { ServerOrigin } from "../session/origin";

export type PushProvider = "apns" | "fcm";

export interface DevicePushToken {
  readonly provider: PushProvider;
  readonly token: string;
}

/** Bound to `expo-notifications` `getDevicePushTokenAsync` (native APNs/FCM, no Expo relay). */
export interface PushTokenAdapter {
  getDevicePushToken(): Promise<DevicePushToken | null>;
}

/** `POST /v1/push-devices` and `DELETE /v1/push-devices/{id}` on the session's own origin. */
export interface PushDeviceApi {
  register(input: {
    readonly origin: ServerOrigin;
    readonly sessionId: string;
    readonly device: DevicePushToken;
  }): Promise<{ readonly deviceId: string }>;
  deactivate(input: { readonly origin: ServerOrigin; readonly deviceId: string }): Promise<void>;
}

export interface PushSession {
  readonly origin: ServerOrigin;
  readonly sessionId: string;
  readonly isIncognito: boolean;
}

export interface PushRegistration {
  readonly origin: ServerOrigin;
  readonly sessionId: string;
  readonly deviceId: string;
}

export type RegistrationOutcome =
  | { readonly kind: "registered"; readonly registration: PushRegistration }
  | { readonly kind: "suppressed_incognito" }
  | { readonly kind: "no_token" }
  | { readonly kind: "cleared" };

export class PushRegistry {
  private current: PushRegistration | null = null;
  private incognito = false;
  /** Deactivations the server has not acknowledged yet; retried before every later change. */
  private readonly orphaned: PushRegistration[] = [];
  private queue: Promise<unknown> = Promise.resolve();

  constructor(
    private readonly tokens: PushTokenAdapter,
    private readonly api: PushDeviceApi,
  ) {}

  get registration(): PushRegistration | null {
    return this.current;
  }

  get pendingDeactivations(): readonly PushRegistration[] {
    return [...this.orphaned];
  }

  /** Sign-in or account switch. The previous session's device is torn down first. */
  switchSession(next: PushSession): Promise<RegistrationOutcome> {
    return this.serialize(async () => {
      await this.detach();
      this.incognito = next.isIncognito;
      if (next.isIncognito) return { kind: "suppressed_incognito" };
      const device = await this.tokens.getDevicePushToken();
      if (device === null) return { kind: "no_token" };
      const { deviceId } = await this.api.register({
        origin: next.origin,
        sessionId: next.sessionId,
        device,
      });
      const registration = Object.freeze({
        origin: next.origin,
        sessionId: next.sessionId,
        deviceId,
      });
      this.current = registration;
      return { kind: "registered", registration };
    });
  }

  signOut(): Promise<RegistrationOutcome> {
    return this.serialize(async () => {
      await this.detach();
      return { kind: "cleared" };
    });
  }

  /** Incognito suppresses display immediately; registration follows on the next switch. */
  setIncognito(isIncognito: boolean): void {
    this.incognito = isIncognito;
  }

  /** Parses a received payload and decides whether it may be shown for the current session. */
  accept(raw: unknown): NotificationPayload | null {
    if (this.incognito || this.current === null) return null;
    const parsed = parseNotificationPayload(raw);
    if (!parsed.ok) return null;
    if (parsed.payload.deviceId !== this.current.deviceId) return null;
    return parsed.payload;
  }

  private async detach(): Promise<void> {
    const previous = this.current;
    // Local state is cleared before the network call so no payload is accepted mid-switch.
    this.current = null;
    if (previous !== null) this.orphaned.push(previous);
    while (this.orphaned.length > 0) {
      const head = this.orphaned[0];
      if (head === undefined) break;
      try {
        await this.api.deactivate({ origin: head.origin, deviceId: head.deviceId });
      } catch {
        // Kept for retry; the server also prunes the device when the session family is revoked.
        return;
      }
      this.orphaned.shift();
    }
  }

  private serialize<T>(task: () => Promise<T>): Promise<T> {
    const run = this.queue.then(task, task);
    this.queue = run.catch(() => undefined);
    return run;
  }
}

export const NOTIFICATION_KINDS = [
  "run_completed",
  "run_failed",
  "approval_requested",
  "mention",
  "share_received",
] as const;

export type NotificationKind = (typeof NOTIFICATION_KINDS)[number];

export interface NotificationPayload {
  readonly v: 1;
  readonly kind: NotificationKind;
  readonly deviceId: string;
  readonly tenantId: string;
  readonly conversationId?: string;
  readonly runId?: string;
  readonly messageId?: string;
  readonly prismId?: string;
}

export type PayloadRejection =
  | "not_object"
  | "unknown_field"
  | "bad_version"
  | "bad_kind"
  | "bad_id"
  | "missing_field";

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const REQUIRED_IDS = ["deviceId", "tenantId"] as const;
const OPTIONAL_IDS = ["conversationId", "runId", "messageId", "prismId"] as const;
const ALLOWED = new Set<string>(["v", "kind", ...REQUIRED_IDS, ...OPTIONAL_IDS]);

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isKind(value: unknown): value is NotificationKind {
  return typeof value === "string" && (NOTIFICATION_KINDS as readonly string[]).includes(value);
}

/**
 * Accepts only `{ v: 1, kind, deviceId, tenantId, ...optional IDs }` where every ID is a
 * lowercase UUID. Any other key (`title`, `body`, `text`, `email`, ...) rejects the whole payload.
 */
export function parseNotificationPayload(
  raw: unknown,
): { ok: true; payload: NotificationPayload } | { ok: false; reason: PayloadRejection } {
  if (!isRecord(raw)) return { ok: false, reason: "not_object" };
  for (const key of Object.keys(raw)) {
    if (!ALLOWED.has(key)) return { ok: false, reason: "unknown_field" };
  }
  if (raw.v !== 1) return { ok: false, reason: "bad_version" };
  if (!isKind(raw.kind)) return { ok: false, reason: "bad_kind" };
  const ids: Record<string, string> = {};
  for (const key of REQUIRED_IDS) {
    const value = raw[key];
    if (value === undefined) return { ok: false, reason: "missing_field" };
    if (typeof value !== "string" || !UUID_RE.test(value)) return { ok: false, reason: "bad_id" };
    ids[key] = value;
  }
  for (const key of OPTIONAL_IDS) {
    const value = raw[key];
    if (value === undefined) continue;
    if (typeof value !== "string" || !UUID_RE.test(value)) return { ok: false, reason: "bad_id" };
    ids[key] = value;
  }
  const deviceId = ids.deviceId;
  const tenantId = ids.tenantId;
  if (deviceId === undefined || tenantId === undefined) {
    return { ok: false, reason: "missing_field" };
  }
  const payload: NotificationPayload = {
    v: 1,
    kind: raw.kind,
    deviceId,
    tenantId,
    ...(ids.conversationId !== undefined ? { conversationId: ids.conversationId } : {}),
    ...(ids.runId !== undefined ? { runId: ids.runId } : {}),
    ...(ids.messageId !== undefined ? { messageId: ids.messageId } : {}),
    ...(ids.prismId !== undefined ? { prismId: ids.prismId } : {}),
  };
  return { ok: true, payload: Object.freeze(payload) };
}
