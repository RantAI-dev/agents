//! Which backend answers one turn's decision, and what to do when it cannot
//! (`docs/design/decision-engine.md` §5.1).
//!
//! The tenant picks one of two engines in Admin → AI policy. Both produce the same
//! [`Decision`], so nothing downstream knows which one ran:
//!
//! - [`RouterEngine::Llm`] — the prompt in §5 to the tenant's `nano` chat model.
//! - [`RouterEngine::DecisionModel`] — typed questions to a Decisions API model, which the tenant
//!   also picks by id (`routing.decisionModel`).
//!
//! Two behaviours live here and nowhere else:
//!
//! 1. **Failover.** If the decision model times out or errors, that turn is retried once on the
//!    language model inside the same 1.2 s budget, so routing and the topic check never silently
//!    disappear (§5.1). The retry happens only when the first call *failed*, not when it answered
//!    "nothing fits": that is an answer, and re-asking would override it.
//! 2. **Comparison.** `routing.compare` runs the engine the tenant did not pick on the same turn
//!    ([`DecisionComparison`]). It is detached and collected after the answer has been decided, so
//!    it can never change the route, the verdict or the first token the user sees.
//!
//! Accounting is here too, because a comparison is billed like any other decision call.

use std::time::{Duration, Instant};

use agents_auth::sessions::Principal;
use agents_core::ai_policy::{AiPolicy, GuardMode, RouterEngine, RoutingPolicy};
use agents_core::decision::{
    Candidate, Decision, DecisionInput, Role, RouteContext, build_decisions_request,
    build_messages, complete_abstention, parse_decision, parse_decisions_response, questions_revs,
    resolve_route, response_schema, system_prompt_rev,
};
use agents_kernel::AgentId;
use agents_llm::TokenUsage;
use agents_llm::client::{JsonCallLimits, JsonResponseFormat};
use agents_llm::decision_model::{
    DECISION_MODEL_FAMILY, DEFAULT_DECISION_MODEL, DEFAULT_DECISION_MODEL_TIMEOUT,
    DEFAULT_DECISION_MODEL_URL, DecisionModelClient, DecisionModelConfig,
};
use tracing::{instrument, warn};
use uuid::Uuid;

use super::chat_replies::{build_llm_request, resolve_model_for_turn};
use super::usage::{SideUsage, UsagePurpose, record_side_usage};
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx;

/// The platform's decision-model endpoint, read once at startup from the server environment and
/// never served to a client: only `available` and the *default model id* leave the server (§5.1).
///
/// The key is deliberately in the same struct as the URL: both come from operator config, and
/// neither is ever serialized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionModelPlatform {
    /// The Decisions API endpoint, path included.
    pub url: String,
    /// The model id a tenant gets when it has not picked one (`RANTAI_DECISION_MODEL`).
    pub model: String,
    pub api_key: String,
    pub timeout: Duration,
    /// Where the model catalog is read from. `None` when the endpoint is not OpenRouter's Decisions
    /// API (TypeSafe's native `/v1/systemone` serves one model and lists none), so the catalog is
    /// just [`Self::model`].
    pub catalog_url: Option<String>,
}

impl DecisionModelPlatform {
    /// Reads `RANTAI_DECISION_MODEL_*`, falling back to `OPENROUTER_API_KEY` for the key.
    ///
    /// `None` when there is no key: that is *unavailable*, not broken. A tenant then stays on the
    /// language model, and the admin route refuses to select the decision model at all.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let api_key = ["RANTAI_DECISION_MODEL_API_KEY", "OPENROUTER_API_KEY"]
            .into_iter()
            .filter_map(|name| std::env::var(name).ok())
            .map(|value| value.trim().to_owned())
            .find(|value| !value.is_empty())?;
        let url = env_trimmed("RANTAI_DECISION_MODEL_URL")
            .unwrap_or_else(|| DEFAULT_DECISION_MODEL_URL.to_owned());
        let model = env_trimmed("RANTAI_DECISION_MODEL")
            .unwrap_or_else(|| DEFAULT_DECISION_MODEL.to_owned());
        let timeout = std::env::var("RANTAI_DECISION_MODEL_TIMEOUT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map(|ms| ms.clamp(100, 10_000))
            .map(Duration::from_millis)
            .unwrap_or(DEFAULT_DECISION_MODEL_TIMEOUT);
        let catalog_url =
            env_trimmed("RANTAI_DECISION_MODEL_CATALOG_URL").or_else(|| default_catalog_url(&url));
        Some(Self {
            url,
            model,
            api_key,
            timeout,
            catalog_url,
        })
    }

