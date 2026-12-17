//! Request validation for Motion edit proposals: bounded threads and instruction text.

use std::collections::BTreeSet;

use agents_kernel::{ApiError, ErrorCode};
use agents_worker::motion::{MAX_INSTRUCTION_CHARS, MAX_PROPOSAL_THREADS};

use super::motion_proposal_dto::MotionProposalThreadRef;

pub(super) fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

pub(super) fn validate_thread_refs(refs: &[MotionProposalThreadRef]) -> Result<(), ApiError> {
    if refs.is_empty() || refs.len() > MAX_PROPOSAL_THREADS {
        return Err(invalid());
    }
    let mut seen = BTreeSet::new();
    for reference in refs {
        if reference.thread_revision <= 0
            || reference.placement_revision <= 0
            || !seen.insert(reference.root_id)
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) fn validate_instruction(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(text) = raw.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    if text.chars().count() > MAX_INSTRUCTION_CHARS {
        return Err(invalid());
    }
    Ok(Some(text.to_owned()))
}
