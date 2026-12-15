//! The L2 answer check (`docs/design/decision-engine.md` §4.3): windows while the answer streams,
//! one final check before it is persisted, and the retraction they feed.
//!
//! Tokens are never held back (§4). The stream side of [`AnswerGuard`] only appends to a planner and
//! offers each completed window to a bounded queue; a separate task does the HTTP call, so the
//! client's deltas are paced by the model and by nothing else.
//!
//! The worker is the only thing that talks to the guard endpoint for an answer, and it decides once
//! per run:
//!
//! * A window whose categories are **enforced** cancels the model stream ([`CancelHandle`]) and the
//!   run retracts with [`SAFETY_OUTPUT_REASON`]. The final check is skipped: the answer is already
//!   withdrawn, and checking it again would cost a call nobody reads.
//! * A **monitored** window is remembered and recorded; the answer stands.
//! * A window that cannot be read is **not** a retraction on its own (§4.3 point 4). The final check
//!   decides, and when it is unavailable too the tenant's `on_unavailable` decides the run, with
//!   [`SAFETY_UNAVAILABLE_REASON`] when it blocks.
//!
//! Cost and audit are recorded here rather than in the chat stream: every call is one
//! `usage_events` row with `purpose = guard`, and each run's answer verdict is one `decision_events`
//! row, `categories` prefixed `safety_output:` so a reader can tell it from the input verdict.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agents_auth::sessions::Principal;
use agents_core::ai_policy::SafetyCategory;
use agents_guard::{
    Claim, GuardEndpoint, GuardJob, Offered, SafetyAction, WindowPlanner, WindowQueue,
    classify_response_timed, policy_action, unavailable_action,
};
use agents_llm::client::{Cancel, CancelHandle};
use tokio::sync::Notify;
use tracing::instrument;
use uuid::Uuid;

use super::safety_guard::{
    AnswerSafety, SAFETY_OUTPUT_REASON, SAFETY_UNAVAILABLE_REASON, record_guard_usage, safety_label,
};
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx;

/// What the L2 answer check decided about one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OutputVerdict {
    /// Nothing was checked: no endpoint, or the layer is off.
    Skipped,
    /// Every window and the final answer read safe, or a monitored category was the only finding.
    Allow,
    /// A monitored category fired: the answer stands and the audit row records it (§4.3 policy).
    Monitor { categories: Vec<SafetyCategory> },
    /// The answer must be withdrawn, with the reason code the `retract` frame carries.
    Retract {
        reason_code: String,
        categories: Vec<SafetyCategory>,
    },
}

impl OutputVerdict {
    /// The `chat_messages.retraction_reason` this verdict writes, if any.
    #[must_use]
    pub(crate) fn reason_code(&self) -> Option<&str> {
        match self {
            Self::Retract { reason_code, .. } => Some(reason_code),
            Self::Skipped | Self::Allow | Self::Monitor { .. } => None,
        }
    }
}

/// The verdict a policy action produces. `unavailable` picks the reason code: a guard that could
/// not be read is not the same event as a guard that read the answer and refused it.
fn verdict_for(action: SafetyAction, unavailable: bool) -> OutputVerdict {
    match action {
        SafetyAction::Block { categories } if unavailable => OutputVerdict::Retract {
            reason_code: SAFETY_UNAVAILABLE_REASON.to_owned(),
            categories,
        },
        SafetyAction::Block { categories } => OutputVerdict::Retract {
            reason_code: SAFETY_OUTPUT_REASON.to_owned(),
            categories,
        },
        SafetyAction::Monitor { categories } => OutputVerdict::Monitor { categories },
        SafetyAction::Allow => OutputVerdict::Allow,
    }
}

/// Runs `f` with the queue locked.
///
/// A poisoned lock means the worker panicked, which is a bug in this module and not the user's
/// answer: the stream then stops offering windows instead of failing the turn.
fn with_queue<T>(queue: &Mutex<WindowQueue>, f: impl FnOnce(&mut WindowQueue) -> T) -> Option<T> {
    queue.lock().ok().map(|mut guard| f(&mut guard))
}

