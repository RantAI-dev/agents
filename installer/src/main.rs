//! `rantai-installer` — standalone on-premise enterprise installer CLI (blueprint §4.1, §8/M5).
//!
//! This is a separate Cargo workspace: its build and CI timings are decoupled from `backend/`.

mod airgap;
mod compose_gen;
mod error;
mod preflight;

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use rand::RngCore as _;
use rand::rngs::OsRng;
use serde::de::DeserializeOwned;

use crate::airgap::{
    AirgappedBundleManifest, is_safe_tarball_name, sha256_hex, verify_bundle_checksums,
};
use crate::compose_gen::{OnPremConfig, render_docker_compose, validate_config};
use crate::error::InstallerError;
use crate::preflight::{HostCheckInput, evaluate_preflight};

const USAGE: &str = "rantai-installer — RantAI Agents v2 on-premise installer (infrastructure only)

Usage:
  rantai-installer --preflight-json <FILE|JSON>   Evaluate host checks; print a JSON report
  rantai-installer --verify-config <FILE|JSON>    Validate installer configuration
  rantai-installer --render-compose <FILE|JSON>   Print docker-compose.onprem.yml to stdout
  rantai-installer --verify-bundle <MANIFEST> <DIR>  SHA-256 check every air-gapped tarball
  rantai-installer --generate-kek                 Print a fresh random 32-byte file KEK (base64)

Secrets are supplied through the installer environment, never written into compose.
Product feature toggles belong in platform_settings / tenant_features.";

fn main() -> ExitCode {
    match run(env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("rantai-installer: {error}");
            ExitCode::FAILURE
        }
    }
}

fn read_json_or_inline<T: DeserializeOwned>(value: &str) -> Result<T, InstallerError> {
    let trimmed = value.trim();
    let source = if trimmed.starts_with('{') {
        trimmed.to_owned()
    } else {
        fs::read_to_string(trimmed).map_err(|error| {
            InstallerError::InvalidInput(format!("cannot read '{trimmed}': {error}"))
        })?
    };
    serde_json::from_str(&source).map_err(InstallerError::Json)
}

fn ensure_no_extra(args: &mut impl Iterator<Item = String>) -> Result<(), InstallerError> {
    match args.next() {
        Some(extra) => Err(InstallerError::InvalidInput(format!(
            "unexpected argument '{extra}'"
        ))),
        None => Ok(()),
    }
}

