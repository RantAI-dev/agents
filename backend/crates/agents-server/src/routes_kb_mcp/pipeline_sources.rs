//! Which steps of a pipeline run were made from a source that its runner can no longer read.
//!
//! A search step names its sources next to their passages, and those are settled one by one. A later
//! step may have put a passage into a query, a text or the arguments of a tool, where nothing names
//! it any more. Such a step is withheld whole when any step it was made from, however far back, has
//! lost a source. What a step is made from is in the definition its run was started with; without
//! that definition, every step after a lost source counts.

use std::collections::{BTreeMap, HashMap, HashSet};

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, UserId};
use serde_json::Value;
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::doc_access::{DocRef, readable_documents};
use super::dto::{PipelineRunDto, PipelineStepDto};
use super::pipeline_execution::is_mcp_step;
use super::pipeline_mapping::referenced_steps;
use super::pipeline_store::load_steps_for_runs;
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx;
use crate::routes_workspace::citation_access::{collect_sources, settle_citations_in_json};
use crate::routes_workspace::common::internal;

/// Stands in for an error text of a withheld step.
const WITHHELD: &str = "Withheld: this step used a source you can no longer read.";
/// Why a run ends that would have to use such a source.
pub(super) const SOURCE_LOST: &str =
    "A source this step uses can no longer be read. Start the pipeline again.";

/// `(pipeline_id, version)`.
type Version = (Uuid, i32);

/// The steps whose output `step` takes something from. See `run_real_step`, which decides it.
fn inputs(step: &PipelineStepDto, index: usize) -> Vec<usize> {
    let mut inputs = Vec::new();
    let is_search = step.tool_name == "kb_search" && !is_mcp_step(step);
    // A search falls back to the step before it when its mapping gives no query.
    if step.input_mapping.is_none() || is_search {
        inputs.extend(index.checked_sub(1));
    }
    if let Some(mapping) = &step.input_mapping {
        referenced_steps(mapping, index, &mut inputs);
    }
    inputs
}

/// For each step, whether it was made from a step in `lost`.
fn made_from(definition: Option<&[PipelineStepDto]>, lost: &[bool]) -> Vec<bool> {
    let mut derived: Vec<bool> = Vec::with_capacity(lost.len());
    for index in 0..lost.len() {
        let is_lost = |input: usize| {
            lost.get(input).copied().unwrap_or(false)
                || derived.get(input).copied().unwrap_or(false)
        };
        let step = definition.and_then(|steps| steps.get(index));
        derived.push(match step {
            Some(step) => inputs(step, index).into_iter().any(is_lost),
            None => (0..index).any(is_lost),
        });
    }
    derived
}

fn sources_of(output: Option<&Value>) -> HashSet<DocRef> {
    let mut sources = HashSet::new();
    if let Some(output) = output {
        collect_sources(output, &mut sources);
    }
    sources
}

/// For each step of each run, whether it was made from a source `user` cannot read now.
async fn lost_steps(
    tx: &mut TenantTx<'_>,
    user: UserId,
    runs: &[(Version, Vec<Option<&Value>>)],
) -> Result<Vec<Vec<bool>>, ApiError> {
    let sources: Vec<Vec<HashSet<DocRef>>> = runs
        .iter()
        .map(|(_, outputs)| outputs.iter().map(|output| sources_of(*output)).collect())
        .collect();
    let all: HashSet<DocRef> = sources.iter().flatten().flatten().copied().collect();
    if all.is_empty() {
        return Ok(runs
            .iter()
            .map(|(_, outputs)| vec![false; outputs.len()])
            .collect());
    }
    let readable = readable_documents(tx, user, &all).await?;
    let versions: HashSet<Version> = runs.iter().map(|(version, _)| *version).collect();
    let definitions = definitions_of(tx, versions).await?;
    Ok(runs
        .iter()
        .zip(sources)
        .map(|((version, _), sources)| {
            let lost: Vec<bool> = sources
                .iter()
                .map(|sources| !sources.is_subset(&readable))
                .collect();
            made_from(definitions.get(version).map(Vec::as_slice), &lost)
        })
        .collect())
}