    /// The transport for one turn: the tenant's model when it picked one, else the platform's.
    #[must_use]
    pub fn client_for(&self, model: Option<&str>) -> DecisionModelClient {
        DecisionModelClient::new(DecisionModelConfig {
            url: self.url.clone(),
            model: model
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .unwrap_or(&self.model)
                .to_owned(),
            api_key: self.api_key.clone(),
            timeout: self.timeout,
            // Operator config is trusted exactly like `RANTAI_LLM_BASE_URL`: a stub on 127.0.0.1
            // is a normal development setup. A tenant-supplied URL would not be.
            allow_loopback: agents_llm::decision_model::is_loopback_url(&self.url),
        })
    }

    /// The model id a turn with this policy actually sends.
    #[must_use]
    pub fn model_for(&self, routing: &RoutingPolicy) -> String {
        routing
            .decision_model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .unwrap_or(&self.model)
            .to_owned()
    }

    #[must_use]
    pub fn family() -> &'static str {
        DECISION_MODEL_FAMILY
    }
}

fn env_trimmed(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// OpenRouter's model catalog, derived from the Decisions API origin. A native TypeSafe endpoint
/// (`…/v1/systemone`) has no catalog to list, so nothing is derived for it.
#[must_use]
pub fn default_catalog_url(decisions_url: &str) -> Option<String> {
    let (scheme, rest) = decisions_url.split_once("://")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let is_openrouter_surface = path.starts_with("api/");
    if !is_openrouter_surface {
        return None;
    }
    Some(format!(
        "{scheme}://{authority}/api/v1/models?output_modalities=decisions"
    ))
}

/// One decision call and what accounting needs to file it.
#[derive(Debug, Clone)]
pub(crate) struct EngineAnswer {
    /// The engine that produced this answer. A failover records the engine that answered, so the
    /// audit row names the backend the route actually came from.
    pub engine: RouterEngine,
    /// The parsed decision, or `None` when the call failed or its answer was unreadable.
    pub decision: Option<Decision>,
    pub usage: Option<TokenUsage>,
    /// The provider's own price for this call, in micro-USD, when it reported one.
    pub cost_micro_usd: i64,
    /// The model id the request named. Recorded on the decision row and the usage row.
    pub model: String,
    pub provider_family: &'static str,
    pub latency_ms: i32,
    /// Whether the answer carries a usable decision. A call that reached the provider and produced
    /// `standaloneQuery` only is *not* a usable answer.
    pub answered: bool,
    /// Router-prompt provenance for the audit row (§3): set by the runner that built the
    /// prompt, `None` when no prompt was ever sent.
    pub prompt_rev: Option<String>,
}

/// What the turn's decision phase produced.
pub(crate) struct DecisionOutcome {
    /// The answer the turn uses. `None` only when no engine was asked at all.
    pub answer: Option<EngineAnswer>,
    /// The engine the route actually came from. Recorded on `decision_events.engine`. A failover
    /// records the language model it fell back to, never the engine that produced nothing.
    pub engine: RouterEngine,
    /// The detached comparison, present only when `routing.compare` is on and the tenant's engine
    /// answered on its own.
    pub comparison: Option<DecisionComparison>,
}

impl EngineAnswer {
    /// A call that was never made, because the phase budget was gone.
    fn unanswered(engine: RouterEngine) -> Self {
        Self {
            engine,
            decision: None,
            usage: None,
            cost_micro_usd: 0,
            model: String::new(),
            provider_family: if engine == RouterEngine::DecisionModel {
                DecisionModelPlatform::family()
            } else {
                "local"
            },
            latency_ms: 0,
            answered: false,
            prompt_rev: None,
        }
    }
}

impl DecisionOutcome {
    /// The turn asked nothing: a fixed chat with no topic layer to apply. The record still names
    /// the engine the tenant would have used, because a row with no decision call has no engine to
    /// name and the column is not nullable.
    #[must_use]
    pub(crate) fn not_asked(engine: RouterEngine) -> Self {
        Self {
            answer: None,
            engine,
            comparison: None,
        }
    }
}

/// The decision phase's documented budget (§5). A language model router answers the routing
/// benchmark in 1.4 s (median) and 2.5 s (p90); at 1.2 s most Auto turns fell back to the default.
const DEFAULT_DECISION_PHASE_BUDGET: Duration = Duration::from_secs(3);

/// Below this there is no point starting a retry: a call that has almost no time cannot answer, and
/// spending it would delay the fallback the turn is going to take anyway.
const MIN_RETRY_BUDGET: Duration = Duration::from_millis(100);

/// A comparison running beside the turn. Its result is collected *after* the route is decided, so
/// it can never change it — see [`collect_comparison`].
pub(crate) struct DecisionComparison {
    engine: RouterEngine,
    handle: tokio::task::JoinHandle<Option<ComparisonAnswer>>,
}

/// What the other engine would have routed to, and how long it took.
#[derive(Debug, Clone)]
pub(crate) struct ComparisonAnswer {
    pub engine: RouterEngine,
    /// The agent it would have run. `None` when it produced no decision, so there is nothing to
    /// agree or disagree about.
    pub agent: Option<AgentId>,
    pub latency_ms: i32,
}

impl ComparisonAnswer {
    /// Whether both engines picked the same agent. `None` when there is no comparison to make.
    #[must_use]
    pub(crate) fn agreed_with(&self, primary: Option<Uuid>) -> Option<bool> {
        let shadow = self.agent?;
        Some(primary == Some(shadow.as_uuid()))
    }
}

/// How one decision phase may run: the chat default, or a routing test's measured call.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DecideOptions {
    /// Run exactly this engine instead of the tenant's configured one (routing tests compare the
    /// two engines before switching). The caller validates the deployment can run it.
    pub engine_override: Option<RouterEngine>,
    /// Retry once on the other engine when the decision model produces no answer (§5.1). Off for
    /// test overrides: the point is to measure the engine that was asked.
    pub allow_failover: bool,
    /// Run the comparison beside the turn. Always off for tests.
    pub allow_compare: bool,
    /// Usage purpose the calls are filed under (`decision` for chat, `eval` for routing tests).
    pub purpose: UsagePurpose,
}

