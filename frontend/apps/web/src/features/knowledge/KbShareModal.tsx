import type { KbDto, RantaiApi } from "@rantai/api-client";
import { Modal } from "@rantai/ui";
import { useCallback } from "react";
import { ResourceSharePanel } from "../../components/ResourceSharePanel";

export interface KbShareModalProps {
  api: RantaiApi;
  kb: KbDto;
  onClose: () => void;
  onChanged: () => void;
}

/** Enterprise RBAC sharing modal for Knowledge Bases (backed by shared ResourceSharePanel). */
export function KbShareModal({ api, kb, onClose, onChanged }: KbShareModalProps) {
  const loadGrants = useCallback(() => api.listKbGrants(kb.id), [api, kb.id]);
  const loadDirectory = useCallback(() => api.listKbShareDirectory(kb.id), [api, kb.id]);
  return (
    <Modal open onClose={onClose} title={`Share “${kb.name}”`} className="pw-modal--narrow">
      <ResourceSharePanel
        description="Can view lets members search and ask in chat. Can edit adds document uploads and deletions. Admin manages sharing access."
        canManageAccess={Boolean(kb.canManageAccess)}
        loadGrants={loadGrants}
        loadDirectory={loadDirectory}
        upsertGrant={(body) => api.upsertKbGrant(kb.id, body)}
        deleteGrant={(principalId) => api.deleteKbGrant(kb.id, principalId)}
        onChanged={onChanged}
      />
    </Modal>
  );
}
