-- Background Motion delivery (invites, proof frames, MP4 exports) revalidates a frozen asset grant
-- without an interactive session, so chat_sessions user-level RLS cannot be relied on directly.
-- This narrow SECURITY DEFINER predicate answers only whether the named actor still has a live
-- place binding in a live non-incognito chat.

CREATE OR REPLACE FUNCTION asset_chat_binding_placeable(
  p_tenant_id UUID,
  p_asset_id UUID,
  p_actor_user_id UUID
) RETURNS BOOLEAN
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
  SELECT EXISTS (
    SELECT 1
    FROM public.asset_bindings b
    JOIN public.chat_sessions s
      ON s.tenant_id = b.tenant_id AND s.id = b.chat_id
    WHERE b.tenant_id = p_tenant_id
      AND b.asset_id = p_asset_id
      AND b.scope_kind = 'chat_message'
      AND b.revoked_at IS NULL
      AND b.allowed_use = 'place'
      AND s.user_id = p_actor_user_id
      AND s.deleted_at IS NULL
      AND NOT s.is_incognito
      AND (s.expires_at IS NULL OR s.expires_at > now())
  );
$$;

REVOKE EXECUTE ON FUNCTION asset_chat_binding_placeable(UUID, UUID, UUID) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION asset_chat_binding_placeable(UUID, UUID, UUID)
  TO rantai_app, rantai_maintenance;