impl Default for DecideOptions {
    fn default() -> Self {
        Self {
            engine_override: None,
            allow_failover: true,
            allow_compare: true,
            purpose: UsagePurpose::Decision,
        }
    }
}

/// One turn's decision work: the tenant's engine, the failover, and the optional comparison,
/// with explicit engine, failover, comparison and accounting choices.
#[instrument(skip_all)]
pub(crate) async fn decide_turn_with_options(
    state: &AppState,
    principal: &Principal,
    is_incognito: bool,
    input: &DecisionInput<'_>,
    default_agent_id: AgentId,
    options: &DecideOptions,
) -> DecisionOutcome {
    let routing = &input.policy.routing;
    let started = Instant::now();
    // A stored policy can name an engine this deployment no longer runs (an operator dropped the
    // key, or the tenant was configured on Cloud and moved on-prem). Routing that turn on the
    // language model is the §5.1 fallback, not an error.
    let configured = match options.engine_override {
        Some(engine) => engine,
        None => effective_engine(state, routing),
    };
    let answer = run_engine(
        state,
        input,
        configured,
        decision_budget(state),
        default_agent_id,
    )
    .await;
    record_engine_usage(state, principal, is_incognito, options.purpose, &answer).await;
    let (answer, engine, fell_back) = match (configured, answer) {
        (RouterEngine::DecisionModel, answer) if options.allow_failover && !answer.answered => {
            warn!(
                model = %answer.model,
                latency_ms = answer.latency_ms,
                "decision model produced no answer; retrying this turn on the language model"
            );
            // Only what is left of the phase: a decision model that spent the whole budget leaves
            // none, and the turn then takes the §3.1 fallback rather than waiting twice.
            let remaining = decision_budget(state).saturating_sub(started.elapsed());
            let fallback = if remaining >= MIN_RETRY_BUDGET {
                run_engine(state, input, RouterEngine::Llm, remaining, default_agent_id).await
            } else {
                EngineAnswer::unanswered(RouterEngine::Llm)
            };
            record_engine_usage(state, principal, is_incognito, options.purpose, &fallback).await;
            (fallback, RouterEngine::Llm, true)
        }
        (_, answer) => {
            let engine = answer.engine;
            (answer, engine, false)
        }
    };
    // A comparison of the engine that failed with the one that answered is not a comparison, and a
    // second call to a backend that just timed out would spend the tenant's credits to prove it.
    let comparison = (!fell_back && options.allow_compare && routing.compare).then(|| {
        spawn_comparison(
            state,
            principal,
            is_incognito,
            options.purpose,
            engine.other(),
            default_agent_id,
            input,
        )
    });
    DecisionOutcome {
        answer: Some(answer),
        engine,
        comparison,
    }
}

