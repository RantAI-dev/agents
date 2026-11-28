//! Runtime-selected Cloud multi-bucket credit billing & Midtrans settlement (M5).

use agents_kernel::{RunId, TenantId};
use agents_runtime::{BillingError, BillingPort};

#[derive(Debug, Default, Clone, Copy)]
pub struct CloudBilling;

impl BillingPort for CloudBilling {
    fn reserve_attempt(&self, _tenant_id: TenantId, _run_id: RunId) -> Result<(), BillingError> {
        Ok(())
    }
}
