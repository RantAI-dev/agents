//! Entry point: prints one concise JSON summary and exits non-zero on failure.
//!
//! `--suite pr` (the default) keeps the six-scenario replay output unchanged;
//! `--suite nightly` runs the report pinned by
//! `agents_eval::nightly::NIGHTLY_SCENARIO_COUNT` with Wilson 95% intervals.

use std::process::ExitCode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Suite {
    Pr,
    Nightly,
    MotionRender,
}

fn parse_suite(args: &[String]) -> Result<Suite, String> {
    let mut suite = Suite::Pr;
    let mut index = 0usize;
    while index < args.len() {
        let argument = args.get(index).map(String::as_str).unwrap_or("");
        match argument {
            "--suite" => {
                let value = args
                    .get(index.saturating_add(1))
                    .map(String::as_str)
                    .unwrap_or("");
                suite = match value {
                    "pr" => Suite::Pr,
                    "nightly" => Suite::Nightly,
                    "motion-render" => Suite::MotionRender,
                    other => return Err(format!("unknown suite: {other}")),
                };
                index = index.saturating_add(2);
            }
            "--suite=pr" => {
                suite = Suite::Pr;
                index = index.saturating_add(1);
            }
            "--suite=nightly" => {
                suite = Suite::Nightly;
                index = index.saturating_add(1);
            }
            "--suite=motion-render" => {
                suite = Suite::MotionRender;
                index = index.saturating_add(1);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(suite)
}

fn emit<T: serde::Serialize>(summary: &T) {
    match serde_json::to_string(summary) {
        Ok(json) => println!("{json}"),
        Err(error) => println!("{{\"error\":\"summary serialization failed: {error}\"}}"),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let suite = match parse_suite(&args) {
        Ok(suite) => suite,
        Err(message) => {
            let encoded = serde_json::to_string(&message)
                .unwrap_or_else(|_| "\"invalid arguments\"".to_owned());
            println!("{{\"error\":{encoded}}}");
            return ExitCode::FAILURE;
        }
    };
    let failed = match suite {
        Suite::Pr => {
            let summary = agents_eval::run_pr_replay_suite().await;
            emit(&summary);
            summary.failed
        }
        Suite::Nightly => {
            let summary = agents_eval::nightly::run_nightly_summary().await;
            emit(&summary);
            summary.failed
        }
        Suite::MotionRender => {
            let summary = agents_eval::motion_render::run_motion_render_suite();
            emit(&summary);
            summary.failed
        }
    };
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn default_and_explicit_pr_select_the_replay_suite() {
        assert_eq!(parse_suite(&args(&[])), Ok(Suite::Pr));
        assert_eq!(parse_suite(&args(&["--suite", "pr"])), Ok(Suite::Pr));
        assert_eq!(parse_suite(&args(&["--suite=pr"])), Ok(Suite::Pr));
    }

    #[test]
    fn nightly_accepts_both_argument_forms() {
        assert_eq!(
            parse_suite(&args(&["--suite", "nightly"])),
            Ok(Suite::Nightly)
        );
        assert_eq!(parse_suite(&args(&["--suite=nightly"])), Ok(Suite::Nightly));
    }

    #[test]
    fn unknown_arguments_fail_closed() {
        assert!(parse_suite(&args(&["--suite", "other"])).is_err());
        assert!(parse_suite(&args(&["--unknown"])).is_err());
        assert!(parse_suite(&args(&["--suite"])).is_err());
    }
}
