//! A pipeline step waits on another server. What was true when it began is asked again before
//! anything leaves, and whoever resumes the run in the meantime does not end a step that is running.
use super::pipelines::{Wall, vault};
use super::sync::remote;
use super::*;

const LOST: &str = "can no longer";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// No approval is asked for.
    Automatic,
    /// Approved, and executed by resuming the run.
    Resumed,
    /// Approved, and executed with the decision.
    Decided,
}

impl Fx {
    /// A step that posts what the search before it found.
    async fn posting(&self, tool: Uuid, asks: bool) -> TestResult<Uuid> {
        self.pipeline(json!([
            { "name": "find", "toolName": "kb_search" },
            { "name": "post", "toolName": "mcp:post", "toolId": tool, "requiresApproval": asks,
              "inputMapping": { "text": "{{prev.summary}}" } }
        ]))
        .await
    }

    async fn decide(&self, run: &Value, execute: bool) -> TestResult<Value> {
        let request = text_at(run, "/stepStates/1/invocationId")?;
        let path = format!("/v1/mcp/requests/{request}/decision");
        let body = json!({ "decision": "approved", "execute": execute });
        self.ok(&self.owner, Method::POST, &path, Some(body)).await
    }

    async fn resume(&self, run: Uuid, body: Value) -> TestResult<(u16, Value)> {
        let path = format!("/v1/pipeline-runs/{run}/resume");
        let res = call(
            &self.app,
            Method::POST,
            &path,
            &self.owner.token,
            Some(body),
        )
        .await?;
        Ok((res.status().as_u16(), body_json(res).await?))
    }

    /// The status of the run, then the status and the error of its step, as they are stored.
    async fn stored(
        &self,
        run: Uuid,
        step: i32,
    ) -> TestResult<(String, String, Option<String>, Option<Value>)> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner.id))
            .await?;
        let row = sqlx::query_as(
            "SELECT r.status, s.status, s.error_summary, s.output_json \
             FROM pipeline_runs r JOIN pipeline_run_steps s ON s.run_id = r.id \
             WHERE r.id = $1 AND s.step_index = $2",
        )
        .bind(run)
        .bind(step)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(row)
    }
}