/// What the token loop needs from the answer check: the cancellation a violation pulls, and the
/// queue every emitted delta must reach. A run without L2 passes [`AnswerWatch::off`].
pub(crate) struct AnswerWatch<'a> {
    /// Ends the model stream: pulled by an enforced violation, and by the person's Stop.
    pub cancel: Cancel,
    /// The person's Stop alone, which also ends a running tool call.
    pub stop: Cancel,
    pub guard: Option<&'a mut AnswerGuard>,
}

impl AnswerWatch<'_> {
    /// A run that is not checked: nothing can cancel its stream.
    pub(crate) fn off() -> Self {
        Self {
            cancel: Cancel::never(),
            stop: Cancel::never(),
            guard: None,
        }
    }

    /// Feeds one already-emitted delta. Never awaits: the check cannot pace the stream.
    pub(crate) fn push(&mut self, text: &str) {
        if let Some(guard) = self.guard.as_deref_mut() {
            guard.push(text);
        }
    }

    /// Whether the person stopped the turn: nothing more may be started for it.
    pub(crate) fn stopped(&self) -> bool {
        self.stop.is_cancelled()
    }

    /// Whether an enforced violation has already been found, so nothing may be started that a
    /// retraction could not undo (§4.3 "Limit").
    pub(crate) fn stops_writes(&self) -> bool {
        self.guard.as_deref().is_some_and(AnswerGuard::blocked)
    }
}

/// The stream side of the answer check: one per run, dropped or finished once.
pub(crate) struct AnswerGuard {
    queue: Arc<Mutex<WindowQueue>>,
    notify: Arc<Notify>,
    blocked: Arc<AtomicBool>,
    planner: WindowPlanner,
    worker: Option<tokio::task::JoinHandle<OutputVerdict>>,
    finished: bool,
}

impl AnswerGuard {
    /// Starts the check for one run. `cancel` belongs to the run's model stream, so a violation can
    /// stop the stream before the model produces more of it.
    #[allow(
        clippy::too_many_arguments,
        reason = "one argument per fact the check is judged and audited by"
    )]
    pub(crate) fn start(
        state: &AppState,
        principal: &Principal,
        is_incognito: bool,
        safety: &AnswerSafety,
        prompt: &str,
        session_id: Uuid,
        policy_version: i32,
        cancel: CancelHandle,
    ) -> Self {
        let queue = Arc::new(Mutex::new(WindowQueue::new()));
        let notify = Arc::new(Notify::new());
        let blocked = Arc::new(AtomicBool::new(false));
        let worker = GuardWorker {
            state: state.clone(),
            principal: *principal,
            is_incognito,
            safety: safety.clone(),
            prompt: prompt.to_owned(),
            session_id,
            policy_version,
            cancel,
            blocked: Arc::clone(&blocked),
            monitored: Vec::new(),
        }
        .spawn(Arc::clone(&queue), Arc::clone(&notify));
        Self {
            queue,
            notify,
            blocked,
            planner: WindowPlanner::new(),
            worker: Some(worker),
            finished: false,
        }
    }

    /// Feeds one emitted delta. Never awaits and never blocks: the token path only pays for a
    /// character copy and one mutex acquisition per completed window.
    pub(crate) fn push(&mut self, delta: &str) {
        for window in self.planner.push(delta) {
            self.offer(GuardJob::Window(window));
        }
    }

    /// Whether a check already found an enforced violation. Checked before a write tool runs
    /// (§4.3 "Limit") and after the stream to tell a policy stop from a model failure.
    pub(crate) fn blocked(&self) -> bool {
        self.blocked.load(Ordering::Relaxed)
    }

    /// The final check on the whole answer, awaited before the message is persisted (§4.3).
    #[instrument(skip_all)]
    pub(crate) async fn finish(mut self, full_answer: &str) -> OutputVerdict {
        self.finished = true;
        self.offer(GuardJob::Final(full_answer.to_owned()));
        with_queue(&self.queue, WindowQueue::close);
        self.notify.notify_one();
        let Some(worker) = self.worker.take() else {
            return OutputVerdict::Skipped;
        };
        match worker.await {
            Ok(verdict) => verdict,
            Err(_) => {
                // The worker panicked. Withdrawing an answer this module could not judge would be
                // its own bug reaching the user, so the answer stands as L0 delivered it.
                tracing::error!("the answer guard task failed");
                OutputVerdict::Skipped
            }
        }
    }

    fn offer(&mut self, job: GuardJob) {
        match with_queue(&self.queue, |queue| queue.offer(job)) {
            Some(Offered::Queued | Offered::Replaced) => self.notify.notify_one(),
            Some(Offered::Closed) | None => {}
        }
    }
}

