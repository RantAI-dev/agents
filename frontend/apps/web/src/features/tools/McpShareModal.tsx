import type { McpServerDto, RantaiApi } from "@rantai/api-client";
import { Modal } from "@rantai/ui";
import { useCallback } from "react";
import { ResourceSharePanel } from "../../components/ResourceSharePanel";

export interface McpShareModalProps {
  api: RantaiApi;
  server: McpServerDto;
  onClose: () => void;
  onChanged: () => void;
}

/** Enterprise RBAC sharing modal for MCP servers (backed by shared ResourceSharePanel). */
export function McpShareModal({ api, server, onClose, onChanged }: McpShareModalProps) {
  const loadGrants = useCallback(() => api.listMcpServerGrants(server.id), [api, server.id]);
  const loadDirectory = useCallback(
    () => api.listMcpServerShareDirectory(server.id),
    [api, server.id],
  );
  return (
    <Modal open onClose={onClose} title={`Share “${server.name}”`} className="pw-modal--narrow">
      <ResourceSharePanel
        description="Can view lets members run tools (using their own credentials when personal). Can edit allows syncing and tool policies. Admin approves schema changes and manages access."
        canManageAccess={Boolean(server.canManageAccess)}
        loadGrants={loadGrants}
        loadDirectory={loadDirectory}
        upsertGrant={(body) => api.upsertMcpServerGrant(server.id, body)}
        deleteGrant={(principalId) => api.deleteMcpServerGrant(server.id, principalId)}
        onChanged={onChanged}
      />
    </Modal>
  );
}
