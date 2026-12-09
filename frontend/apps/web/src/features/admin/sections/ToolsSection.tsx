import type {
  McpCatalogItemDto,
  McpPolicyDto,
  McpServerDto,
  UpdateMcpPolicyRequest,
  WorkspaceFeaturesDto,
} from "@rantai/api-client";
import { Button, Icon, Tabs } from "@rantai/ui";
import { type ReactNode, useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureCopy, failureOf, useResource } from "../../../lib/resource";
import { ApprovalsPanel } from "../../tools/ApprovalsPanel";
import type { ServerDetailTab } from "../../tools/McpServerDetail";
import { PipelinesPanel } from "../../tools/PipelinesPanel";
import { navigateExternalUrl } from "../../tools/tools";
import type { SaveStatus } from "../saveStatus";
import { AdminMcpServersCard } from "./AdminMcpServersCard";
import { Skeleton } from "./LiveState";
import { PageHead } from "./PageHead";
import { SaveError } from "./SaveFeedback";
import { ToolsIntegrationsCard } from "./ToolsIntegrationsCard";
import { ToolsPolicyPanel } from "./ToolsPolicyPanel";

export type AdminToolsTab = "servers" | "policy" | "approvals" | "pipelines";

const TABS: ReadonlyArray<{ id: AdminToolsTab; label: string }> = [
  { id: "servers", label: "Servers" },
  { id: "policy", label: "Policy" },
  { id: "approvals", label: "Approvals" },
  { id: "pipelines", label: "Pipelines" },
];

type Managed = { id: string; tab: ServerDetailTab; hint?: string | null };

