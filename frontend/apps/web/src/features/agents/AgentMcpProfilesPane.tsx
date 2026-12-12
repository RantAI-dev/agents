import type {
  AgentMcpProfileDto,
  AgentMcpToolOverrideDto,
  McpServerDto,
  RantaiApi,
} from "@rantai/api-client";
import { Badge, Button, Icon, SelectMenu, Switch } from "@rantai/ui";
import { useCallback, useEffect, useMemo, useState } from "react";
import { failureOf } from "../../lib/resource";
import { McpLogo } from "../tools/McpLogo";
import { humanizeEnum } from "../tools/tools";

const HITL_OPTIONS = [
  { value: "inherit", label: "Inherit default" },
  { value: "automatic", label: "Automatic (if allowed)" },
  { value: "ask", label: "Always ask (HITL)" },
  { value: "disabled", label: "Disabled" },
] as const;

export interface AgentMcpProfilesPaneProps {
  api: RantaiApi;
  agentId: string;
  servers: readonly McpServerDto[];
  initialProfiles?: readonly AgentMcpProfileDto[];
  /** Attached servers this person can't open; preloaded together with `initialProfiles`. */
  initialHiddenCount?: number;
  /** A server was attached or detached, which takes its tools off the saved direct bindings. */
  onBindingChanged: (profile: AgentMcpProfileDto) => void;
  /** Any change to what is attached, also one that finishes after this has closed. */
  onProfilesChanged?: () => void;
}

