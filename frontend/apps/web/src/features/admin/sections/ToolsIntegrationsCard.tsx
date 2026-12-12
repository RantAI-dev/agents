import type { McpCatalogItemDto, McpPolicyDto } from "@rantai/api-client";
import { Button, Card, PixelIcon, SettingRow, SettingsList, Switch } from "@rantai/ui";
import { toPixelGlyph } from "../../tools/McpCatalogGrid";
import { McpLogo } from "../../tools/McpLogo";
import { type SaveStatus, useSaveStatus } from "../saveStatus";
import { SaveError, SaveIndicator } from "./SaveFeedback";
import type { PolicyUpdate } from "./ToolsPolicyPanel";

/** Built-in integrations, one per row: whether members may use it, and connect or configure it. */
export function ToolsIntegrationsCard({
  catalog,
  policy,
  connectingId,
  onUpdate,
  onConnect,
  onConfigure,
}: {
  catalog: readonly McpCatalogItemDto[];
  policy: McpPolicyDto;
  connectingId: string | null;
  onUpdate: PolicyUpdate;
  onConnect: (item: McpCatalogItemDto) => void;
  onConfigure: (serverId: string) => void;
}) {
  const save: SaveStatus = useSaveStatus();
  const disabled = new Set(policy.disabledCatalogIds);

  const toggle = (catalogId: string, enabled: boolean) => {
    const next = new Set(policy.disabledCatalogIds);
    if (enabled) next.delete(catalogId);
    else next.add(catalogId);
    void onUpdate({ disabledCatalogIds: [...next].sort() }, save);
  };

  return (
    <Card
      headingLevel="h2"
      title="Built-in integrations"
      description="Turn an integration off to hide it from everyone in the workspace."
      actions={<SaveIndicator state={save.state} />}
    >
      <SaveError message={save.error} onDismiss={save.dismissError} />
      <SettingsList label="Built-in integrations">
        {catalog.map((item) => {
          const enabled = !disabled.has(item.id);
          const serverId = item.connectedServerId;
          return (
            <SettingRow
              key={item.id}
              leading={
                <McpLogo
                  endpointUrl={item.endpointUrl}
                  size={20}
                  fallback={<PixelIcon glyph={toPixelGlyph(item.glyph)} size={20} />}
                />
              }
              title={item.name}
              description={item.description}
              control={
                <>
                  {!enabled ? null : serverId ? (
                    <Button size="sm" variant="ghost" onClick={() => onConfigure(serverId)}>
                      Configure
                    </Button>
                  ) : (
                    <Button
                      size="sm"
                      variant="secondary"
                      disabled={connectingId === item.id}
                      onClick={() => onConnect(item)}
                    >
                      {connectingId === item.id ? "Connecting…" : "Connect"}
                    </Button>
                  )}
                  <Switch
                    checked={enabled}
                    disabled={save.saving || !policy.canManagePolicy}
                    label={`${item.name} available in the workspace`}
                    onCheckedChange={(on) => toggle(item.id, on)}
                  />
                </>
              }
            />
          );
        })}
      </SettingsList>
    </Card>
  );
}