export function ToolsSection({
  api,
  initialPolicy,
  initialServers,
  initialCatalog,
  initialFeatures,
  initialTab = "servers",
  onOpenTools,
}: {
  api: RantaiApi;
  initialPolicy?: McpPolicyDto;
  initialServers?: McpServerDto[];
  initialCatalog?: McpCatalogItemDto[];
  initialFeatures?: WorkspaceFeaturesDto;
  initialTab?: AdminToolsTab;
  onOpenTools?: () => void;
}) {
  const [policyRes, reloadPolicy] = useResource(
    (skip: boolean) => (skip ? Promise.resolve(initialPolicy ?? null) : api.getAdminMcpPolicy()),
    Boolean(initialPolicy),
  );
  const [serversRes, reloadServers] = useResource(
    (skip: boolean) =>
      skip
        ? Promise.resolve({ data: initialServers ?? [], nextCursor: null })
        : api.listMcpServers(),
    Boolean(initialServers),
  );
  const [catalogRes, reloadCatalog] = useResource(
    (skip: boolean) =>
      skip ? Promise.resolve({ data: initialCatalog ?? [] }) : api.listMcpCatalog(),
    Boolean(initialCatalog),
  );
  // Read-only here: whether members can open Tools decides if some rules do anything.
  const [featuresRes] = useResource(
    (skip: boolean) =>
      skip ? Promise.resolve(initialFeatures ?? null) : api.getAdminWorkspaceFeatures(),
    Boolean(initialFeatures),
  );

  const [tab, setTab] = useState<AdminToolsTab>(initialTab);
  const [policy, setPolicy] = useState<McpPolicyDto | null>(initialPolicy ?? null);
  const [connectingId, setConnectingId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [managed, setManaged] = useState<Managed | null>(null);
  const [serversState, setServersState] = useState<McpServerDto[] | null>(initialServers ?? null);

  useEffect(() => {
    if (serversRes.kind === "ready") setServersState(serversRes.data.data);
  }, [serversRes]);

  useEffect(() => {
    if (policyRes.kind === "ready" && policyRes.data) setPolicy(policyRes.data);
  }, [policyRes]);

  const servers = serversState ?? (serversRes.kind === "ready" ? serversRes.data.data : []);
  const catalog = catalogRes.kind === "ready" ? catalogRes.data.data : (initialCatalog ?? []);
  const features = featuresRes.kind === "ready" ? featuresRes.data : (initialFeatures ?? null);
  const memberToolsPage = features ? features.allowMemberToolsPage : null;
  const managedName = managed ? servers.find((s) => s.id === managed.id)?.name : undefined;

  const refreshAll = () => {
    reloadPolicy();
    reloadServers();
    reloadCatalog();
  };

  const updatePolicy = async (patch: UpdateMcpPolicyRequest, status: SaveStatus) => {
    const next = await status.run(() => api.updateAdminMcpPolicy(patch));
    if (next) {
      setPolicy(next);
      reloadCatalog();
    }
    return next;
  };

  const connectCatalog = async (item: McpCatalogItemDto) => {
    setConnectingId(item.id);
    setError(null);
    try {
      const srv = await api.connectMcpCatalog(item.id);
      setServersState((prev) => [srv, ...(prev ?? servers).filter((s) => s.id !== srv.id)]);
      reloadCatalog();
      if (item.authMode === "none") {
        setManaged({ id: srv.id, tab: "tools" });
        return;
      }
      const oauth = await api.startMcpOAuth(srv.id, {});
      if (oauth.mode === "oauth_redirect" && oauth.authorizeRedirectUrl) {
        if (navigateExternalUrl(oauth.authorizeRedirectUrl)) return;
      }
      setManaged({ id: srv.id, tab: "auth", hint: oauth.message ?? item.authHint });
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setConnectingId(null);
    }
  };

  const policyBlock = (render: (p: McpPolicyDto) => ReactNode) =>
    policy ? (
      render(policy)
    ) : policyRes.kind === "error" ? (
      <div className="adm-alert" role="alert">
        <span>{failureCopy(policyRes.reason)}</span>
        <Button size="sm" variant="ghost" onClick={reloadPolicy}>
          Retry
        </Button>
      </div>
    ) : (
      <Skeleton what="workspace MCP policy" />
    );

  const serversCard = (
    <AdminMcpServersCard
      api={api}
      servers={servers}
      loading={serversRes.kind === "loading"}
      policy={policy}
      managed={managed}
      onSelectManaged={setManaged}
      onServersChange={setServersState}
      onRefresh={refreshAll}
      onError={setError}
    />
  );

  return (
    <>
      <PageHead
        title={managed && managedName ? managedName : "Tools & MCP"}
        {...(managed && managedName
          ? { crumb: { label: "Tools & MCP", onClick: () => setManaged(null) } }
          : {
              description:
                "Connect MCP servers, set workspace tool rules, and review approvals and pipelines.",
            })}
        actions={
          onOpenTools ? (
            <Button
              variant="ghost"
              size="sm"
              icon={<Icon name="external" size={14} />}
              onClick={onOpenTools}
            >
              Open in workspace
            </Button>
          ) : undefined
        }
      />

      <SaveError message={error} onDismiss={() => setError(null)} />

      {managed ? (
        serversCard
      ) : (
        <Tabs label="Tools & MCP" items={TABS} value={tab} onChange={setTab}>
          {tab === "servers" ? (
            <>
              {catalog.length > 0
                ? policyBlock((p) => (
                    <ToolsIntegrationsCard
                      catalog={catalog}
                      policy={p}
                      connectingId={connectingId}
                      onUpdate={updatePolicy}
                      onConnect={(item) => void connectCatalog(item)}
                      onConfigure={(id) => setManaged({ id, tab: "tools" })}
                    />
                  ))
                : null}
              {serversCard}
            </>
          ) : tab === "policy" ? (
            policyBlock((p) => (
              <ToolsPolicyPanel
                policy={p}
                memberToolsPage={memberToolsPage}
                onUpdate={updatePolicy}
              />
            ))
          ) : tab === "approvals" ? (
            <ApprovalsPanel api={api} sharedServers={servers} />
          ) : (
            <PipelinesPanel api={api} sharedServers={servers} />
          )}
        </Tabs>
      )}
    </>
  );
}
