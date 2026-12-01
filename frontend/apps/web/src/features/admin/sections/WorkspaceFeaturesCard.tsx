import type { WorkspaceFeaturesDto } from "@rantai/api-client";
import { Button, Card, Switch } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureCopy, failureOf, useResource } from "../../../lib/resource";

const FEATURE_ROWS = [
  {
    key: "allowMemberAgentsPage" as const,
    label: "Agents page & builder",
    hint: "When off, only workspace admins can create or edit agents. Members can still chat with published agents.",
  },
  {
    key: "allowMemberToolsPage" as const,
    label: "Tools & MCP page",
    hint: "When off, only workspace admins manage MCP servers and pipelines. Members still use admin-configured tools in Chat.",
  },
  {
    key: "allowMemberKnowledgePage" as const,
    label: "Knowledge bases page",
    hint: "When off, only workspace admins manage documents and KBs. Members still benefit from agent RAG in Chat.",
  },
  {
    key: "allowMemberPrismsPage" as const,
    label: "Creations (Prisms) page",
    hint: "Allow members to view and create Prisms alongside Chat.",
  },
];

/** Admin-only workspace page access gates (supports Chat & Creations only mode). */
export function WorkspaceFeaturesCard({
  api,
  initialFeatures,
}: {
  api: RantaiApi;
  initialFeatures?: WorkspaceFeaturesDto;
}) {
  const [res, reload] = useResource(
    (skip: boolean) =>
      skip ? Promise.resolve(initialFeatures ?? null) : api.getAdminWorkspaceFeatures(),
    Boolean(initialFeatures),
  );
  const [features, setFeatures] = useState<WorkspaceFeaturesDto | null>(initialFeatures ?? null);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (res.kind === "ready" && res.data) setFeatures(res.data);
  }, [res]);

  const patch = async (
    body: {
      allowMemberAgentsPage?: boolean;
      allowMemberToolsPage?: boolean;
      allowMemberKnowledgePage?: boolean;
      allowMemberPrismsPage?: boolean;
    },
    msg: string,
  ) => {
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      const next = await api.updateAdminWorkspaceFeatures(body);
      setFeatures(next);
      setNotice(msg);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setSaving(false);
    }
  };

  const isChatAndCreationsOnly =
    features !== null &&
    !features.allowMemberAgentsPage &&
    !features.allowMemberToolsPage &&
    !features.allowMemberKnowledgePage &&
    features.allowMemberPrismsPage;

  return (
    <Card
      headingLevel="h2"
      title="Member workspace access"
      description="Control which pages non-admin members can access. Workspace admins always retain full access."
      actions={
        features ? (
          <span className="tl-card__actions">
            <Button
              size="sm"
              variant={isChatAndCreationsOnly ? "primary" : "secondary"}
              disabled={saving || isChatAndCreationsOnly}
              onClick={() =>
                void patch(
                  {
                    allowMemberAgentsPage: false,
                    allowMemberToolsPage: false,
                    allowMemberKnowledgePage: false,
                    allowMemberPrismsPage: true,
                  },
                  "Applied Chat & Creations only mode for members.",
                )
              }
            >
              Chat &amp; Creations only
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={
                saving ||
                (features.allowMemberAgentsPage &&
                  features.allowMemberToolsPage &&
                  features.allowMemberKnowledgePage &&
                  features.allowMemberPrismsPage)
              }
              onClick={() =>
                void patch(
                  {
                    allowMemberAgentsPage: true,
                    allowMemberToolsPage: true,
                    allowMemberKnowledgePage: true,
                    allowMemberPrismsPage: true,
                  },
                  "Restored full member workspace access.",
                )
              }
            >
              Enable all pages
            </Button>
          </span>
        ) : null
      }
    >
      {res.kind === "loading" && !features ? (
        <div className="tl-skel" aria-busy="true" aria-label="Loading member workspace access" />
      ) : res.kind === "error" && !features ? (
        <div className="tl-banner tl-banner--err" role="alert">
          <span>{failureCopy(res.reason)}</span>
          <Button size="sm" variant="ghost" onClick={reload}>
            Retry
          </Button>
        </div>
      ) : features ? (
        <div className="rule-grid">
          {FEATURE_ROWS.map((row) => (
            <div key={row.key} className="rule">
              <div>
                <b>{row.label}</b>
                <span>{row.hint}</span>
              </div>
              <Switch
                checked={features[row.key]}
                disabled={saving}
                label={row.label}
                onCheckedChange={(on) =>
                  void patch(
                    { [row.key]: on },
                    `${row.label} ${on ? "enabled" : "disabled"} for members.`,
                  )
                }
              />
            </div>
          ))}
        </div>
      ) : null}
      {notice ? (
        <output className="adm-live adm-live--ok" aria-live="polite">
          {notice}
        </output>
      ) : null}
      {error ? (
        <p className="adm-live adm-live--danger" role="alert">
          {error}
        </p>
      ) : null}
    </Card>
  );
}
