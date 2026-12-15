//! Which earlier answers show a Prism's current source in the request the model receives.
use super::*;

fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

#[tokio::test]
async fn only_the_latest_answer_shows_the_current_source_and_restore_keeps_history() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&Fx::svg_tag("doc", "FIRSTTOKEN"))?;
    fx.turn(chat, json!({ "content": "make a page" })).await?;
    fx.stub.enqueue(&Fx::svg_tag("doc", "SECONDTOKEN"))?;
    fx.turn(chat, json!({ "content": "change the heading" }))
        .await?;
    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/bindings/0/prismId")
            .cloned()
            .ok_or("binding prism")?,
    )?;
    fx.studio_version(prism, "<svg><text>STUDIOTOKEN</text></svg>", 2)
        .await?;

    fx.stub.enqueue("plain follow-up answer")?;
    fx.turn(chat, json!({ "content": "what does it say now?" }))
        .await?;
    let bodies = fx.stub.bodies();
    let follow_up = bodies.get(2).ok_or("third request")?;
    assert_eq!(
        count(follow_up, "FIRSTTOKEN"),
        1,
        "the older answer keeps what it wrote: {follow_up}"
    );
    assert_eq!(
        count(follow_up, "SECONDTOKEN"),
        0,
        "the latest answer shows the current source: {follow_up}"
    );
    assert_eq!(
        count(follow_up, "STUDIOTOKEN"),
        2,
        "the prompt block and one refreshed copy: {follow_up}"
    );

    // Restoring v1 is about v1: every answer replays as written, and the head stays out.
    fx.stub.enqueue("plain restore answer")?;
    fx.turn(
        chat,
        json!({
            "content": "bring back the first one",
            "prismIntent": { "edit": { "prismId": prism, "version": 1, "restore": true } }
        }),
    )
    .await?;
    let bodies = fx.stub.bodies();
    let restore = bodies.get(3).ok_or("fourth request")?;
    assert!(
        count(restore, "SECONDTOKEN") >= 1,
        "history as written: {restore}"
    );
    assert_eq!(
        count(restore, "STUDIOTOKEN"),
        0,
        "no current source: {restore}"
    );
    Ok(())
}