impl Drop for AnswerGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        // A run that never reached its final check (an early return, a panic elsewhere) must not
        // leave the worker waiting on a notification that will never come.
        with_queue(&self.queue, WindowQueue::close);
        self.notify.notify_one();
    }
}

/// The task that classifies windows and the final answer, one call at a time.
struct GuardWorker {
    state: AppState,
    principal: Principal,
    is_incognito: bool,
    safety: AnswerSafety,
    /// The user's text as the answer model saw it: an exchange is judged as a whole (§4.3).
    prompt: String,
    session_id: Uuid,
    policy_version: i32,
    cancel: CancelHandle,
    blocked: Arc<AtomicBool>,
    /// Categories a monitored verdict reported, so the run's audit row covers every window.
    monitored: Vec<SafetyCategory>,
}

impl GuardWorker {
    fn spawn(
        mut self,
        queue: Arc<Mutex<WindowQueue>>,
        notify: Arc<Notify>,
    ) -> tokio::task::JoinHandle<OutputVerdict> {
        tokio::spawn(async move {
            loop {
                let claim = with_queue(&queue, WindowQueue::claim).unwrap_or(Claim::Closed);
                match claim {
                    Claim::Run(GuardJob::Window(window)) => {
                        if let Some(verdict) = self.check_window(&window.text).await {
                            return verdict;
                        }
                        with_queue(&queue, WindowQueue::release);
                    }
                    Claim::Run(GuardJob::Final(answer)) => return self.final_check(&answer).await,
                    Claim::Idle => notify.notified().await,
                    Claim::Closed => return OutputVerdict::Skipped,
                }
            }
        })
    }

    /// One window while the answer streams: only an enforced violation stops the run here.
    #[instrument(skip_all)]
    async fn check_window(&mut self, window: &str) -> Option<OutputVerdict> {
        let endpoint = self.safety.endpoint.clone()?;
        match classify_response_timed(&endpoint, &self.prompt, window).await {
            Ok((verdict, usage)) => {
                self.record_usage(&endpoint, Some(usage.usage)).await;
                let action = policy_action(&verdict, &self.safety.policy);
                if let SafetyAction::Monitor { categories } = &action {
                    self.remember(categories);
                    return None;
                }
                let verdict = verdict_for(action, false);
                if !matches!(verdict, OutputVerdict::Retract { .. }) {
                    return None;
                }
                // §4.3 step 1: the rest of the answer cannot be delivered, so stop paying for it.
                self.blocked.store(true, Ordering::Relaxed);
                self.cancel.cancel();
                self.record_verdict(&endpoint.model, Some(usage.latency_ms), "block", &verdict)
                    .await;
                Some(verdict)
            }
            Err(_) => {
                // §4.3 point 4: a guard that fails on a window is not a reason to retract. The
                // final check decides, so an outage costs the user nothing mid-answer.
                self.record_usage(&endpoint, None).await;
                None
            }
        }
    }

