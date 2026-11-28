//! Host preflight engine for the on-premise installer (blueprint §4.2, §7.3, §7.6).
//!
//! Pure logic: no I/O, no side effects. The CLI feeds it the result of a host probe.

use serde::{Deserialize, Serialize};

pub const MIN_FREE_DISK_GIB: u64 = 20;
pub const MIN_TOTAL_RAM_GIB: u64 = 8;

/// Observed host capabilities. `fsType` is reported for diagnostics; the sandbox decision
/// is driven by the XFS reflink probe rather than by the filesystem name alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostCheckInput {
    #[serde(alias = "has_kvm")]
    pub has_kvm: bool,
    #[serde(alias = "fs_type")]
    pub fs_type: String,
    #[serde(alias = "has_xfs_reflink")]
    pub has_xfs_reflink: bool,
    #[serde(alias = "has_runsc")]
    pub has_runsc: bool,
    #[serde(alias = "has_docker")]
    pub has_docker: bool,
    #[serde(alias = "free_disk_gib")]
    pub free_disk_gib: u64,
    #[serde(alias = "total_ram_gib")]
    pub total_ram_gib: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxBackend {
    CubeSandboxKvm,
    GvisorRunsc,
}

impl SandboxBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CubeSandboxKvm => "cube_sandbox_kvm",
            Self::GvisorRunsc => "gvisor_runsc",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreflightCheck {
    pub name: String,
    pub passed: bool,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreflightReport {
    pub passed: bool,
    pub selected_backend: Option<SandboxBackend>,
    pub checks: Vec<PreflightCheck>,
    pub warnings: Vec<String>,
}

fn check(name: &str, passed: bool, detail: String, remediation: Option<String>) -> PreflightCheck {
    PreflightCheck {
        name: name.to_owned(),
        passed,
        detail,
        remediation,
    }
}

/// Decide whether the host can run the on-premise stack and which sandbox backend to use.
///
/// Mandatory: Docker, >= 20 GiB free disk, >= 8 GiB RAM, and at least one usable
/// sandbox backend. CubeSandbox KVM wins over the gVisor fallback when both are usable.
pub fn evaluate_preflight(input: &HostCheckInput) -> PreflightReport {
    let mut warnings = Vec::new();
    let mut checks = Vec::with_capacity(4);

    checks.push(check(
        "docker",
        input.has_docker,
        format!("Docker Engine detected: {}", input.has_docker),
        if input.has_docker {
            None
        } else {
            Some(
                "Install Docker Engine 24+ and add the installer user to the docker group."
                    .to_owned(),
            )
        },
    ));

    checks.push(check(
        "free_disk",
        input.free_disk_gib >= MIN_FREE_DISK_GIB,
        format!(
            "Free disk: {} GiB (required >= {} GiB).",
            input.free_disk_gib, MIN_FREE_DISK_GIB
        ),
        if input.free_disk_gib >= MIN_FREE_DISK_GIB {
            None
        } else {
            Some(format!(
                "Free at least {MIN_FREE_DISK_GIB} GiB on the Docker data root before installing."
            ))
        },
    ));

    checks.push(check(
        "total_ram",
        input.total_ram_gib >= MIN_TOTAL_RAM_GIB,
        format!(
            "Total RAM: {} GiB (required >= {} GiB).",
            input.total_ram_gib, MIN_TOTAL_RAM_GIB
        ),
        if input.total_ram_gib >= MIN_TOTAL_RAM_GIB {
            None
        } else {
            Some(format!(
                "Provision at least {MIN_TOTAL_RAM_GIB} GiB of RAM for PostgreSQL 18, Redis, \
                 agents-server, agents-worker and the content origin."
            ))
        },
    ));

    let kvm_ready = input.has_kvm && input.has_xfs_reflink;
    let mut selected_backend = None;
    let sandbox_check = if kvm_ready {
        selected_backend = Some(SandboxBackend::CubeSandboxKvm);
        if !input.fs_type.eq_ignore_ascii_case("xfs") {
            warnings.push(format!(
                "Filesystem '{}' reported with XFS reflink enabled; CubeSandbox CoW snapshots \
                 require XFS mounted with reflink=1 on the sandbox volume.",
                input.fs_type
            ));
        }
        check(
            "sandbox_backend",
            true,
            format!(
                "Selected {} (KVM + XFS reflink=1).",
                SandboxBackend::CubeSandboxKvm.as_str()
            ),
            None,
        )
    } else if input.has_runsc {
        selected_backend = Some(SandboxBackend::GvisorRunsc);
        let mut missing = Vec::new();
        if !input.has_kvm {
            missing.push("/dev/kvm");
        }
        if !input.has_xfs_reflink {
            missing.push("XFS reflink=1");
        }
        warnings.push(format!(
            "Falling back to gVisor (runsc): {} unavailable. CubeSandbox requires /dev/kvm and \
             XFS reflink=1.",
            missing.join(" and ")
        ));
        check(
            "sandbox_backend",
            true,
            format!(
                "Selected {} fallback.",
                SandboxBackend::GvisorRunsc.as_str()
            ),
            None,
        )
    } else {
        check(
            "sandbox_backend",
            false,
            "No supported sandbox backend is available.".to_owned(),
            Some(
                "Enable /dev/kvm with an XFS reflink=1 sandbox volume, or install runsc (gVisor) \
                 and re-run preflight."
                    .to_owned(),
            ),
        )
    };
    checks.push(sandbox_check);

    let passed = checks.iter().all(|item| item.passed);
    PreflightReport {
        passed,
        selected_backend,
        checks,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy_input() -> HostCheckInput {
        HostCheckInput {
            has_kvm: true,
            fs_type: "xfs".to_owned(),
            has_xfs_reflink: true,
            has_runsc: false,
            has_docker: true,
            free_disk_gib: 64,
            total_ram_gib: 32,
        }
    }

    fn has_check(report: &PreflightReport, name: &str, passed: bool) -> bool {
        report
            .checks
            .iter()
            .any(|item| item.name == name && item.passed == passed)
    }

    fn check_detail<'a>(report: &'a PreflightReport, name: &str) -> Option<&'a str> {
        report
            .checks
            .iter()
            .find(|item| item.name == name)
            .map(|item| item.detail.as_str())
    }

    fn check_remediation<'a>(report: &'a PreflightReport, name: &str) -> Option<&'a str> {
        report
            .checks
            .iter()
            .find(|item| item.name == name)
            .and_then(|item| item.remediation.as_deref())
    }

    #[test]
    fn cube_sandbox_selected_when_kvm_and_reflink_available() -> Result<(), serde_json::Error> {
        let report = evaluate_preflight(&healthy_input());
        assert!(report.passed);
        assert_eq!(
            report.selected_backend,
            Some(SandboxBackend::CubeSandboxKvm)
        );
        assert!(has_check(&report, "sandbox_backend", true));
        assert_eq!(
            check_detail(&report, "sandbox_backend"),
            Some("Selected cube_sandbox_kvm (KVM + XFS reflink=1).")
        );
        assert!(report.warnings.is_empty());
        let json = serde_json::to_string(&report)?;
        assert!(json.contains("cube_sandbox_kvm"));
        Ok(())
    }

    #[test]
    fn gvisor_fallback_when_kvm_missing() {
        let mut input = healthy_input();
        input.has_kvm = false;
        input.has_runsc = true;
        let report = evaluate_preflight(&input);
        assert!(report.passed);
        assert_eq!(report.selected_backend, Some(SandboxBackend::GvisorRunsc));
        assert_eq!(report.warnings.len(), 1);
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("/dev/kvm"))
        );
    }

    #[test]
    fn gvisor_fallback_when_reflink_missing() {
        let mut input = healthy_input();
        input.has_xfs_reflink = false;
        input.has_runsc = true;
        let report = evaluate_preflight(&input);
        assert!(report.passed);
        assert_eq!(report.selected_backend, Some(SandboxBackend::GvisorRunsc));
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("XFS reflink=1"))
        );
    }

    #[test]
    fn gvisor_fallback_when_both_kvm_and_reflink_missing() {
        let mut input = healthy_input();
        input.has_kvm = false;
        input.has_xfs_reflink = false;
        input.has_runsc = true;
        let report = evaluate_preflight(&input);
        assert!(report.passed);
        assert_eq!(report.selected_backend, Some(SandboxBackend::GvisorRunsc));
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("/dev/kvm and XFS reflink=1"))
        );
    }

    #[test]
    fn no_backend_fails_with_clear_remediation() {
        let mut input = healthy_input();
        input.has_kvm = false;
        input.has_xfs_reflink = false;
        let report = evaluate_preflight(&input);
        assert!(!report.passed);
        assert_eq!(report.selected_backend, None);
        assert!(has_check(&report, "sandbox_backend", false));
        let remediation = check_remediation(&report, "sandbox_backend").unwrap_or("");
        assert!(remediation.contains("/dev/kvm"));
        assert!(remediation.contains("runsc"));
    }

    #[test]
    fn kvm_without_reflink_and_without_runsc_fails() {
        let mut input = healthy_input();
        input.has_xfs_reflink = false;
        let report = evaluate_preflight(&input);
        assert!(!report.passed);
        assert_eq!(report.selected_backend, None);
    }

    #[test]
    fn missing_docker_fails() {
        let mut input = healthy_input();
        input.has_docker = false;
        let report = evaluate_preflight(&input);
        assert!(!report.passed);
        assert!(has_check(&report, "docker", false));
        assert!(
            check_remediation(&report, "docker")
                .unwrap_or("")
                .contains("Docker Engine")
        );
    }

    #[test]
    fn disk_below_minimum_fails() {
        let mut input = healthy_input();
        input.free_disk_gib = MIN_FREE_DISK_GIB - 1;
        let report = evaluate_preflight(&input);
        assert!(!report.passed);
        assert!(has_check(&report, "free_disk", false));
    }

    #[test]
    fn ram_below_minimum_fails() {
        let mut input = healthy_input();
        input.total_ram_gib = MIN_TOTAL_RAM_GIB - 1;
        let report = evaluate_preflight(&input);
        assert!(!report.passed);
        assert!(has_check(&report, "total_ram", false));
    }

    #[test]
    fn exact_minimums_pass() {
        let mut input = healthy_input();
        input.free_disk_gib = MIN_FREE_DISK_GIB;
        input.total_ram_gib = MIN_TOTAL_RAM_GIB;
        assert!(evaluate_preflight(&input).passed);
    }

    #[test]
    fn all_failures_are_reported_together() {
        let input = HostCheckInput {
            has_kvm: false,
            fs_type: "ext4".to_owned(),
            has_xfs_reflink: false,
            has_runsc: false,
            has_docker: false,
            free_disk_gib: 1,
            total_ram_gib: 1,
        };
        let report = evaluate_preflight(&input);
        let failed = report.checks.iter().filter(|item| !item.passed).count();
        assert_eq!(failed, 4);
        assert!(report.checks.iter().all(|item| item.remediation.is_some()));
    }

    #[test]
    fn non_xfs_filesystem_is_reported_as_warning_not_failure() {
        let mut input = healthy_input();
        input.fs_type = "btrfs".to_owned();
        let report = evaluate_preflight(&input);
        assert!(report.passed);
        assert_eq!(
            report.selected_backend,
            Some(SandboxBackend::CubeSandboxKvm)
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("btrfs"))
        );
    }

    #[test]
    fn input_accepts_camel_case_and_snake_case_json() -> Result<(), serde_json::Error> {
        let camel = serde_json::from_str::<HostCheckInput>(
            r#"{"hasKvm":true,"fsType":"xfs","hasXfsReflink":true,"hasRunsc":false,"hasDocker":true,"freeDiskGib":64,"totalRamGib":32}"#,
        )?;
        let snake = serde_json::from_str::<HostCheckInput>(
            r#"{"has_kvm":true,"fs_type":"xfs","has_xfs_reflink":true,"has_runsc":false,"has_docker":true,"free_disk_gib":64,"total_ram_gib":32}"#,
        )?;
        assert_eq!(camel, snake);
        assert_eq!(camel, healthy_input());
        Ok(())
    }

    #[test]
    fn unknown_input_fields_are_rejected() {
        let result = serde_json::from_str::<HostCheckInput>(
            r#"{"hasKvm":true,"fsType":"xfs","hasXfsReflink":true,"hasRunsc":false,"hasDocker":true,"freeDiskGib":64,"totalRamGib":32,"whatsapp":true}"#,
        );
        assert!(result.is_err());
    }
}
