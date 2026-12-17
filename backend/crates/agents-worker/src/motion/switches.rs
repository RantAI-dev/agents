//! Pilot capability switches read from the server environment.
//!
//! Each variable must explicitly opt in with `on` or a comma-separated list of tenant UUIDs;
//! `off`, unset, blank, malformed and unlisted values fail closed. Reads are always outside these
//! switches; only new work is gated.

use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionCapability {
    Authoring,
    Review,
    Proposals,
    Export,
}

impl MotionCapability {
    #[must_use]
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::Authoring => "MOTION_AUTHORING",
            Self::Review => "MOTION_REVIEW",
            Self::Proposals => "MOTION_PROPOSALS",
            Self::Export => "MOTION_EXPORT",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MotionSwitches {
    pub authoring: bool,
    pub review: bool,
    pub proposals: bool,
    pub export: bool,
}

impl MotionSwitches {
    #[must_use]
    pub fn from_env(tenant_id: Uuid) -> Self {
        Self {
            authoring: capability_enabled(MotionCapability::Authoring, tenant_id),
            review: capability_enabled(MotionCapability::Review, tenant_id),
            proposals: capability_enabled(MotionCapability::Proposals, tenant_id),
            export: capability_enabled(MotionCapability::Export, tenant_id),
        }
    }

    #[must_use]
    pub const fn is_enabled(self, capability: MotionCapability) -> bool {
        match capability {
            MotionCapability::Authoring => self.authoring,
            MotionCapability::Review => self.review,
            MotionCapability::Proposals => self.proposals,
            MotionCapability::Export => self.export,
        }
    }
}

#[must_use]
pub fn capability_enabled(capability: MotionCapability, tenant_id: Uuid) -> bool {
    match std::env::var(capability.env_var()) {
        Ok(raw) => parse_switch(&raw, tenant_id),
        Err(_) => false,
    }
}

/// `MOTION_SCORECARD_STAFF`: comma-separated user UUIDs allowed to read the platform scorecard.
/// Unset or blank allows nobody; malformed values fail closed.
#[must_use]
pub fn scorecard_staff(user_id: Uuid) -> bool {
    match std::env::var("MOTION_SCORECARD_STAFF") {
        Ok(raw) => parse_staff_list(&raw, user_id),
        Err(_) => false,
    }
}

/// Parses the staff allowlist for one user. Empty and malformed values allow nobody.
#[must_use]
pub fn parse_staff_list(raw: &str, user_id: Uuid) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut matched = false;
    for token in trimmed.split(',') {
        let token = token.trim();
        if token.is_empty() {
            return false;
        }
        let Ok(id) = Uuid::parse_str(token) else {
            return false;
        };
        if id == user_id {
            matched = true;
        }
    }
    matched
}

/// Parses one switch value for a tenant. Unset/blank/malformed values fail closed.
#[must_use]
pub fn parse_switch(raw: &str, tenant_id: Uuid) -> bool {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("on") {
        return true;
    }
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.eq_ignore_ascii_case("off") {
        return false;
    }
    // A tenant list is an explicit allowlist: malformed lists and unlisted tenants deny.
    let mut matched = false;
    for token in trimmed.split(',') {
        let token = token.trim();
        if token.is_empty() {
            return false;
        }
        let Ok(id) = Uuid::parse_str(token) else {
            return false;
        };
        if id == tenant_id {
            matched = true;
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsing_requires_explicit_on_or_tenant_list() {
        let tenant = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);
        let other = Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_2222);

        assert!(!parse_switch("", tenant));
        assert!(!parse_switch("  ", tenant));
        assert!(parse_switch("on", tenant));
        assert!(parse_switch("ON", tenant));
        assert!(!parse_switch("off", tenant));
        assert!(!parse_switch("Off", tenant));
        assert!(!parse_switch(&other.to_string(), tenant));
        assert!(parse_switch(&format!("{other},{tenant}"), tenant));
        assert!(parse_switch(&format!(" {tenant} , {other} "), tenant));
        assert!(!parse_switch("not-a-list", tenant));
        assert!(!parse_switch(&format!("{tenant},not-a-uuid"), tenant));
        assert!(!parse_switch(&format!("{tenant},,"), tenant));
    }

    #[test]
    fn tenant_list_explicitly_denies_unlisted_tenants() {
        let listed = Uuid::from_u128(0x5555_5555_5555_4555_8555_5555_5555_5555);
        let unlisted = Uuid::from_u128(0x6666_6666_6666_4666_8666_6666_6666_6666);
        assert!(parse_switch(&listed.to_string(), listed));
        assert!(!parse_switch(&listed.to_string(), unlisted));
        assert!(!parse_switch(&format!("{listed},not-a-tenant"), unlisted));
    }

    #[test]
    fn staff_list_defaults_to_nobody_and_accepts_exact_user_uuids() {
        let staff = Uuid::from_u128(0x3333_3333_3333_4333_8333_3333_3333_3333);
        let other = Uuid::from_u128(0x4444_4444_4444_4444_8444_4444_4444_4444);
        assert!(!parse_staff_list("", staff));
        assert!(!parse_staff_list("  ", staff));
        assert!(!parse_staff_list(&other.to_string(), staff));
        assert!(parse_staff_list(&staff.to_string(), staff));
        assert!(parse_staff_list(&format!("{other},{staff}"), staff));
        assert!(parse_staff_list(&format!(" {staff} , {other} "), staff));
        assert!(!parse_staff_list("on", staff));
        assert!(!parse_staff_list(&format!("{staff},not-a-uuid"), staff));
        assert!(!parse_staff_list(&format!("{staff},,"), staff));
    }

    #[test]
    fn switch_vector_reads_each_capability() {
        let flags = MotionSwitches {
            authoring: true,
            review: false,
            proposals: true,
            export: false,
        };
        assert!(flags.is_enabled(MotionCapability::Authoring));
        assert!(!flags.is_enabled(MotionCapability::Review));
        assert!(flags.is_enabled(MotionCapability::Proposals));
        assert!(!flags.is_enabled(MotionCapability::Export));
        assert_eq!(MotionCapability::Authoring.env_var(), "MOTION_AUTHORING");
        assert_eq!(MotionCapability::Export.env_var(), "MOTION_EXPORT");
    }
}