/// The engine a tenant actually gets on this deployment: the single resolution of `None`
/// ("automatic") and of an explicit choice whose backend this deployment cannot run.
///
/// A stored policy can name `decision_model` on a server that has no key (the tenant moved from
/// Cloud to on-prem, or the operator dropped the key). Routing that turn on the language model is
/// the §5.1 fallback, not an error: the admin route refuses the combination, so this is the case
/// where a row predates the configuration change.
#[must_use]
pub(crate) fn effective_engine(state: &AppState, routing: &RoutingPolicy) -> RouterEngine {
    match RouterEngine::resolve(routing.engine, state.decision_model.is_some()) {
        RouterEngine::DecisionModel if state.decision_model.is_none() => RouterEngine::Llm,
        engine => engine,
    }
}

/// One bounded call to one engine. A failure is not an error: the caller decides what a missing
/// answer means (§5).
#[instrument(skip_all)]
async fn run_engine(
    state: &AppState,
    input: &DecisionInput<'_>,
    engine: RouterEngine,
    budget: Duration,
    default_agent_id: AgentId,
) -> EngineAnswer {
    match engine {
        RouterEngine::Llm => run_llm(state, input, budget).await,
        RouterEngine::DecisionModel => run_decision_model(state, input, default_agent_id).await,
    }
}

/// The language-model half of §5: the prompt, a strict JSON schema and the shared parser.
///
/// `budget` is what is left of the decision phase, so a retry after a failed decision-model call
/// cannot double the time the user waits for a route (§5.1).
async fn run_llm(state: &AppState, input: &DecisionInput<'_>, budget: Duration) -> EngineAnswer {
    let model = llm_decision_model(state);
    let started = Instant::now();
    let (system, prompt) = build_messages(input);
    let Some((client, request, provider_family)) =
        build_llm_request(state, &prompt, &model, &system, &[], &[], &[], None)
    else {
        return EngineAnswer {
            engine: RouterEngine::Llm,
            decision: None,
            usage: None,
            cost_micro_usd: 0,
            model,
            provider_family: "local",
            latency_ms: elapsed_ms(started),
            answered: false,
            prompt_rev: Some(system_prompt_rev()),
        };
    };
    let request = request
        .with_response_format(JsonResponseFormat::schema(
            "decision",
            response_schema(input.candidates),
        ))
        .without_thinking();
    let limits = JsonCallLimits::new(budget, budget);
    let completion = client.complete_json(&request, limits).await;
    let latency_ms = elapsed_ms(started);
    let decision = completion
        .as_ref()
        .ok()
        .and_then(|done| parse_decision(&done.value, input.candidates, &input.policy.topics));
    let answered = decision
        .as_ref()
        .is_some_and(|decision| !decision.route.choices.is_empty() || decision.policy.is_some());
    EngineAnswer {
        engine: RouterEngine::Llm,
        decision,
        usage: completion.ok().map(|done| done.usage),
        cost_micro_usd: 0,
        model,
        provider_family,
        latency_ms,
        answered,
        prompt_rev: Some(system_prompt_rev()),
    }
}

/// The decision-model half of §5.1: typed questions out, probabilities back.
async fn run_decision_model(
    state: &AppState,
    input: &DecisionInput<'_>,
    default_agent_id: AgentId,
) -> EngineAnswer {
    let Some(platform) = state.decision_model.as_deref() else {
        return EngineAnswer {
            engine: RouterEngine::DecisionModel,
            decision: None,
            usage: None,
            cost_micro_usd: 0,
            model: String::new(),
            provider_family: DecisionModelPlatform::family(),
            latency_ms: 0,
            answered: false,
            prompt_rev: None,
        };
    };
    let client = platform.client_for(input.policy.routing.decision_model.as_deref());
    let model = client.config().model.clone();
    let request = build_decisions_request(input, &model);
    let started = Instant::now();
    let result = client.decide(&request.body).await;
    let latency_ms = elapsed_ms(started);
    let (decision, usage, cost) = match &result {
        Ok(response) => {
            let mut decision = parse_decisions_response(
                &response.value,
                &request.options,
                input.current_agent,
                &input.policy.topics,
            );
            // F2: only a complete decision-model distribution sets abstention; the language
            // model path never does, so its behaviour cannot change.
            if let Some(decision) = decision.as_mut() {
                decision.route.abstain =
                    complete_abstention(&response.value, &request.options, default_agent_id);
            }
            (
                decision,
                Some(response.usage.usage),
                response.usage.cost_micro_usd.unwrap_or(0),
            )
        }
        Err(error) => {
            warn!(error = ?error, "decision model call failed");
            (None, None, 0)
        }
    };
    let answered = decision.is_some();
    EngineAnswer {
        engine: RouterEngine::DecisionModel,
        decision,
        usage,
        cost_micro_usd: cost,
        model,
        provider_family: DecisionModelPlatform::family(),
        latency_ms,
        answered,
        // The questions this turn actually asked, mirroring `build_decisions_request`.
        prompt_rev: Some(questions_revs(
            input.policy.topics.injection_check,
            input.policy.topics.mode != GuardMode::Off
                && !input.policy.topics.deny_topics.is_empty(),
        )),
    }
}