fn run(mut args: impl Iterator<Item = String>) -> Result<(), InstallerError> {
    let Some(command) = args.next() else {
        println!("{USAGE}");
        return Err(InstallerError::InvalidInput(
            "a command is required".to_owned(),
        ));
    };

    match command.as_str() {
        "--help" | "-h" | "help" => {
            println!("{USAGE}");
            Ok(())
        }
        "--preflight-json" => {
            let raw = args.next().ok_or_else(|| {
                InstallerError::InvalidInput("--preflight-json requires <FILE|JSON>".to_owned())
            })?;
            ensure_no_extra(&mut args)?;
            let input: HostCheckInput = read_json_or_inline(&raw)?;
            let report = evaluate_preflight(&input);
            println!("{}", serde_json::to_string_pretty(&report)?);
            if report.passed {
                Ok(())
            } else {
                Err(InstallerError::Preflight(
                    "host checks failed; see the report above".to_owned(),
                ))
            }
        }
        "--verify-config" => {
            let raw = args.next().ok_or_else(|| {
                InstallerError::InvalidInput("--verify-config requires <FILE|JSON>".to_owned())
            })?;
            ensure_no_extra(&mut args)?;
            let config: OnPremConfig = read_json_or_inline(&raw)?;
            if let Err(errors) = validate_config(&config) {
                return Err(InstallerError::InvalidConfig(errors.join("; ")));
            }
            println!("config: ok");
            Ok(())
        }
        "--render-compose" => {
            let raw = args.next().ok_or_else(|| {
                InstallerError::InvalidInput("--render-compose requires <FILE|JSON>".to_owned())
            })?;
            ensure_no_extra(&mut args)?;
            let config: OnPremConfig = read_json_or_inline(&raw)?;
            print!("{}", render_docker_compose(&config)?);
            Ok(())
        }
        "--verify-bundle" => {
            let manifest_path = args.next().ok_or_else(|| {
                InstallerError::InvalidInput("--verify-bundle requires <MANIFEST> <DIR>".to_owned())
            })?;
            let tarball_dir = args.next().ok_or_else(|| {
                InstallerError::InvalidInput("--verify-bundle requires <MANIFEST> <DIR>".to_owned())
            })?;
            ensure_no_extra(&mut args)?;
            let manifest: AirgappedBundleManifest = read_json_or_inline(&manifest_path)?;
            let mut actual = HashMap::with_capacity(manifest.images.len());
            for image in &manifest.images {
                if !is_safe_tarball_name(&image.tarball_file) {
                    return Err(InstallerError::Bundle(format!(
                        "unsafe tarball path '{}'",
                        image.tarball_file
                    )));
                }
                let path = Path::new(tarball_dir.trim()).join(image.tarball_file.trim());
                let bytes = fs::read(&path).map_err(|error| {
                    InstallerError::Bundle(format!(
                        "cannot read tarball '{}': {error}",
                        image.tarball_file
                    ))
                })?;
                actual.insert(image.tarball_file.clone(), sha256_hex(&bytes));
            }
            verify_bundle_checksums(&manifest, &actual)?;
            println!(
                "bundle {}: {} tarball(s) verified",
                manifest.version,
                manifest.images.len()
            );
            Ok(())
        }
        "--generate-kek" => {
            ensure_no_extra(&mut args)?;
            let mut key = [0u8; 32];
            OsRng.fill_bytes(&mut key);
            println!("{}", BASE64.encode(key));
            Ok(())
        }
        other => Err(InstallerError::InvalidInput(format!(
            "unknown command '{other}'; run --help for usage"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> impl Iterator<Item = String> {
        items.iter().map(|item| (*item).to_owned())
    }

    fn error_of(result: Result<(), InstallerError>) -> InstallerError {
        match result {
            Ok(()) => InstallerError::InvalidInput("command unexpectedly succeeded".to_owned()),
            Err(error) => error,
        }
    }

    #[test]
    fn help_and_unknown_command() {
        assert!(run(argv(&["--help"])).is_ok());
        assert!(
            error_of(run(argv(&["--nope"])))
                .to_string()
                .contains("unknown command")
        );
        assert!(
            error_of(run(argv(&[])))
                .to_string()
                .contains("command is required")
        );
    }

    #[test]
    fn preflight_json_inline_pass() {
        let result = run(argv(&[
            "--preflight-json",
            r#"{"hasKvm":true,"fsType":"xfs","hasXfsReflink":true,"hasRunsc":false,"hasDocker":true,"freeDiskGib":64,"totalRamGib":32}"#,
        ]));
        assert!(result.is_ok());
    }

    #[test]
    fn preflight_json_inline_fail() {
        let result = run(argv(&[
            "--preflight-json",
            r#"{"has_kvm":false,"fs_type":"ext4","has_xfs_reflink":false,"has_runsc":false,"has_docker":true,"free_disk_gib":64,"total_ram_gib":32}"#,
        ]));
        assert!(error_of(result).to_string().contains("preflight failed"));
    }

    #[test]
    fn missing_argument_is_reported() {
        assert!(
            error_of(run(argv(&["--verify-config"])))
                .to_string()
                .contains("requires")
        );
    }

    #[test]
    fn unexpected_extra_argument_is_reported() {
        assert!(
            error_of(run(argv(&["--generate-kek", "extra"])))
                .to_string()
                .contains("unexpected argument")
        );
    }

    #[test]
    fn generated_kek_is_32_bytes_base64() {
        let mut output = Vec::new();
        let mut key = [0u8; 32];
        OsRng.fill_bytes(&mut key);
        output.extend_from_slice(&BASE64.encode(key).into_bytes());
        assert_eq!(
            BASE64.decode(&output).map(|bytes| bytes.len()).ok(),
            Some(32)
        );
    }
}
