import type { McpConnectionDto, McpServerDto, McpTestResponse } from "@rantai/api-client";
import { Badge, Button, Icon, Modal, SelectMenu } from "@rantai/ui";
import { type FormEvent, useCallback, useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";
import { humanizeEnum, navigateExternalUrl } from "./tools";

export interface McpAuthPanelProps {
  api: RantaiApi;
  server: McpServerDto;
  hint?: string | null | undefined;
  onChanged?: (() => void) | undefined;
}

export interface McpConnectionModalProps extends McpAuthPanelProps {
  onClose: () => void;
}

const ADVANCED_KINDS = [
  { value: "api_key", label: "API key header" },
  { value: "custom_headers", label: "Custom headers" },
  { value: "oauth2", label: "Manual OAuth 2.1 URLs" },
  { value: "none", label: "No authentication" },
] as const;

type AdvancedKind = (typeof ADVANCED_KINDS)[number]["value"];

interface HeaderRow {
  id: number;
  name: string;
  value: string;
}

function statusTone(status: string): "success" | "warning" | "danger" | "neutral" {
  switch (status) {
    case "connected":
      return "success";
    case "needs_reauth":
    case "pending":
      return "warning";
    case "revoked":
    case "error":
      return "danger";
    default:
      return "neutral";
  }
}

/** Reusable inline authentication workspace (used inside McpServerDetail and McpConnectionModal). */
export function McpAuthPanel({ api, server, hint = null, onChanged }: McpAuthPanelProps) {
  const [conn, setConn] = useState<McpConnectionDto | null>(null);
  const [loading, setLoading] = useState(true);
  const [bearerToken, setBearerToken] = useState("");
  const [advKind, setAdvKind] = useState<AdvancedKind>("api_key");
  const [apiKeyHeader, setApiKeyHeader] = useState("X-API-Key");
  const [apiKey, setApiKey] = useState("");
  const [headers, setHeaders] = useState<HeaderRow[]>([{ id: 1, name: "", value: "" }]);
  const [oauthAuthorizeUrl, setOauthAuthorizeUrl] = useState("");
  const [oauthTokenUrl, setOauthTokenUrl] = useState("");
  const [oauthClientId, setOauthClientId] = useState("");
  const [oauthScopes, setOauthScopes] = useState("");
  const [busy, setBusy] = useState(false);
  const [oauthLoading, setOauthLoading] = useState(false);
  const [testing, setTesting] = useState(false);
  const [confirmDisconnect, setConfirmDisconnect] = useState(false);
  const [testResult, setTestResult] = useState<McpTestResponse | null>(null);
  const [notice, setNotice] = useState<string | null>(hint);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const data = await api.getMcpConnection(server.id);
      setConn(data);
      if (data.oauthClientId) setOauthClientId(data.oauthClientId);
      setError(null);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setLoading(false);
    }
  }, [api, server.id]);

  useEffect(() => {
    void load();
  }, [load]);

  const startAutoOAuth = async () => {
    setOauthLoading(true);
    setError(null);
    setNotice(null);
    try {
      const res = await api.startMcpOAuth(server.id, {});
      if (res.mode === "oauth_redirect" && res.authorizeRedirectUrl) {
        if (navigateExternalUrl(res.authorizeRedirectUrl)) return;
        setError("OAuth provider returned an unsafe redirect URL.");
        return;
      }
      setNotice(
        res.message ??
          (res.reasonCode
            ? `${humanizeEnum(res.reasonCode)}: paste a personal access token or API key below.`
            : `Automatic OAuth is unavailable on ${server.name}. Paste a personal access token or API key below.`),
      );
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setOauthLoading(false);
    }
  };

  const saveQuickToken = async (event: FormEvent) => {
    event.preventDefault();
    const token = bearerToken.trim();
    if (!token) {
      setError("Paste an access token first.");
      return;
    }
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const next = await api.putMcpConnection(server.id, {
        authKind: "bearer",
        bearerToken: token,
      });
      setConn(next);
      setBearerToken("");
      try {
        await api.syncMcpServer(server.id);
        setNotice("Signed in and synced tools.");
      } catch {
        setNotice("Token encrypted and saved. Run Sync tools to verify connectivity.");
      }
      onChanged?.();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const saveAdvanced = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      if (advKind === "oauth2") {
        const scopes = oauthScopes
          .split(/[\s,]+/)
          .map((s) => s.trim())
          .filter(Boolean);
        const started = await api.startMcpOAuth(server.id, {
          authorizeUrl: oauthAuthorizeUrl.trim(),
          tokenUrl: oauthTokenUrl.trim(),
          clientId: oauthClientId.trim(),
          ...(scopes.length > 0 ? { scopes } : {}),
        });
        if (started.authorizeRedirectUrl) {
          if (navigateExternalUrl(started.authorizeRedirectUrl)) return;
          setError("OAuth provider returned an unsafe redirect URL.");
          return;
        }
        setNotice(started.message ?? "OAuth discovery returned manual token mode.");
        return;
      }
      const next = await api.putMcpConnection(server.id, {
        authKind: advKind,
        ...(advKind === "api_key"
          ? { apiKeyHeader: apiKeyHeader.trim() || "X-API-Key", apiKey: apiKey.trim() }
          : {}),
        ...(advKind === "custom_headers"
          ? {
              customHeaders: headers
                .map((h) => ({ name: h.name.trim(), value: h.value }))
                .filter((h) => h.name && h.value.trim()),
            }
          : {}),
      });
      setConn(next);
      setApiKey("");
      setHeaders([{ id: Date.now(), name: "", value: "" }]);
      setNotice("Credentials encrypted and saved.");
      onChanged?.();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const runTest = async () => {
    setTesting(true);
    setError(null);
    setTestResult(null);
    try {
      setTestResult(await api.testMcpServer(server.id));
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setTesting(false);
    }
  };

  const removeCredentials = async () => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await api.deleteMcpConnection(server.id);
      setConfirmDisconnect(false);
      await load();
      setNotice("Credentials disconnected.");
      onChanged?.();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="tl-form">
      {loading ? (
        <div className="tl-skel" aria-busy="true" aria-label="Checking connection status" />
      ) : conn?.configured ? (
        <div className="tl-banner tl-banner--ok">
          <span>
            {humanizeEnum(conn.authKind)} · {humanizeEnum(conn.status)}
            {conn.headerNames.length > 0 ? ` (${conn.headerNames.join(", ")})` : ""}
          </span>
          <Badge tone={statusTone(conn.status)} dot>
            {humanizeEnum(conn.status)}
          </Badge>
        </div>
      ) : null}

      <div className="tl-divider-section">
        <div className="tl-section__head">
          <h3 className="tl-subhead">One-click web sign-in</h3>
          <Button
            size="sm"
            variant="primary"
            disabled={busy || oauthLoading}
            icon={<Icon name="globe" size={14} />}
            onClick={() => void startAutoOAuth()}
          >
            {oauthLoading ? "Redirecting…" : `Continue with ${server.name}`}
          </Button>
        </div>
        <p className="tl-note">
          Automatically discovers OAuth 2.1 metadata, redirects you to {server.name}, and syncs
          tools when you return.
        </p>
      </div>

      <form className="tl-divider-section" onSubmit={(e) => void saveQuickToken(e)}>
        <label className="cmodal__field">
          <span className="tl-subhead">Access token / PAT</span>
          <div className="tl-token-row">
            <input
              className="cmodal__input rai-mono"
              type="password"
              autoComplete="off"
              spellCheck={false}
              aria-label="Access token"
              placeholder="Paste token (encrypted write-only)"
              value={bearerToken}
              onChange={(e) => setBearerToken(e.target.value)}
            />
            <Button size="sm" variant="secondary" type="submit" disabled={busy}>
              {busy ? "Saving…" : "Save & Sync"}
            </Button>
          </div>
        </label>
      </form>

      {notice ? (
        <output className="tl-ok" aria-live="polite">
          {notice}
        </output>
      ) : null}
      {error ? (
        <p className="tl-error" role="alert">
          {error}
        </p>
      ) : null}
      {testResult ? (
        <output className="tl-banner" aria-live="polite">
          <Badge tone={testResult.ok ? "success" : "danger"} dot>
            {testResult.ok ? "Connected" : humanizeEnum(testResult.reasonCode ?? testResult.status)}
          </Badge>
          <span className="rai-mono">
            {testResult.latencyMs}ms · {testResult.toolCount} tools
          </span>
        </output>
      ) : null}

      <div className="tl-divider-section">
        <div className="tl-form__actions tl-form__actions--split">
          <Button
            size="sm"
            variant="secondary"
            disabled={busy || testing}
            onClick={() => void runTest()}
          >
            {testing ? "Testing…" : "Test connection"}
          </Button>
          {conn?.configured ? (
            confirmDisconnect ? (
              <span className="tl-card__actions">
                <span className="tl-note">Disconnect credentials?</span>
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={busy}
                  onClick={() => setConfirmDisconnect(false)}
                >
                  Cancel
                </Button>
                <Button
                  size="sm"
                  variant="danger"
                  disabled={busy}
                  onClick={() => void removeCredentials()}
                >
                  {busy ? "Disconnecting…" : "Confirm disconnect"}
                </Button>
              </span>
            ) : (
              <Button
                size="sm"
                variant="ghost"
                disabled={busy}
                onClick={() => setConfirmDisconnect(true)}
              >
                Disconnect auth
              </Button>
            )
          ) : null}
        </div>
      </div>

      <details className="tl-disclosure">
        <summary>Advanced authentication (API key, custom headers, manual OAuth)</summary>
        <form className="tl-disclosure__body" onSubmit={(e) => void saveAdvanced(e)}>
          <div className="cmodal__field">
            <span>Method</span>
            <SelectMenu
              ariaLabel="Advanced authentication method"
              value={advKind}
              options={ADVANCED_KINDS}
              onChange={setAdvKind}
            />
          </div>

          {advKind === "api_key" ? (
            <div className="cmodal__grid2">
              <label className="cmodal__field">
                <span>Header name</span>
                <input
                  className="cmodal__input rai-mono"
                  spellCheck={false}
                  value={apiKeyHeader}
                  onChange={(e) => setApiKeyHeader(e.target.value)}
                />
              </label>
              <label className="cmodal__field">
                <span>API key</span>
                <input
                  className="cmodal__input rai-mono"
                  type="password"
                  autoComplete="off"
                  spellCheck={false}
                  value={apiKey}
                  onChange={(e) => setApiKey(e.target.value)}
                />
              </label>
            </div>
          ) : null}

          {advKind === "custom_headers" ? (
            <div className="tl-headers">
              {headers.map((row, idx) => (
                <div key={row.id} className="tl-headers__row">
                  <input
                    className="cmodal__input rai-mono"
                    spellCheck={false}
                    aria-label={`Header ${idx + 1} name`}
                    placeholder="X-Workspace-Id"
                    value={row.name}
                    onChange={(e) =>
                      setHeaders((prev) =>
                        prev.map((h) => (h.id === row.id ? { ...h, name: e.target.value } : h)),
                      )
                    }
                  />
                  <input
                    className="cmodal__input rai-mono"
                    type="password"
                    autoComplete="off"
                    spellCheck={false}
                    aria-label={`Header ${idx + 1} value`}
                    placeholder="Value"
                    value={row.value}
                    onChange={(e) =>
                      setHeaders((prev) =>
                        prev.map((h) => (h.id === row.id ? { ...h, value: e.target.value } : h)),
                      )
                    }
                  />
                  <Button
                    size="sm"
                    variant="ghost"
                    iconOnly
                    disabled={headers.length <= 1}
                    aria-label={`Remove header ${idx + 1}`}
                    icon={<Icon name="x" size={14} />}
                    onClick={() => setHeaders((prev) => prev.filter((h) => h.id !== row.id))}
                  />
                </div>
              ))}
              <Button
                size="sm"
                variant="ghost"
                icon={<Icon name="plus" size={14} />}
                onClick={() =>
                  setHeaders((prev) => [...prev, { id: Date.now(), name: "", value: "" }])
                }
              >
                Add header
              </Button>
            </div>
          ) : null}

          {advKind === "oauth2" ? (
            <div className="cmodal__grid2">
              <label className="cmodal__field">
                <span>Authorize URL</span>
                <input
                  className="cmodal__input rai-mono"
                  type="url"
                  spellCheck={false}
                  value={oauthAuthorizeUrl}
                  onChange={(e) => setOauthAuthorizeUrl(e.target.value)}
                />
              </label>
              <label className="cmodal__field">
                <span>Token URL</span>
                <input
                  className="cmodal__input rai-mono"
                  type="url"
                  spellCheck={false}
                  value={oauthTokenUrl}
                  onChange={(e) => setOauthTokenUrl(e.target.value)}
                />
              </label>
              <label className="cmodal__field">
                <span>Client ID</span>
                <input
                  className="cmodal__input rai-mono"
                  spellCheck={false}
                  value={oauthClientId}
                  onChange={(e) => setOauthClientId(e.target.value)}
                />
              </label>
              <label className="cmodal__field">
                <span>Scopes</span>
                <input
                  className="cmodal__input rai-mono"
                  spellCheck={false}
                  value={oauthScopes}
                  onChange={(e) => setOauthScopes(e.target.value)}
                />
              </label>
            </div>
          ) : null}

          <div className="tl-form__actions">
            <Button size="sm" variant="secondary" type="submit" disabled={busy}>
              {advKind === "oauth2" ? "Start OAuth" : "Save credentials"}
            </Button>
          </div>
        </form>
      </details>
    </div>
  );
}

/** Modal wrapper around McpAuthPanel for quick auth triggers. */
export function McpConnectionModal({
  api,
  server,
  hint = null,
  onClose,
  onChanged,
}: McpConnectionModalProps) {
  return (
    <Modal open onClose={onClose} title={`Connect ${server.name}`}>
      <McpAuthPanel api={api} server={server} hint={hint} onChanged={onChanged} />
    </Modal>
  );
}