#[tokio::test]
async fn a_source_lost_while_the_other_server_is_asked_does_not_leave() -> TestResult {
    let Some(mut f) = Fx::local().await? else {
        return Ok(());
    };
    let unit = vault(&f).await?;
    let wall = Wall::spawn().await?;
    let tool = wall.connect(&mut f).await?;
    f.sql(
        "UPDATE mcp_tools SET approval_policy = 'automatic', \
                capability_classification = 'read_only' WHERE id = $1",
        tool,
    )
    .await?;
    for way in [Way::Automatic, Way::Resumed, Way::Decided] {
        // The second wait is a handshake: the first call left the listing in the cache.
        for (waits_at, lost) in [
            ("tools/list", true),
            ("initialize", true),
            ("initialize", false),
        ] {
            let case = format!("{way:?} {waits_at} {lost}");
            let pipeline = f.posting(tool, way != Way::Automatic).await?;
            let input = json!({ "input": "Krakatau vault" });
            let waiting = if way == Way::Automatic {
                None
            } else {
                Some(f.start(pipeline, input.clone()).await?)
            };
            if let (Way::Resumed, Some(run)) = (way, &waiting) {
                f.decide(run, false).await?;
            }
            let before = wall.posted();
            wall.hold(waits_at)?;
            let work = async {
                match (way, &waiting) {
                    (Way::Resumed, Some(run)) => Ok(f.resume(id(run)?, json!({})).await?.1),
                    (Way::Decided, Some(run)) => f.decide(run, true).await,
                    _ => f.start(pipeline, input.clone()).await,
                }
            };
            let interrupt = async {
                wall.held().await?;
                if lost {
                    f.leave(unit, &f.owner).await?;
                }
                wall.release()
            };
            let (answer, interrupted) = tokio::join!(work, interrupt);
            interrupted?;
            let answer = answer?;
            assert_eq!(wall.posted() - before, usize::from(!lost), "{case}");
            assert_eq!(answer.to_string().contains("KR-4711"), !lost, "{case}");
            // A decision answers with the request, and the run is told when it goes on.
            let run = match (way, &waiting) {
                (Way::Decided, Some(_)) if !lost => continue,
                (Way::Decided, Some(run)) => f.resume(id(run)?, json!({})).await?.1,
                _ => answer,
            };
            assert_eq!(run.to_string().contains(LOST), lost, "{case}: {run}");
            let status = if lost { "failed" } else { "succeeded" };
            assert_eq!(text_at(&run, "/status")?, status, "{case}");
            let (_, step, error, _) = f.stored(id(&run)?, 1).await?;
            assert_eq!(step, status, "{case}");
            let says_so = error.is_some_and(|error| error.contains("A source this step uses"));
            assert_eq!(says_so, lost, "{case}");
            if lost {
                f.join(unit, &f.owner).await?;
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    SourceLost,
    Revoked,
    Denied,
    Expired,
}

#[tokio::test]
async fn a_resume_does_not_end_a_step_that_is_running() -> TestResult {
    let Some(mut f) = Fx::local().await? else {
        return Ok(());
    };
    let unit = vault(&f).await?;
    let wall = Wall::spawn().await?;
    let tool = wall.connect(&mut f).await?;
    let decide = |decision: &str| {
        format!(
            "UPDATE mcp_invocations SET decision = '{decision}' \
             WHERE id = (SELECT invocation_id FROM pipeline_run_steps \
                         WHERE run_id = $1 AND step_index = 1)"
        )
    };
    for refusal in [
        Refusal::SourceLost,
        Refusal::Revoked,
        Refusal::Denied,
        Refusal::Expired,
    ] {
        for is_running in [true, false] {
            let case = format!("{refusal:?} {is_running}");
            let pipeline = f.posting(tool, true).await?;
            let run = f
                .start(pipeline, json!({ "input": "Krakatau vault" }))
                .await?;
            f.decide(&run, false).await?;
            let run = id(&run)?;
            let refuse = async || match refusal {
                Refusal::SourceLost => f.leave(unit, &f.owner).await,
                Refusal::Revoked => {
                    f.sql(
                        "UPDATE tenant_memberships SET authz_epoch = authz_epoch + 1 \
                         WHERE user_id = $1",
                        f.owner.id.as_uuid(),
                    )
                    .await
                }
                Refusal::Denied => f.sql(&decide("denied"), run).await,
                Refusal::Expired => f.sql(&decide("expired"), run).await,
            };
            if is_running {
                wall.hold("tools/call")?;
                let interrupt = async {
                    wall.held().await?;
                    refuse().await?;
                    let second = f.resume(run, json!({})).await?;
                    let meanwhile = f.stored(run, 1).await?;
                    wall.release()?;
                    TestResult::Ok((second, meanwhile))
                };
                let (first, second) = tokio::join!(f.resume(run, json!({})), interrupt);
                let ((status, second), meanwhile) = second?;
                assert_eq!(status, 409, "{case}: {second}");
                let running = ("running", "running", &None);
                assert_eq!((&*meanwhile.0, &*meanwhile.1, &meanwhile.2), running);
                assert_eq!(first?.0, 200, "{case}");
                let (header, step, error, output) = f.stored(run, 1).await?;
                assert_eq!((&*header, &*step, error), ("succeeded", "succeeded", None));
                let output = output.map(|output| output.to_string()).unwrap_or_default();
                assert!(output.contains("Posted"), "{case}: {output}");
            } else {
                let before = wall.posted();
                refuse().await?;
                let (status, ended) = f.resume(run, json!({})).await?;
                assert_eq!(status, 200, "{case}: {ended}");
                let (header, step, error, _) = f.stored(run, 1).await?;
                assert_eq!((&*header, &*step), ("failed", "failed"), "{case}");
                assert!(error.is_some(), "{case}");
                assert_eq!(wall.posted(), before, "{case}");
            }
            if refusal == Refusal::SourceLost {
                f.join(unit, &f.owner).await?;
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_resume_without_approval_does_not_pause_a_step_that_is_running() -> TestResult {
    let upstream = Upstream::spawn().await?;
    let Some(f) = remote(&upstream).await? else {
        return Ok(());
    };
    f.kb("Remote").await?;
    upstream.set(|state| state.search = json!({ "chunks": [] }))?;
    let steps = json!([{ "name": "find", "toolName": "kb_search", "requiresApproval": true }]);
    let pipeline = f.pipeline(steps).await?;
    let run = f.start(pipeline, json!({ "input": "hills" })).await?;
    assert_eq!(text_at(&run, "/status")?, "awaiting_approval");
    let run = id(&run)?;
    // While nobody runs it, it is only asked for again.
    let (status, again) = f.resume(run, json!({})).await?;
    assert_eq!(
        (status, text_at(&again, "/status")?),
        (200, "awaiting_approval")
    );

    upstream.set(|state| state.hold = Some("POST /v1/search".to_owned()))?;
    let interrupt = async {
        upstream.held(1).await?;
        let second = f.resume(run, json!({})).await?;
        let meanwhile = f.stored(run, 0).await?;
        upstream.release(1)?;
        TestResult::Ok((second, meanwhile))
    };
    let approved = f.resume(run, json!({ "approvedStepIndices": [0] }));
    let (first, second) = tokio::join!(approved, interrupt);
    let ((status, second), meanwhile) = second?;
    assert_eq!(status, 409, "{second}");
    assert_eq!((&*meanwhile.0, &*meanwhile.1), ("running", "running"));
    let (status, first) = first?;
    assert_eq!((status, text_at(&first, "/status")?), (200, "succeeded"));
    Ok(())
}
