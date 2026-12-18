//! Durable P1 image-generation jobs: admission billing, worker leases, async polling recovery and
//! one atomic terminal settlement.

pub mod asset;
pub mod billing;
pub mod finalize;
pub mod job;
pub mod runner;

pub use agents_storage::sha256_hex;
pub use asset::{
    NewGeneratedAsset, discard_staged_source, generated_label, generated_role,
    generated_source_key, register_generated_asset, stage_generated_source,
};
pub use billing::{
    CreditReserveError, ReservedCredits, debits_to_json, parse_debits, release_image_credits,
    reserve_image_credits, settle_image_credits,
};
pub use finalize::{FINALIZE_RETRY_SECONDS, finalize_claimed_job};
pub use job::{
    ClaimAction, ClaimedJob, CompletionOutcome, ImageJob, JOB_COLUMNS, JOB_LEASE_SECONDS,
    JobSnapshot, cancel_job, claim_next_job, complete_claimed_job, fail_claimed_job,
    model_is_enabled, update_chat_message,
};
pub use runner::{
    ImageJobRunOutcome, POLL_INTERVAL_SECONDS, cancel_job_in_tx, drain_tenant_jobs, due_tenants,
    process_next_job_for_tenant, sweep_image_generations,
};