/// The model one language-model decision call uses: `RANTAI_LLM_DECISION_MODEL`, else `nano` (§5).
fn llm_decision_model(state: &AppState) -> String {
    std::env::var("RANTAI_LLM_DECISION_MODEL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| resolve_model_for_turn(state, Some("nano"), false))
}

fn elapsed_ms(started: Instant) -> i32 {
    i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX)
}

/// Files one call's cost in its own transaction, after the turn's read transaction committed.
///
/// Accounting never fails the turn: the answer the tenant already paid for matters more than a
/// missing usage row, which is logged instead.
pub(crate) async fn record_engine_usage(
    state: &AppState,
    principal: &Principal,
    is_incognito: bool,
    purpose: UsagePurpose,
    answer: &EngineAnswer,
) {
    let Some(usage) = answer.usage else {
        return;
    };
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        warn!("decision usage transaction unavailable");
        return;
    };
    let recorded = record_side_usage(
        &mut tx,
        SideUsage {
            agent_id: None,
            is_incognito,
            provider_family: answer.provider_family,
            catalog_model: &answer.model,
            purpose,
            cost_micro_usd: answer.cost_micro_usd,
        },
        usage,
    )
    .await;
    if let Err(error) = recorded {
        warn!(error = ?error, "decision usage record failed");
        return;
    }
    if let Err(error) = tx.commit().await {
        warn!(error = ?error, "decision usage commit failed");
    }
}

/// Starts the other engine on the same input. It runs detached: the caller collects it only after
/// the route is decided ([`collect_comparison`]), which is what keeps it off the user's path.
fn spawn_comparison(
    state: &AppState,
    principal: &Principal,
    is_incognito: bool,
    purpose: UsagePurpose,
    engine: RouterEngine,
    default_agent_id: AgentId,
    input: &DecisionInput<'_>,
) -> DecisionComparison {
    let job = ComparisonJob {
        state: state.clone(),
        principal: *principal,
        is_incognito,
        purpose,
        engine,
        candidates: input.candidates.to_vec(),
        current_agent: input.current_agent,
        history: input.history.to_vec(),
        user_text: input.user_text.to_owned(),
        policy: input.policy.clone(),
        routing: input.policy.routing.clone(),
        default_agent_id,
    };
    DecisionComparison {
        engine,
        handle: tokio::spawn(job.run()),
    }
}

/// The owned half of a comparison. Nothing here can influence the turn it runs beside.
struct ComparisonJob {
    state: AppState,
    principal: Principal,
    is_incognito: bool,
    purpose: UsagePurpose,
    engine: RouterEngine,
    candidates: Vec<Candidate>,
    current_agent: Option<AgentId>,
    history: Vec<(Role, String)>,
    user_text: String,
    policy: AiPolicy,
    routing: RoutingPolicy,
    default_agent_id: AgentId,
}

impl ComparisonJob {
    #[instrument(skip_all)]
    async fn run(self) -> Option<ComparisonAnswer> {
        let ComparisonJob {
            state,
            principal,
            is_incognito,
            purpose,
            engine,
            candidates,
            current_agent,
            history,
            user_text,
            policy,
            routing,
            default_agent_id,
        } = self;
        let input = DecisionInput {
            candidates: &candidates,
            current_agent,
            history: &history,
            user_text: &user_text,
            policy: &policy,
        };
        let answer = run_engine(
            &state,
            &input,
            engine,
            decision_budget(&state),
            default_agent_id,
        )
        .await;
        record_engine_usage(&state, &principal, is_incognito, purpose, &answer).await;
        let primary = answer.decision.as_ref().map(|decision| {
            resolve_route(
                Some(decision),
                &RouteContext {
                    candidates: &candidates,
                    current_agent,
                    routing: &routing,
                    default_agent_id,
                },
            )
            .primary
        });
        Some(ComparisonAnswer {
            engine,
            agent: primary,
            latency_ms: answer.latency_ms,
        })
    }
}