async fn definitions_of(
    tx: &mut TenantTx<'_>,
    versions: HashSet<Version>,
) -> Result<HashMap<Version, Vec<PipelineStepDto>>, ApiError> {
    let (pipelines, numbers): (Vec<Uuid>, Vec<i32>) = versions.into_iter().unzip();
    let rows: Vec<(Uuid, i32, Jsonb<Value>)> = sqlx::query_as(
        "SELECT v.pipeline_id, v.version, v.steps_json FROM pipeline_versions v \
         JOIN unnest($2::uuid[], $3::int[]) AS a(pipeline_id, version) \
           ON a.pipeline_id = v.pipeline_id AND a.version = v.version \
         WHERE v.tenant_id = $1",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(pipelines)
    .bind(numbers)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(rows
        .into_iter()
        .filter_map(|(pipeline, version, steps)| {
            Some(((pipeline, version), serde_json::from_value(steps.0).ok()?))
        })
        .collect())
}

/// Takes out of `runs` what `user` may not read now. `version` is the one each run was started with.
pub(super) async fn settle_runs(
    tx: &mut TenantTx<'_>,
    user: UserId,
    runs: &mut [PipelineRunDto],
) -> Result<(), ApiError> {
    let asked: Vec<(Version, Vec<Option<&Value>>)> = runs
        .iter()
        .map(|run| {
            let version = (run.pipeline_id, run.pipeline_version.unwrap_or_default());
            let outputs = run.step_states.iter().map(|step| step.output.as_ref());
            (version, outputs.collect())
        })
        .collect();
    let lost = lost_steps(tx, user, &asked).await?;
    for (run, lost) in runs.iter_mut().zip(lost) {
        for (step, is_lost) in run.step_states.iter_mut().zip(lost) {
            if !is_lost {
                continue;
            }
            step.output = None;
            step.output_withheld = Some(true);
            // A failed step ends its run with the same words.
            if step.error.is_some() {
                step.error = Some(WITHHELD.to_owned());
                run.error_summary = Some(WITHHELD.to_owned());
            }
        }
    }
    let mut outputs: Vec<&mut Value> = runs
        .iter_mut()
        .flat_map(|run| &mut run.step_states)
        .filter_map(|step| step.output.as_mut())
        .collect();
    settle_citations_in_json(tx, user, &mut outputs).await
}

/// For each step of a run, the steps whose sources a number in its text can mean: the nearest ones
/// with sources among what it was made from.
pub(super) async fn cited_steps(
    state: &AppState,
    principal: &Principal,
    run: &PipelineRunDto,
) -> Result<Vec<Vec<usize>>, ApiError> {
    let has_sources: Vec<bool> = run
        .step_states
        .iter()
        .map(|step| !sources_of(step.output.as_ref()).is_empty())
        .collect();
    if !has_sources.contains(&true) {
        return Ok(vec![Vec::new(); has_sources.len()]);
    }
    let version = (run.pipeline_id, run.pipeline_version.unwrap_or_default());
    let mut tx = tenant_tx(state, principal).await?;
    let mut definitions = definitions_of(&mut tx, HashSet::from([version])).await?;
    tx.commit().await.map_err(|_| internal())?;
    let steps = definitions.remove(&version).unwrap_or_default();
    Ok(nearest_sources(&steps, &has_sources))
}

fn nearest_sources(steps: &[PipelineStepDto], has_sources: &[bool]) -> Vec<Vec<usize>> {
    let mut cites: Vec<Vec<usize>> = Vec::with_capacity(has_sources.len());
    for index in 0..has_sources.len() {
        let mut own = Vec::new();
        for input in steps
            .get(index)
            .map_or_else(Vec::new, |step| inputs(step, index))
        {
            if has_sources.get(input) == Some(&true) {
                own.push(input);
            } else {
                own.extend(cites.get(input).into_iter().flatten());
            }
        }
        own.sort_unstable();
        own.dedup();
        cites.push(own);
    }
    cites
}

/// Whether step `index` would use a source that the runner cannot read now.
pub(super) async fn uses_a_lost_source(
    state: &AppState,
    principal: &Principal,
    version: Version,
    outputs: &[Option<Value>],
    index: usize,
) -> Result<bool, ApiError> {
    let outputs: Vec<Option<&Value>> = outputs.iter().map(Option::as_ref).collect();
    let mut tx = tenant_tx(state, principal).await?;
    let lost = lost_steps(&mut tx, principal.user_id, &[(version, outputs)]).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(lost
        .first()
        .and_then(|steps| steps.get(index))
        .copied()
        .unwrap_or(false))
}

/// Which of these steps, named as `{run_id}:{step_index}`, were made from a source `user` cannot
/// read now. One whose run is not there any more counts, because nothing can say so.
pub(super) async fn lost_origins<'a>(
    tx: &mut TenantTx<'_>,
    user: UserId,
    origins: impl Iterator<Item = &'a str>,
) -> Result<HashSet<&'a str>, ApiError> {
    let named: Vec<(&str, Option<(Uuid, usize)>)> = origins
        .map(|origin| {
            let parts = origin
                .split_once(':')
                .and_then(|(run, step)| Some((run.parse().ok()?, step.parse().ok()?)));
            (origin, parts)
        })
        .collect();
    if named.is_empty() {
        return Ok(HashSet::new());
    }
    let run_ids: Vec<Uuid> = named
        .iter()
        .filter_map(|(_, parts)| parts.map(|(run, _)| run))
        .collect();
    let versions: Vec<(Uuid, Uuid, i32)> = sqlx::query_as(
        "SELECT id, pipeline_id, pipeline_version FROM pipeline_runs \
         WHERE tenant_id = $1 AND id = ANY($2)",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(&run_ids)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let rows = load_steps_for_runs(tx, &run_ids).await?;
    let mut outputs: BTreeMap<Uuid, Vec<Option<&Value>>> = BTreeMap::new();
    for row in &rows {
        let output = row.output_json.as_ref().map(|json| &json.0);
        outputs.entry(row.run_id).or_default().push(output);
    }
    let runs: Vec<(Version, Vec<Option<&Value>>)> = versions
        .iter()
        .map(|(run, pipeline, version)| {
            let outputs = outputs.remove(run).unwrap_or_default();
            ((*pipeline, *version), outputs)
        })
        .collect();
    let lost = lost_steps(tx, user, &runs).await?;
    let by_run: HashMap<Uuid, Vec<bool>> =
        versions.iter().map(|(run, _, _)| *run).zip(lost).collect();
    Ok(named
        .into_iter()
        .filter(|(_, parts)| {
            parts
                .and_then(|(run, step)| by_run.get(&run)?.get(step).copied())
                .unwrap_or(true)
        })
        .map(|(origin, _)| origin)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn step(tool: &str, mapping: Value) -> PipelineStepDto {
        PipelineStepDto {
            index: None,
            name: "s".to_owned(),
            tool_name: tool.to_owned(),
            requires_approval: None,
            schema_sha256: None,
            args_hash: None,
            server_id: None,
            tool_id: None,
            kb_ids: None,
            input_mapping: (!mapping.is_null()).then_some(mapping),
        }
    }

    #[test]
    fn a_loss_reaches_every_step_that_was_made_from_it_and_no_other() {
        let steps = [
            step("kb_search", json!("{{input}}")),
            step("echo", json!("{{input}}")),
            step("mcp:post", json!({ "a": ["x {{steps.0.summary}}"] })),
            step("echo", Value::Null),
            step("kb_search", json!({ "query": "{{steps.1}}" })),
            step("mcp:post", json!({ "a": "{{steps.1}}" })),
        ];
        let first = [true, false, false, false, false, false];
        assert_eq!(
            made_from(Some(&steps), &first),
            // The search at 4 may have fallen back to the step before it.
            [false, false, true, true, true, false]
        );
        assert_eq!(made_from(Some(&steps), &[false; 6]), [false; 6]);
        let last = [false, false, false, false, false, true];
        assert_eq!(made_from(Some(&steps), &last), [false; 6]);
    }

    #[test]
    fn a_text_cites_the_nearest_searches_it_was_made_from() {
        let steps = [
            step("kb_search", json!("{{input}}")),
            step("echo", json!("{{prev.summary}} [1]")),
            step("kb_search", json!("{{input}}")),
            step("echo", json!("{{steps.1}} {{prev.summary}}")),
        ];
        let cites = nearest_sources(&steps, &[true, false, true, false]);
        assert_eq!(cites, [vec![], vec![0], vec![0], vec![0, 2]]);
    }

    #[test]
    fn without_its_definition_everything_after_a_loss_counts() {
        let lost = [false, true, false, false];
        assert_eq!(made_from(None, &lost), [false, false, true, true]);
        let short = [step("kb_search", json!("{{input}}"))];
        assert_eq!(made_from(Some(&short), &lost), [false, false, true, true]);
    }
}
