//! KnowledgePort delegating heavy multi-tenant document RAG exclusively to `rantai-kb` (M3).

use agents_kernel::TenantId;

pub trait KnowledgePort: Send + Sync {
    fn backend_name(&self, tenant_id: TenantId) -> &'static str;
}
