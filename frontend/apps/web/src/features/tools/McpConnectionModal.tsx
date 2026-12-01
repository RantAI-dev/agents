import type { McpConnectionDto, McpServerDto, McpTestResponse } from "@rantai/api-client";
import { Badge, Button, Icon, Modal, SelectMenu } from "@rantai/ui";
import { type FormEvent, useCallback, useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";

export interface McpConnectionModalProps {
  api: RantaiApi;
  server: McpServerDto;
  hint?: string | null;
  onClose: () => void;
  onChanged?: () => void;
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

/** Simple 1-click OAuth sign-in + quick token input, with advanced options collapsed. */
export function McpConnectionModal({
  api,
  server,
  hint = null,
  onClose,
  onChanged,
}: McpConnectionModalProps) {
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
        window.location.assign(res.authorizeRedirectUrl);
        return;
      }
      setNotice(
        res.message ??
          `Automatic OAuth isn't enabled on ${server.name}. Paste a personal access token or API key below.`,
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
    if (!token) return;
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
        setNotice("Token encrypted and saved.");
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
          window.location.assign(started.authorizeRedirectUrl);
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
      await load();
      setNotice("Disconnected credentials.");
      onChanged?.();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal open onClose={onClose} title={`Connect ${server.name}`}>
      <div className="tl-conn">
        {loading ? (
          <p className="tl-note">Checking connection…</p>
        ) : conn?.configured ? (
          <div className="tl-conn__status">
            <Badge tone={statusTone(conn.status)} dot>
              {conn.authKind} · {conn.status}
            </Badge>
            {conn.headerNames.length > 0 ? (
              <span className="tl-conn__meta rai-mono">{conn.headerNames.join(", ")}</span>
            ) : null}
          </div>
        ) : null}

        <div className="tl-play__block">
          <div className="tl-play__head">
            <span className="tl-eyebrow">One-click web sign-in</span>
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
            Automatically discovers OAuth 2.1 settings, redirects you to {server.name}, and syncs
            available tools when you return.
          </p>
        </div>

        <form className="tl-play__block" onSubmit={(e) => void saveQuickToken(e)}>
          <span className="tl-eyebrow">Or paste an access token / PAT</span>
          <div className="tl-token-row">
            <input
              className="cmodal__input rai-mono"
              type="password"
              autoComplete="off"
              aria-label="Access token"
              placeholder="Paste token (encrypted write-only)"
              value={bearerToken}
              onChange={(e) => setBearerToken(e.target.value)}
            />
            <Button
              size="sm"
              variant="secondary"
              type="submit"
              disabled={busy || !bearerToken.trim()}
            >
              {busy ? "Saving…" : "Save & Sync"}
            </Button>
          </div>
        </form>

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
          </output>
        ) : null}

        <details className="tl-play__schema">
          <summary>Advanced authentication &amp; diagnostics</summary>
          <form className="cmodal tl-adv-form" onSubmit={(e) => void saveAdvanced(e)}>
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

            {advKind === "oauth2" ? (
              <div className="cmodal__grid2">
                <label className="cmodal__field">
                  <span>Authorize URL</span>
                  <input
                    className="cmodal__input rai-mono"
                    value={oauthAuthorizeUrl}
                    onChange={(e) => setOauthAuthorizeUrl(e.target.value)}
                  />
                </label>
                <label className="cmodal__field">
                  <span>Token URL</span>
                  <input
                    className="cmodal__input rai-mono"
                    value={oauthTokenUrl}
                    onChange={(e) => setOauthTokenUrl(e.target.value)}
                  />
                </label>
                <label className="cmodal__field">
                  <span>Client ID</span>
                  <input
                    className="cmodal__input rai-mono"
                    value={oauthClientId}
                    onChange={(e) => setOauthClientId(e.target.value)}
                  />
                </label>
                <label className="cmodal__field">
                  <span>Scopes</span>
                  <input
                    className="cmodal__input rai-mono"
                    value={oauthScopes}
                    onChange={(e) => setOauthScopes(e.target.value)}
                  />
                </label>
              </div>
            ) : null}

            <div className="tl-form__actions tl-form__actions--split">
              <span className="tl-form__actions">
                <Button
                  size="sm"
                  variant="ghost"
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
                    Disconnect auth
                  </Button>
                ) : null}
              </span>
              <Button size="sm" variant="secondary" type="submit" disabled={busy}>
                {advKind === "oauth2" ? "Start OAuth" : "Save"}
              </Button>
            </div>
          </form>
        </details>
      </div>
    </Modal>
  );
}
