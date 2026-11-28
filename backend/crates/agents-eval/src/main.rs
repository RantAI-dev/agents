//! Entry point: prints one concise JSON summary and exits non-zero on failure.

use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let summary = agents_eval::run_pr_replay_suite().await;
    match serde_json::to_string(&summary) {
        Ok(json) => println!("{json}"),
        Err(error) => println!("{{\"error\":\"summary serialization failed: {error}\"}}"),
    }
    if summary.failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