function ProfileCard({
  api,
  agentId,
  profile,
  onUpdated,
  onDetached,
}: {
  api: RantaiApi;
  agentId: string;
  profile: AgentMcpProfileDto;
  onUpdated: (next: AgentMcpProfileDto) => void;
  onDetached: (serverId: string) => void;
}) {
  const [skillDraft, setSkillDraft] = useState(profile.skillMd);
  const [busy, setBusy] = useState(false);
  const [confirmDetach, setConfirmDetach] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setSkillDraft(profile.skillMd);
  }, [profile.skillMd]);

  const mutate = async (
    body: {
      isEnabled?: boolean;
      skillMd?: string;
      resetSkillMd?: boolean;
      hitlPolicy?: string;
      toolOverrides?: Record<string, AgentMcpToolOverrideDto>;
    },
    okMsg?: string,
  ) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const next = await api.upsertAgentMcpProfile(agentId, profile.serverId, body);
      onUpdated(next);
      if (okMsg) setNotice(okMsg);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const setToolOverride = (toolId: string, patch: Partial<AgentMcpToolOverrideDto>) => {
    const existing = profile.toolOverrides[toolId] ?? {};
    const nextOverrides: Record<string, AgentMcpToolOverrideDto> = {
      ...profile.toolOverrides,
      [toolId]: { ...existing, ...patch },
    };
    void mutate({ toolOverrides: nextOverrides });
  };

  const detach = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.deleteAgentMcpProfile(agentId, profile.serverId);
      onDetached(profile.serverId);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <li className="tl-card">
      <div className="tl-card__head">
        <div className="tl-card__id">
          <span className="tl-tile" aria-hidden="true">
            <McpLogo endpointUrl={profile.endpointUrl} />
          </span>
          <div className="tl-card__meta">
            <span className="tl-card__name">{profile.serverName}</span>
            <span className="tl-card__url rai-mono">{profile.endpointUrl}</span>
          </div>
        </div>
        <div className="tl-card__actions">
          <Badge tone={profile.isEnabled ? "success" : "neutral"} dot={profile.isEnabled}>
            {profile.isEnabled ? "Active" : "Paused"}
          </Badge>
          <Switch
            checked={profile.isEnabled}
            disabled={busy}
            label={`${profile.isEnabled ? "Disable" : "Enable"} ${profile.serverName} for this agent`}
            onCheckedChange={(isEnabled) => void mutate({ isEnabled })}
          />
          {confirmDetach ? (
            <>
              <Button
                size="sm"
                variant="ghost"
                disabled={busy}
                onClick={() => setConfirmDetach(false)}
              >
                Cancel
              </Button>
              <Button size="sm" variant="danger" disabled={busy} onClick={() => void detach()}>
                Confirm detach
              </Button>
            </>
          ) : (
            <Button
              size="sm"
              variant="ghost"
              disabled={busy}
              aria-label={`Detach ${profile.serverName}`}
              onClick={() => setConfirmDetach(true)}
            >
              Detach
            </Button>
          )}
        </div>
      </div>

      <div className="ag-profile-grid">
        <div className="ag-profile-col">
          <div className="tl-section__head">
            <h4 className="tl-subhead">Agent skill.md for {profile.serverName}</h4>
            <span className="tl-card__actions">
              {profile.defaultSkillMd && skillDraft !== profile.defaultSkillMd ? (
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={busy}
                  onClick={() =>
                    void mutate({ resetSkillMd: true }, "Reset skill.md to server default.")
                  }
                >
                  Reset to default
                </Button>
              ) : null}
              <Button
                size="sm"
                variant="primary"
                disabled={busy || skillDraft === profile.skillMd}
                onClick={() => void mutate({ skillMd: skillDraft }, "Saved agent skill.md.")}
              >
                Save skill.md
              </Button>
            </span>
          </div>
          <textarea
            className="cmodal__input rai-mono tl-json-area"
            rows={8}
            aria-label={`Skill instructions for ${profile.serverName}`}
            placeholder="Specify how this agent should call these tools, formatting rules, and guardrails…"
            value={skillDraft}
            onChange={(e) => setSkillDraft(e.target.value)}
          />
        </div>

        <div className="ag-profile-col">
          <div className="cmodal__field">
            <span>HITL approval default</span>
            <SelectMenu
              ariaLabel={`HITL approval default for ${profile.serverName}`}
              value={profile.hitlPolicy}
              options={HITL_OPTIONS}
              onChange={(hitlPolicy) => void mutate({ hitlPolicy })}
            />
          </div>

          <div className="tl-section__head">
            <h4 className="tl-subhead">Tools ({profile.tools.length})</h4>
            <span className="tl-note">Per-tool enable &amp; HITL</span>
          </div>
          {profile.tools.length === 0 ? (
            <p className="tl-note">No tools synced on this MCP server yet.</p>
          ) : (
            <div className="ag-profile-tools">
              <ul className="tl-pins__list">
                {profile.tools.map((tool) => {
                  const ov = profile.toolOverrides[tool.id];
                  const enabled = ov?.enabled !== false && tool.approvalPolicy !== "disabled";
                  const policy = ov?.approvalPolicy ?? "inherit";
                  const cls = tool.capabilityClassification ?? "unknown";
                  return (
                    <li key={tool.id} className="tl-pin">
                      <span className="tl-pin__name rai-mono">{tool.toolName}</span>
                      <Badge
                        tone={
                          cls === "read_only"
                            ? "success"
                            : cls === "destructive"
                              ? "danger"
                              : "warning"
                        }
                      >
                        {humanizeEnum(cls)}
                      </Badge>
                      <SelectMenu
                        ariaLabel={`HITL override for ${tool.toolName}`}
                        value={policy}
                        options={HITL_OPTIONS}
                        onChange={(approvalPolicy) => setToolOverride(tool.id, { approvalPolicy })}
                      />
                      <Switch
                        checked={enabled}
                        disabled={busy || tool.approvalPolicy === "disabled"}
                        label={`Enable ${tool.toolName} on this agent`}
                        onCheckedChange={(on) => setToolOverride(tool.id, { enabled: on })}
                      />
                    </li>
                  );
                })}
              </ul>
            </div>
          )}
        </div>
      </div>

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
    </li>
  );
}

