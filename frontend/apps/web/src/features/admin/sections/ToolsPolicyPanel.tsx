import type { McpPolicyDto, UpdateMcpPolicyRequest } from "@rantai/api-client";
import { Button, Card, SettingRow, SettingsList, Switch } from "@rantai/ui";
import { useMemo, useState } from "react";
import { SectionLink } from "../SectionLink";
import { type SaveStatus, useSaveStatus } from "../saveStatus";
import { SaveError, SaveIndicator } from "./SaveFeedback";

type RuleKey = "allowPersonalServers" | "requireApprovalForWrites" | "allowSharedDelegation";

const RULES: ReadonlyArray<{ key: RuleKey; label: string; hint: string; needsToolsPage: boolean }> =
  [
    {
      key: "allowPersonalServers",
      label: "Personal tools",
      hint: "Members connect their own MCP servers for private use.",
      needsToolsPage: true,
    },
    {
      key: "requireApprovalForWrites",
      label: "Ask before acting",
      hint: "Tools not marked read-only wait for a person to approve each call.",
      needsToolsPage: false,
    },
    {
      key: "allowSharedDelegation",
      label: "Shared sign-ins",
      hint: "Builders can share one MCP sign-in with approved teammates.",
      needsToolsPage: true,
    },
  ];

export type PolicyUpdate = (
  patch: UpdateMcpPolicyRequest,
  status: SaveStatus,
) => Promise<McpPolicyDto | null>;

export function validOrigin(line: string): boolean {
  try {
    const parsed = new URL(line);
    return (
      parsed.protocol === "https:" &&
      (parsed.pathname === "/" || parsed.pathname === "") &&
      !parsed.search &&
      !parsed.hash
    );
  } catch {
    return false;
  }
}

function originLines(draft: string): string[] {
  return draft
    .split(/\r?\n/)
    .map((line) => line.trim().replace(/\/+$/, ""))
    .filter(Boolean);
}

/** Workspace MCP rules and the endpoint allowlist. */
export function ToolsPolicyPanel({
  policy,
  memberToolsPage,
  onUpdate,
}: {
  policy: McpPolicyDto;
  /** `false` when members can't open the Tools page; `null` while unknown. */
  memberToolsPage: boolean | null;
  onUpdate: PolicyUpdate;
}) {
  const rules = useSaveStatus();
  const origins = useSaveStatus();
  const [draft, setDraft] = useState<string | null>(null);
  const text = draft ?? policy.allowedOrigins.join("\n");
  const invalid = useMemo(() => originLines(text).filter((l) => !validOrigin(l)), [text]);
  const locked = !policy.canManagePolicy;

  const saveOrigins = async () => {
    if (invalid.length > 0) return;
    const next = await onUpdate({ allowedOrigins: originLines(text) }, origins);
    if (next) setDraft(null);
  };

  return (
    <>
      <Card
        headingLevel="h2"
        title="Workspace rules"
        description={locked ? "Only workspace owners can change these." : undefined}
        actions={<SaveIndicator state={rules.state} />}
      >
        <SaveError message={rules.error} onDismiss={rules.dismissError} />
        <SettingsList label="Workspace MCP rules">
          {RULES.map((r) => (
            <SettingRow
              key={r.key}
              title={r.label}
              description={r.hint}
              {...(r.needsToolsPage && memberToolsPage === false
                ? {
                    noteTone: "warning" as const,
                    note: (
                      <>
                        <span>No effect while members can't open Tools</span>
                        <span aria-hidden="true">·</span>
                        <SectionLink section="general">Change in General</SectionLink>
                      </>
                    ),
                  }
                : {})}
              control={
                <Switch
                  checked={policy[r.key]}
                  disabled={rules.saving || locked}
                  label={r.label}
                  onCheckedChange={(on) => void onUpdate({ [r.key]: on }, rules)}
                />
              }
            />
          ))}
        </SettingsList>
      </Card>

      <Card
        headingLevel="h2"
        title="Allowed origins"
        description="Leave empty to allow any public HTTPS MCP server, or list one origin per line."
        actions={<SaveIndicator state={origins.state} />}
      >
        <SaveError message={origins.error} onDismiss={origins.dismissError} />
        <form
          className="adm-form"
          onSubmit={(e) => {
            e.preventDefault();
            void saveOrigins();
          }}
        >
          <textarea
            className="field__area rai-mono adm-origins"
            rows={4}
            name="allowedOrigins"
            spellCheck={false}
            aria-label="Allowed MCP endpoint origins"
            aria-invalid={invalid.length > 0}
            placeholder={"https://mcp.linear.app\nhttps://api.githubcopilot.com"}
            disabled={origins.saving || locked}
            value={text}
            onChange={(e) => setDraft(e.target.value)}
          />
          <div className="adm-form__foot">
            {invalid.length > 0 ? (
              <p className="adm-live adm-live--danger" role="alert">
                <span className="rai-mono">{invalid[0]}</span> isn't an origin. Use https://host
                with no path.
              </p>
            ) : (
              <span />
            )}
            <Button
              type="submit"
              size="sm"
              variant="secondary"
              disabled={origins.saving || locked || draft === null || invalid.length > 0}
            >
              {origins.saving ? "Saving…" : "Save origins"}
            </Button>
          </div>
        </form>
      </Card>
    </>
  );
}
