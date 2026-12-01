import type { McpConnectionDto, McpServerDto, McpTestResponse } from "@rantai/api-client";
import { Badge, Button, Icon, Modal, SelectMenu } from "@rantai/ui";
import { type FormEvent, useCallback, useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";

export interface McpConnectionModalProps {
  api: RantaiApi;
  server: McpServerDto;
  onClose: () => void;
  onChanged?: () => void;
}

const AUTH_KINDS = [
  { value: "none", label: "No auth" },
  { value: "bearer", label: "Bearer token" },
  { value: "api_key", label: "API key header" },
  { value: "custom_headers", label: "Custom headers" },
  { value: "oauth2", label: "OAuth 2.1 (PKCE)" },
] as const;

type AuthKind = (typeof AUTH_KINDS)[number]["value"];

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

/** Write-only sealed credential manager, OAuth 2.1 starter, and live connection tester. */
export function McpConnectionModal({ api, server, onClose, onChanged }: McpConnectionModalProps) {
  const [conn, setConn] = useState<McpConnectionDto | null>(null);
  const [loading, setLoading] = useState(true);
  const [authKind, setAuthKind] = useState<AuthKind>("bearer");
  const [bearerToken, setBearerToken] = useState("");
  const [apiKeyHeader, setApiKeyHeader] = useState("X-API-Key");
  const [apiKey, setApiKey] = useState("");
  const [headers, setHeaders] = useState<HeaderRow[]>([{ id: 1, name: "", value: "" }]);
  const [oauthAuthorizeUrl, setOauthAuthorizeUrl] = useState("");
  const [oauthTokenUrl, setOauthTokenUrl] = useState("");
  const [oauthClientId, setOauthClientId] = useState("");
  const [oauthScopes, setOauthScopes] = useState("");
  const [busy, setBusy] = useState(false);
  const [testing, setTesting] = useState(false);
  const [testResult, setTestResult] = useState<McpTestResponse | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const data = await api.getMcpConnection(server.id);
      setConn(data);
      if (AUTH_KINDS.some((k) => k.value === data.authKind)) {
        setAuthKind(data.authKind as AuthKind);
      }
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

  const saveCredentials = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      if (authKind === "oauth2") {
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
        window.location.assign(started.authorizeRedirectUrl);
        return;
      }
      const next = await api.putMcpConnection(server.id, {
        authKind,
        ...(authKind === "bearer" ? { bearerToken: bearerToken.trim() } : {}),
        ...(authKind === "api_key"
          ? { apiKeyHeader: apiKeyHeader.trim() || "X-API-Key", apiKey: apiKey.trim() }
          : {}),
        ...(authKind === "custom_headers"
          ? {
              customHeaders: headers
                .map((h) => ({ name: h.name.trim(), value: h.value }))
                .filter((h) => h.name && h.value.trim()),
            }
          : {}),
      });
      setConn(next);
      setBearerToken("");
      setApiKey("");
      setHeaders([{ id: Date.now(), name: "", value: "" }]);
      setNotice("Credentials encrypted and saved. Secrets are never shown again.");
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
      const res = await api.testMcpServer(server.id);
      setTestResult(res);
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
      await load();
      setNotice("Stored credentials removed.");
      onChanged?.();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const canSubmit =
    authKind === "none" ||
    (authKind === "bearer" && bearerToken.trim().length > 0) ||
    (authKind === "api_key" && apiKey.trim().length > 0) ||
    (authKind === "custom_headers" &&
      headers.some((h) => h.name.trim().length > 0 && h.value.trim().length > 0)) ||
    (authKind === "oauth2" &&
      oauthAuthorizeUrl.trim().length > 0 &&
      oauthTokenUrl.trim().length > 0 &&
      oauthClientId.trim().length > 0);

  return (
    <Modal open onClose={onClose} title={`Credentials · ${server.name}`}>
      <div className="tl-conn">
        {loading ? (
          <p className="tl-note">Loading connection status…</p>
        ) : conn ? (
          <div className="tl-conn__status">
            <Badge tone={statusTone(conn.status)} dot>
              {conn.configured ? `${conn.authKind} · ${conn.status}` : "Not configured"}
            </Badge>
            {conn.headerNames.length > 0 ? (
              <span className="tl-conn__meta rai-mono">Headers: {conn.headerNames.join(", ")}</span>
            ) : null}
            {conn.oauthExpiresAt ? (
              <span className="tl-conn__meta">
                Expires {conn.oauthExpiresAt.replace("T", " ").slice(0, 16)}
              </span>
            ) : null}
          </div>
        ) : null}

        <form className="cmodal" onSubmit={(e) => void saveCredentials(e)}>
          <div className="cmodal__field">
            <span>Authentication method</span>
            <SelectMenu
              ariaLabel="Authentication method"
              value={authKind}
              options={AUTH_KINDS}
              onChange={(val) => setAuthKind(val)}
            />
          </div>

          {authKind === "bearer" ? (
            <label className="cmodal__field">
              <span>Bearer token (write-only)</span>
              <input
                className="cmodal__input rai-mono"
                type="password"
                autoComplete="off"
                placeholder="Paste personal access token or service secret"
                value={bearerToken}
                onChange={(e) => setBearerToken(e.target.value)}
              />
            </label>
          ) : null}

          {authKind === "api_key" ? (
            <div className="cmodal__grid2">
              <label className="cmodal__field">
                <span>Header name</span>
                <input
                  className="cmodal__input rai-mono"
                  value={apiKeyHeader}
                  placeholder="X-API-Key"
                  onChange={(e) => setApiKeyHeader(e.target.value)}
                />
              </label>
              <label className="cmodal__field">
                <span>API key (write-only)</span>
                <input
                  className="cmodal__input rai-mono"
                  type="password"
                  autoComplete="off"
                  placeholder="sk-..."
                  value={apiKey}
                  onChange={(e) => setApiKey(e.target.value)}
                />
              </label>
            </div>
          ) : null}

          {authKind === "custom_headers" ? (
            <div className="tl-headers">
              <span className="tl-eyebrow">Custom headers (write-only)</span>
              {headers.map((row, idx) => (
                <div key={row.id} className="tl-headers__row">
                  <input
                    className="cmodal__input rai-mono"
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

          {authKind === "oauth2" ? (
            <div className="cmodal__grid2">
              <label className="cmodal__field">
                <span>Authorize URL</span>
                <input
                  className="cmodal__input rai-mono"
                  placeholder="https://provider.example/oauth/authorize"
                  value={oauthAuthorizeUrl}
                  onChange={(e) => setOauthAuthorizeUrl(e.target.value)}
                />
              </label>
              <label className="cmodal__field">
                <span>Token URL</span>
                <input
                  className="cmodal__input rai-mono"
                  placeholder="https://provider.example/oauth/token"
                  value={oauthTokenUrl}
                  onChange={(e) => setOauthTokenUrl(e.target.value)}
                />
              </label>
              <label className="cmodal__field">
                <span>Client ID</span>
                <input
                  className="cmodal__input rai-mono"
                  placeholder="oauth-client-id"
                  value={oauthClientId}
                  onChange={(e) => setOauthClientId(e.target.value)}
                />
              </label>
              <label className="cmodal__field">
                <span>Scopes (optional)</span>
                <input
                  className="cmodal__input rai-mono"
                  placeholder="read write"
                  value={oauthScopes}
                  onChange={(e) => setOauthScopes(e.target.value)}
                />
              </label>
            </div>
          ) : null}

          {notice ? <p className="tl-ok">{notice}</p> : null}
          {error ? (
            <p className="tl-error" role="alert">
              {error}
            </p>
          ) : null}
          {testResult ? (
            <output className="tl-test-box">
              <Badge tone={testResult.ok ? "success" : "danger"} dot>
                {testResult.ok ? "Connected" : testResult.status}
              </Badge>
              <span className="rai-mono">{testResult.latencyMs}ms</span>
              <span>{testResult.toolCount} tools</span>
              <span>
                {testResult.sessionSupported ? "Stateful session" : "Stateless Streamable HTTP"}
              </span>
            </output>
          ) : null}

          <div className="tl-form__actions tl-form__actions--split">
            <span className="tl-form__actions">
              <Button
                size="sm"
                variant="secondary"
                disabled={busy || testing}
                onClick={() => void runTest()}
              >
                {testing ? "Testing…" : "Test connection"}
              </Button>
              {conn?.configured ? (
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={busy}
                  onClick={() => void removeCredentials()}
                >
                  Clear credentials
                </Button>
              ) : null}
            </span>
            <span className="tl-form__actions">
              <Button size="sm" variant="ghost" onClick={onClose}>
                Close
              </Button>
              <Button size="sm" variant="primary" type="submit" disabled={busy || !canSubmit}>
                {authKind === "oauth2" ? "Connect with OAuth" : busy ? "Saving…" : "Save"}
              </Button>
            </span>
          </div>
        </form>
      </div>
    </Modal>
  );
}