/** Per-agent MCP Profiles manager: compact 1-click attach grid + 2-column skill.md & HITL workspace. */
export function AgentMcpProfilesPane({
  api,
  agentId,
  servers,
  initialProfiles,
  initialHiddenCount = 0,
  onBindingChanged,
  onProfilesChanged,
}: AgentMcpProfilesPaneProps) {
  const [profiles, setProfiles] = useState<AgentMcpProfileDto[]>(() => [
    ...(initialProfiles ?? []),
  ]);
  const [hiddenCount, setHiddenCount] = useState(initialHiddenCount);
  const [loading, setLoading] = useState(!initialProfiles);
  const [attachingId, setAttachingId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const res = await api.listAgentMcpProfiles(agentId);
      setProfiles(res.data);
      setHiddenCount(res.hiddenCount);
      setError(null);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setLoading(false);
    }
  }, [api, agentId]);

  useEffect(() => {
    if (initialProfiles) return;
    void load();
  }, [initialProfiles, load]);

  const attachedIds = useMemo(() => new Set(profiles.map((p) => p.serverId)), [profiles]);
  const attachable = useMemo(
    () => servers.filter((s) => s.isEnabled && !attachedIds.has(s.id)),
    [attachedIds, servers],
  );

  const attachServer = async (serverId: string) => {
    setAttachingId(serverId);
    setError(null);
    try {
      const created = await api.upsertAgentMcpProfile(agentId, serverId, { isEnabled: true });
      setProfiles((prev) => [created, ...prev.filter((p) => p.serverId !== created.serverId)]);
      onBindingChanged(created);
      onProfilesChanged?.();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setAttachingId(null);
    }
  };

  return (
    <div className="tl-section" aria-label="Agent MCP profiles">
      <div className="tl-section__head">
        <div>
          <h3 className="tl-subhead">MCP servers</h3>
          <p className="tl-note">
            An attached server keeps its own instructions and approvals for this agent. Changes
            apply right away.
          </p>
        </div>
      </div>

      {error ? (
        <p className="tl-error" role="alert">
          {error}
        </p>
      ) : null}

      {loading ? (
        <div className="tl-skel" aria-busy="true" aria-label="Loading agent MCP profiles" />
      ) : profiles.length > 0 ? (
        <ul className="tl-cards">
          {profiles.map((p) => (
            <ProfileCard
              key={p.serverId}
              api={api}
              agentId={agentId}
              profile={p}
              onUpdated={(next) => {
                setProfiles((prev) =>
                  prev.map((item) => (item.serverId === next.serverId ? next : item)),
                );
                onProfilesChanged?.();
              }}
              onDetached={(serverId) => {
                setProfiles((prev) => prev.filter((item) => item.serverId !== serverId));
                onBindingChanged(p);
                onProfilesChanged?.();
              }}
            />
          ))}
        </ul>
      ) : null}

      {hiddenCount > 0 ? (
        <p className="tl-note">
          {hiddenCount === 1
            ? "1 more MCP server is attached. You don't have access to it."
            : `${hiddenCount} more MCP servers are attached. You don't have access to them.`}
        </p>
      ) : null}

      {attachable.length > 0 ? (
        <div className="tl-section">
          <div className="ag-attach-grid">
            {attachable.map((s) => (
              <div key={s.id} className="ag-attach-tile">
                <div className="tl-card__id">
                  <span className="tl-tile" aria-hidden="true">
                    <McpLogo endpointUrl={s.endpointUrl} />
                  </span>
                  <div className="tl-card__meta">
                    <span className="tl-card__name">{s.name}</span>
                    <span className="tl-card__sub">
                      {s.tools.length} {s.tools.length === 1 ? "tool" : "tools"}
                    </span>
                  </div>
                </div>
                <Button
                  size="sm"
                  variant="primary"
                  disabled={attachingId !== null}
                  icon={<Icon name="plus" size={13} />}
                  onClick={() => void attachServer(s.id)}
                >
                  {attachingId === s.id ? "Attaching…" : "Attach"}
                </Button>
              </div>
            ))}
          </div>
        </div>
      ) : profiles.length === 0 && hiddenCount === 0 && !loading ? (
        <p className="tl-note">No enabled MCP servers available. Connect one under Tools first.</p>
      ) : null}
    </div>
  );
}
