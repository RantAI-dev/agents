//! Whether `rantai-kb` accepts the API key this server was given.
//!
//! A key that lacks a scope is not an outage: uploads keep working while nothing can be found or
//! read. So it is asked for at startup, and shown by `GET /v1/kb/capabilities`.

use std::time::{Duration, Instant};

use agents_kb::{KEY_SCOPES, KbConfigProblem, KeyCheck, RantaiKbService};
use tokio::sync::Mutex;

use crate::AppState;

/// How long an answer is shown, so that a page that asks often does not double its calls.
const TTL: Duration = Duration::from_secs(60);

/// The last answer, and when it came.
#[derive(Debug, Default)]
pub struct KbKeyCheck {
    last: Mutex<Option<(Instant, KeyCheck)>>,
}

impl KbKeyCheck {
    /// Callers that come at the same time wait for one answer.
    pub(super) async fn ask(&self, service: &RantaiKbService) -> KeyCheck {
        let mut last = self.last.lock().await;
        if let Some((at, answer)) = *last
            && at.elapsed() < TTL
        {
            return answer;
        }
        let answer = service.check_key().await;
        if last.is_none_or(|(_, before)| before != answer) {
            log(answer);
        }
        *last = Some((Instant::now(), answer));
        answer
    }
}

fn log(answer: KeyCheck) {
    match answer {
        KeyCheck::Accepted => tracing::info!("rantai-kb accepts our API key"),
        KeyCheck::Unknown => {
            tracing::warn!("rantai-kb did not say whether it accepts our API key");
        }
        KeyCheck::Refused(KbConfigProblem::KeyRejected) => tracing::error!(
            needed_scopes = KEY_SCOPES,
            "rantai-kb does not accept RANTAI_KB_API_KEY; set a key of this service for \
             agents-server and agents-worker"
        ),
        KeyCheck::Refused(KbConfigProblem::KeyScopeMissing) => tracing::error!(
            needed_scopes = KEY_SCOPES,
            "the key in RANTAI_KB_API_KEY lacks a scope, so knowledge can be neither searched nor \
             read; give it every needed scope"
        ),
    }
}

/// Asks once the server starts, and again every minute until the service has answered.
pub async fn check_knowledge_key(state: AppState) {
    let Some(service) = state.rantai_kb else {
        return;
    };
    while state.kb_key_check.ask(&service).await == KeyCheck::Unknown {
        tokio::time::sleep(TTL).await;
    }
}