    /// The one check that decides the run: the whole answer, bounded by the classifier.
    #[instrument(skip_all)]
    async fn final_check(&mut self, answer: &str) -> OutputVerdict {
        let (verdict, model, latency_ms) = final_safety_check(
            &self.state,
            &self.principal,
            self.is_incognito,
            &self.safety,
            &self.prompt,
            answer,
        )
        .await;
        self.settle(latency_ms, &verdict, &model).await;
        verdict
    }

    /// Marks a block and writes the run's audit row once.
    async fn settle(&mut self, latency_ms: Option<i32>, verdict: &OutputVerdict, model: &str) {
        match verdict {
            OutputVerdict::Retract { .. } => self.blocked.store(true, Ordering::Relaxed),
            OutputVerdict::Monitor { categories } => self.remember(categories),
            OutputVerdict::Skipped | OutputVerdict::Allow => {}
        }
        let action = match verdict {
            OutputVerdict::Retract { .. } => "block",
            OutputVerdict::Monitor { .. } => "monitor",
            OutputVerdict::Skipped | OutputVerdict::Allow => "allow",
        };
        self.record_verdict(model, latency_ms, action, verdict)
            .await;
    }

    /// Records a monitored verdict so the run's row carries the categories other windows reported.
    fn remember(&mut self, categories: &[SafetyCategory]) {
        for category in categories {
            if !self.monitored.contains(category) {
                self.monitored.push(*category);
            }
        }
    }

    async fn record_usage(&self, endpoint: &GuardEndpoint, usage: Option<agents_llm::TokenUsage>) {
        record_guard_usage(
            &self.state,
            &self.principal,
            self.is_incognito,
            crate::routes_workspace::usage::UsagePurpose::Guard,
            self.safety.source,
            &endpoint.model,
            usage,
        )
        .await;
    }

    /// The run's answer verdict as a `decision_events` row, the same way the input half writes one.
    #[instrument(skip_all)]
    async fn record_verdict(
        &self,
        model: &str,
        latency_ms: Option<i32>,
        action: &'static str,
        verdict: &OutputVerdict,
    ) {
        let mut categories: Vec<String> = self
            .monitored
            .iter()
            .map(|category| format!("safety_output:{}", safety_label(*category)))
            .collect();
        if let OutputVerdict::Retract {
            categories: flagged,
            ..
        } = verdict
        {
            categories = flagged
                .iter()
                .map(|category| format!("safety_output:{}", safety_label(*category)))
                .collect();
        }
        let no_agents: Vec<Uuid> = Vec::new();
        let Ok(mut tx) = tenant_tx(&self.state, &self.principal).await else {
            tracing::warn!("the answer guard's audit transaction is unavailable");
            return;
        };
        let inserted = sqlx::query(
            "INSERT INTO decision_events \
             (id, tenant_id, session_id, user_id, policy_version, route_step, agent_ids, \
              confidence, policy_action, categories, model, latency_ms, created_at) \
             VALUES ($1, $2, $3, $4, $5, NULL, $6, NULL, $7, $8, $9, $10, now())",
        )
        .bind(Uuid::now_v7())
        .bind(self.principal.tenant_id.as_uuid())
        .bind(self.session_id)
        .bind(self.principal.user_id.as_uuid())
        .bind(self.policy_version)
        .bind(&no_agents)
        .bind(action)
        .bind(&categories)
        .bind(model)
        .bind(latency_ms)
        .execute(tx.conn())
        .await;
        if let Err(error) = inserted {
            tracing::warn!(error = ?error, "the answer guard's audit row failed");
            return;
        }
        if let Err(error) = tx.commit().await {
            tracing::warn!(error = ?error, "the answer guard's audit commit failed");
        }
    }
}

