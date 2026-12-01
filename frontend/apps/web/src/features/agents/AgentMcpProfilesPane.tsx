import type {
  AgentMcpProfileDto,
  AgentMcpToolOverrideDto,
  McpServerDto,
  RantaiApi,
} from "@rantai/api-client";
import { Badge, Button, EmptyState, Icon, SelectMenu, Switch } from "@rantai/ui";
import { useCallback, useEffect, useMemo, useState } from "react";
import { failureOf } from "../../lib/resource";
import { humanizeEnum } from "../tools/tools";

const HITL_OPTIONS = [
  { value: "inherit", label: "Inherit server default" },
  { value: "automatic", label: "Automatic (when admin floor allows)" },
  { value: "ask", label: "Always ask (HITL)" },
  { value: "disabled", label: "Disabled" },
] as const;

export interface AgentMcpProfilesPaneProps {
  api: RantaiApi;
  agentId: string;
  servers: readonly McpServerDto[];
  initialProfiles?: readonly AgentMcpProfileDto[];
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
            <Icon name="server" size={15} />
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

      <div className="tl-divider-section">
        <div className="tl-section__head">
          <div>
            <h4 className="tl-subhead">Agent skill.md for {profile.serverName}</h4>
            <p className="tl-note">
              Copied from the workspace default on attach. Customize how this agent uses{" "}
              {profile.serverName} tools.
            </p>
          </div>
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
          rows={5}
          aria-label={`Skill instructions for ${profile.serverName}`}
          placeholder="Specify how this agent should call these tools, formatting rules, and guardrails…"
          value={skillDraft}
          onChange={(e) => setSkillDraft(e.target.value)}
        />
      </div>

      <div className="tl-divider-section">
        <div className="cmodal__field">
          <span>Default HITL approval for {profile.serverName}</span>
          <SelectMenu
            ariaLabel={`HITL approval default for ${profile.serverName}`}
            value={profile.hitlPolicy}
            options={HITL_OPTIONS}
            onChange={(hitlPolicy) => void mutate({ hitlPolicy })}
          />
        </div>

        {profile.tools.length > 0 ? (
          <details className="tl-disclosure">
            <summary>Per-tool enable &amp; HITL overrides ({profile.tools.length})</summary>
            <div className="tl-disclosure__body">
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
                      <span className="tl-pin__switch">
                        <span className="tl-pin__label">Enabled</span>
                        <Switch
                          checked={enabled}
                          disabled={busy || tool.approvalPolicy === "disabled"}
                          label={`Enable ${tool.toolName} on this agent`}
                          onCheckedChange={(on) => setToolOverride(tool.id, { enabled: on })}
                        />
                      </span>
                    </li>
                  );
                })}
              </ul>
            </div>
          </details>
        ) : null}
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

/** Per-agent MCP Profiles manager: copied skill.md editor, enable/disable, and HITL overrides. */
export function AgentMcpProfilesPane({
  api,
  agentId,
  servers,
  initialProfiles,
}: AgentMcpProfilesPaneProps) {
  const [profiles, setProfiles] = useState<AgentMcpProfileDto[]>(() => [
    ...(initialProfiles ?? []),
  ]);
  const [loading, setLoading] = useState(!initialProfiles);
  const [pickServerId, setPickServerId] = useState("");
  const [attaching, setAttaching] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const res = await api.listAgentMcpProfiles(agentId);
      setProfiles(res.data);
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
  const selectedId =
    pickServerId && attachable.some((s) => s.id === pickServerId)
      ? pickServerId
      : (attachable[0]?.id ?? "");

  const attachServer = async () => {
    if (!selectedId) return;
    setAttaching(true);
    setError(null);
    try {
      const created = await api.upsertAgentMcpProfile(agentId, selectedId, { isEnabled: true });
      setProfiles((prev) => [created, ...prev.filter((p) => p.serverId !== created.serverId)]);
      setPickServerId("");
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setAttaching(false);
    }
  };

  return (
    <div className="tl-section" aria-label="Agent MCP profiles">
      <div className="tl-section__head">
        <div>
          <h3 className="tl-subhead">MCP Profiles</h3>
          <p className="tl-note">
            Attach MCP servers to give this agent its own skill.md instructions, tool toggles, and
            HITL approval settings.
          </p>
        </div>
      </div>

      {attachable.length > 0 ? (
        <div className="ag-attach-row">
          <SelectMenu
            ariaLabel="Choose MCP server to attach"
            value={selectedId}
            options={attachable.map((s) => ({ value: s.id, label: s.name }))}
            onChange={setPickServerId}
          />
          <Button
            size="sm"
            variant="primary"
            disabled={attaching || !selectedId}
            icon={<Icon name="plus" size={14} />}
            onClick={() => void attachServer()}
          >
            {attaching ? "Attaching…" : "Attach MCP"}
          </Button>
        </div>
      ) : null}

      {error ? (
        <p className="tl-error" role="alert">
          {error}
        </p>
      ) : null}

      {loading ? (
        <div className="tl-skel" aria-busy="true" aria-label="Loading agent MCP profiles" />
      ) : profiles.length === 0 ? (
        <EmptyState
          icon="plug"
          title="No MCP profiles attached"
          description="Attach a workspace MCP server above to copy its default skill.md and configure per-agent HITL rules."
        />
      ) : (
        <ul className="tl-cards">
          {profiles.map((p) => (
            <ProfileCard
              key={p.serverId}
              api={api}
              agentId={agentId}
              profile={p}
              onUpdated={(next) =>
                setProfiles((prev) =>
                  prev.map((item) => (item.serverId === next.serverId ? next : item)),
                )
              }
              onDetached={(serverId) =>
                setProfiles((prev) => prev.filter((item) => item.serverId !== serverId))
              }
            />
          ))}
        </ul>
      )}
    </div>
  );
}
