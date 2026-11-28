//! Sandbox execution contract: resource quotas and KVM/gVisor driver selection.

use agents_kernel::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use utoipa::ToSchema;

use crate::{HostSandboxCapabilities, SandboxDriver};

pub const DEFAULT_MAX_MEMORY_MIB: u32 = 512;
pub const HARD_MAX_MEMORY_MIB: u32 = 2048;
pub const DEFAULT_MAX_VCPUS: u8 = 1;
pub const HARD_MAX_VCPUS: u8 = 4;
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub const HARD_MAX_TIMEOUT_MS: u64 = 120_000;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 1_048_576;

/// Resource ceiling for one untrusted sandbox run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct SandboxQuota {
    pub max_memory_mib: u32,
    pub max_vcpus: u8,
    pub timeout_ms: u64,
    pub egress_deny_all: bool,
    pub max_output_bytes: usize,
}

impl Default for SandboxQuota {
    fn default() -> Self {
        Self {
            max_memory_mib: DEFAULT_MAX_MEMORY_MIB,
            max_vcpus: DEFAULT_MAX_VCPUS,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            egress_deny_all: true,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

/// Whether egress may be loosened by an explicit admin decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuotaPolicy {
    /// Untrusted Prism build: egress must be denied.
    UntrustedPrism,
    /// An admin explicitly approved egress for this sandbox.
    AdminEgressOverride,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SandboxError {
    #[error("no sandbox driver is available on this host")]
    Unavailable,
    #[error("invalid sandbox quota field: {field}")]
    InvalidQuota { field: &'static str },
    #[error("egress deny-all is required for untrusted Prism builds")]
    EgressRequired,
}

impl SandboxError {
    /// Maps a sandbox failure to the published API error code.
    #[must_use]
    pub const fn error_code(self) -> ErrorCode {
        match self {
            Self::Unavailable => ErrorCode::SandboxUnavailable,
            Self::InvalidQuota { .. } | Self::EgressRequired => ErrorCode::InvalidRequest,
        }
    }
}

impl From<SandboxError> for ApiError {
    fn from(err: SandboxError) -> Self {
        Self::new(err.error_code())
    }
}

/// Validates a quota with the safe default used for untrusted Prism builds.
pub fn validate_quota(quota: &SandboxQuota) -> Result<(), SandboxError> {
    validate_quota_with_policy(quota, QuotaPolicy::UntrustedPrism)
}

/// Validates a quota under an explicit trust policy.
///
/// # Errors
/// Returns `SandboxError::InvalidQuota` for zero/over-cap values and
/// `SandboxError::EgressRequired` when an untrusted build requests egress.
pub fn validate_quota_with_policy(
    quota: &SandboxQuota,
    policy: QuotaPolicy,
) -> Result<(), SandboxError> {
    if quota.max_memory_mib == 0 || quota.max_memory_mib > HARD_MAX_MEMORY_MIB {
        return Err(SandboxError::InvalidQuota {
            field: "maxMemoryMib",
        });
    }
    if quota.max_vcpus == 0 || quota.max_vcpus > HARD_MAX_VCPUS {
        return Err(SandboxError::InvalidQuota { field: "maxVcpus" });
    }
    if quota.timeout_ms == 0 || quota.timeout_ms > HARD_MAX_TIMEOUT_MS {
        return Err(SandboxError::InvalidQuota { field: "timeoutMs" });
    }
    if quota.max_output_bytes == 0 {
        return Err(SandboxError::InvalidQuota {
            field: "maxOutputBytes",
        });
    }
    if policy == QuotaPolicy::UntrustedPrism && !quota.egress_deny_all {
        return Err(SandboxError::EgressRequired);
    }
    Ok(())
}

/// Selects the strongest available driver, falling back to gVisor then failing closed.
///
/// # Errors
/// Returns `SandboxError::Unavailable` when neither KVM nor `runsc` can serve the run.
pub fn select_driver(
    caps: HostSandboxCapabilities,
    require_reflink_cow: bool,
    has_xfs_reflink: bool,
) -> Result<SandboxDriver, SandboxError> {
    if caps.has_kvm && (!require_reflink_cow || has_xfs_reflink) {
        return Ok(SandboxDriver::CubeSandboxKvm);
    }
    if caps.has_runsc {
        return Ok(SandboxDriver::GvisorRunsc);
    }
    Err(SandboxError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(has_kvm: bool, has_runsc: bool) -> HostSandboxCapabilities {
        HostSandboxCapabilities {
            has_kvm,
            has_runsc,
            selected_driver: SandboxDriver::Unavailable,
        }
    }

    #[test]
    fn default_quota_is_valid() {
        let quota = SandboxQuota::default();
        assert_eq!(quota.max_memory_mib, 512);
        assert_eq!(quota.max_vcpus, 1);
        assert_eq!(quota.timeout_ms, 30_000);
        assert!(quota.egress_deny_all);
        assert_eq!(quota.max_output_bytes, 1_048_576);
        assert_eq!(validate_quota(&quota), Ok(()));
    }

    #[test]
    fn missing_quota_fields_default_wire_safe() {
        let quota: SandboxQuota = serde_json::from_str("{}").unwrap_or_default();
        assert_eq!(quota, SandboxQuota::default());
        let unknown: Result<SandboxQuota, _> = serde_json::from_str(r#"{"bogus":1}"#);
        assert!(unknown.is_err());
    }

    #[test]
    fn quota_rejects_zero_values() {
        let quota = SandboxQuota {
            max_memory_mib: 0,
            ..SandboxQuota::default()
        };
        assert_eq!(
            validate_quota(&quota),
            Err(SandboxError::InvalidQuota {
                field: "maxMemoryMib"
            })
        );
        let quota = SandboxQuota {
            max_vcpus: 0,
            ..SandboxQuota::default()
        };
        assert_eq!(
            validate_quota(&quota),
            Err(SandboxError::InvalidQuota { field: "maxVcpus" })
        );
        let quota = SandboxQuota {
            timeout_ms: 0,
            ..SandboxQuota::default()
        };
        assert_eq!(
            validate_quota(&quota),
            Err(SandboxError::InvalidQuota { field: "timeoutMs" })
        );
        let quota = SandboxQuota {
            max_output_bytes: 0,
            ..SandboxQuota::default()
        };
        assert_eq!(
            validate_quota(&quota),
            Err(SandboxError::InvalidQuota {
                field: "maxOutputBytes"
            })
        );
    }

    #[test]
    fn quota_rejects_over_cap_values_and_accepts_caps() {
        let quota = SandboxQuota {
            max_memory_mib: HARD_MAX_MEMORY_MIB + 1,
            ..SandboxQuota::default()
        };
        assert_eq!(
            validate_quota(&quota),
            Err(SandboxError::InvalidQuota {
                field: "maxMemoryMib"
            })
        );
        let quota = SandboxQuota {
            max_vcpus: HARD_MAX_VCPUS + 1,
            ..SandboxQuota::default()
        };
        assert_eq!(
            validate_quota(&quota),
            Err(SandboxError::InvalidQuota { field: "maxVcpus" })
        );
        let quota = SandboxQuota {
            timeout_ms: HARD_MAX_TIMEOUT_MS + 1,
            ..SandboxQuota::default()
        };
        assert_eq!(
            validate_quota(&quota),
            Err(SandboxError::InvalidQuota { field: "timeoutMs" })
        );

        let quota = SandboxQuota {
            max_memory_mib: HARD_MAX_MEMORY_MIB,
            max_vcpus: HARD_MAX_VCPUS,
            timeout_ms: HARD_MAX_TIMEOUT_MS,
            ..SandboxQuota::default()
        };
        assert_eq!(validate_quota(&quota), Ok(()));
    }

    #[test]
    fn untrusted_prism_requires_egress_deny_all() {
        let quota = SandboxQuota {
            egress_deny_all: false,
            ..SandboxQuota::default()
        };
        assert_eq!(validate_quota(&quota), Err(SandboxError::EgressRequired));
        assert_eq!(
            validate_quota_with_policy(&quota, QuotaPolicy::AdminEgressOverride),
            Ok(())
        );
    }

    #[test]
    fn kvm_is_preferred_when_available() {
        assert_eq!(
            select_driver(caps(true, true), false, false),
            Ok(SandboxDriver::CubeSandboxKvm)
        );
        assert_eq!(
            select_driver(caps(true, false), true, true),
            Ok(SandboxDriver::CubeSandboxKvm)
        );
    }

    #[test]
    fn reflink_requirement_falls_back_to_gvisor() {
        assert_eq!(
            select_driver(caps(true, true), true, false),
            Ok(SandboxDriver::GvisorRunsc)
        );
        assert_eq!(
            select_driver(caps(false, true), false, true),
            Ok(SandboxDriver::GvisorRunsc)
        );
    }

    #[test]
    fn no_driver_maps_to_sandbox_unavailable_503() {
        assert_eq!(
            select_driver(caps(false, false), false, false),
            Err(SandboxError::Unavailable)
        );
        assert_eq!(
            SandboxError::Unavailable.error_code(),
            ErrorCode::SandboxUnavailable
        );
        assert_eq!(ErrorCode::SandboxUnavailable.status(), 503);
        let api_error = ApiError::from(SandboxError::Unavailable);
        assert_eq!(api_error.code, ErrorCode::SandboxUnavailable);
        assert_eq!(
            select_driver(caps(true, false), true, false),
            Err(SandboxError::Unavailable)
        );
    }
}