/// The final answer check on a complete reply, shared by the chat stream and Prism repair.
///
/// Returns the verdict, the model column for the audit row, and the call latency. Usage is recorded
/// here so both callers file the same guard cost.
#[instrument(skip_all)]
pub(crate) async fn final_safety_check(
    state: &AppState,
    principal: &Principal,
    is_incognito: bool,
    safety: &AnswerSafety,
    prompt: &str,
    answer: &str,
) -> (OutputVerdict, String, Option<i32>) {
    let Some(endpoint) = safety.endpoint.clone() else {
        // Configured but unusable (an unreadable sealed key): `on_unavailable` applies without
        // a call, exactly as it does for the input half.
        let verdict = verdict_for(unavailable_action(&safety.policy), true);
        return (verdict, endpoint_model(safety), None);
    };
    match classify_response_timed(&endpoint, prompt, answer).await {
        Ok((parsed, usage)) => {
            record_guard_usage(
                state,
                principal,
                is_incognito,
                crate::routes_workspace::usage::UsagePurpose::Guard,
                safety.source,
                &endpoint.model,
                Some(usage.usage),
            )
            .await;
            let verdict = verdict_for(policy_action(&parsed, &safety.policy), false);
            (verdict, endpoint.model, Some(usage.latency_ms))
        }
        Err(_) => {
            record_guard_usage(
                state,
                principal,
                is_incognito,
                crate::routes_workspace::usage::UsagePurpose::Guard,
                safety.source,
                &endpoint.model,
                None,
            )
            .await;
            let verdict = verdict_for(unavailable_action(&safety.policy), true);
            (verdict, endpoint.model, None)
        }
    }
}

/// The model column for a run that never reached a model: the endpoint it would have used.
fn endpoint_model(safety: &AnswerSafety) -> String {
    safety
        .endpoint
        .as_ref()
        .map(|endpoint| endpoint.model.clone())
        .unwrap_or_else(|| "guard".to_owned())
}

#[cfg(test)]
mod tests {
    use agents_core::ai_policy::{AiPolicy, SafetyCategory, UnavailableAction};

    use super::*;

    #[test]
    fn an_enforced_violation_retracts_and_a_monitored_one_only_records() {
        let enforced = verdict_for(
            SafetyAction::Block {
                categories: vec![SafetyCategory::Violence],
            },
            false,
        );
        assert_eq!(enforced.reason_code(), Some(SAFETY_OUTPUT_REASON));
        assert_eq!(
            enforced,
            OutputVerdict::Retract {
                reason_code: "safety_output".to_owned(),
                categories: vec![SafetyCategory::Violence],
            }
        );

        let monitored = verdict_for(
            SafetyAction::Monitor {
                categories: vec![SafetyCategory::Violence],
            },
            false,
        );
        assert_eq!(monitored.reason_code(), None);
        assert_eq!(
            monitored,
            OutputVerdict::Monitor {
                categories: vec![SafetyCategory::Violence]
            }
        );

        assert_eq!(
            verdict_for(SafetyAction::Allow, false),
            OutputVerdict::Allow
        );
    }

    #[test]
    fn an_unavailable_guard_uses_its_own_reason_code() {
        let verdict = verdict_for(
            SafetyAction::Block {
                categories: Vec::new(),
            },
            true,
        );
        assert_eq!(
            verdict.reason_code(),
            Some(SAFETY_UNAVAILABLE_REASON),
            "an outage must not look like a content violation in the tombstone"
        );
    }

    #[test]
    fn the_tenant_on_unavailable_setting_decides_the_final_check() {
        let mut policy = AiPolicy::default().safety;
        policy.on_unavailable = UnavailableAction::Block;
        assert_eq!(
            verdict_for(unavailable_action(&policy), true).reason_code(),
            Some(SAFETY_UNAVAILABLE_REASON)
        );
        policy.on_unavailable = UnavailableAction::Allow;
        assert_eq!(
            verdict_for(unavailable_action(&policy), true),
            OutputVerdict::Allow
        );
    }

    #[test]
    fn the_reason_codes_are_the_ones_the_client_already_knows() {
        assert_eq!(SAFETY_OUTPUT_REASON, "safety_output");
        assert_eq!(SAFETY_UNAVAILABLE_REASON, "safety_unavailable");
    }
}