/// Waits for the comparison, bounded by the budget it was given.
///
/// This is called *after* the answer has been streamed and the route has been decided, so it can
/// never delay a token, the chosen agent or the verdict — only the closing `done` frame, and only
/// by what is left of the comparison's own deadline. The alternative, awaiting it beside the
/// primary, would add its latency to every compared turn; dropping it outright would lose the
/// record the comparison exists for.
pub(crate) async fn collect_comparison(
    comparison: Option<DecisionComparison>,
    budget: Duration,
) -> Option<ComparisonAnswer> {
    let comparison = comparison?;
    match tokio::time::timeout(budget, comparison.handle).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(error)) => {
            warn!(
                engine = comparison.engine.label(),
                ?error,
                "decision comparison failed"
            );
            None
        }
        Err(_) => {
            warn!(
                engine = comparison.engine.label(),
                "decision comparison outlived its budget and was dropped"
            );
            None
        }
    }
}

/// The whole decision phase's budget: the JSON call's documented total (§5), or the platform's own
/// timeout when an operator set a longer one. Both engines share it, so switching backends cannot
/// change the latency the turn is planned around.
fn decision_budget(state: &AppState) -> Duration {
    state
        .decision_model
        .as_deref()
        .map_or(DEFAULT_DECISION_PHASE_BUDGET, |platform| {
            platform.timeout.max(DEFAULT_DECISION_PHASE_BUDGET)
        })
}

/// How long a comparison is given after the answer is decided. The call itself is bounded by the
/// decision budget, so this only bounds a task that outlived its own deadline.
pub(crate) fn comparison_budget(state: &AppState) -> Duration {
    decision_budget(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_url_is_derived_only_for_the_decisions_api() {
        assert_eq!(
            default_catalog_url("https://openrouter.ai/api/alpha/decisions").as_deref(),
            Some("https://openrouter.ai/api/v1/models?output_modalities=decisions")
        );
        // A native TypeSafe endpoint serves one model and lists none.
        assert_eq!(
            default_catalog_url("https://api.typesafe.ai/v1/systemone"),
            None
        );
        assert_eq!(default_catalog_url("not a url"), None);
    }

    #[test]
    fn the_tenant_model_wins_over_the_platform_default() {
        let platform = DecisionModelPlatform {
            url: "https://openrouter.ai/api/alpha/decisions".to_owned(),
            model: DEFAULT_DECISION_MODEL.to_owned(),
            api_key: "key".to_owned(),
            timeout: DEFAULT_DECISION_MODEL_TIMEOUT,
            catalog_url: None,
        };
        let mut routing = AiPolicy::default().routing;
        assert_eq!(platform.model_for(&routing), DEFAULT_DECISION_MODEL);
        routing.decision_model = Some("google/gemini-decision-1".to_owned());
        assert_eq!(platform.model_for(&routing), "google/gemini-decision-1");
        assert_eq!(
            platform
                .client_for(routing.decision_model.as_deref())
                .config()
                .model,
            "google/gemini-decision-1"
        );
        // A blank stored id falls back rather than sending an empty model.
        routing.decision_model = Some("   ".to_owned());
        assert_eq!(platform.model_for(&routing), DEFAULT_DECISION_MODEL);
    }

    #[test]
    fn a_comparison_agrees_only_when_both_engines_named_the_same_agent() {
        let agent = AgentId::new();
        let answer = ComparisonAnswer {
            engine: RouterEngine::Llm,
            agent: Some(agent),
            latency_ms: 12,
        };
        assert_eq!(answer.agreed_with(Some(agent.as_uuid())), Some(true));
        assert_eq!(
            answer.agreed_with(Some(AgentId::new().as_uuid())),
            Some(false)
        );
        assert_eq!(answer.agreed_with(None), Some(false));
        let silent = ComparisonAnswer {
            agent: None,
            ..answer
        };
        assert_eq!(silent.agreed_with(Some(agent.as_uuid())), None);
    }
}
