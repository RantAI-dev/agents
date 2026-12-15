//! Repairs of broken answer artifacts under the organization's guards: placeholders for
//! personal data, the output policy, the safety model, and the shape of the repaired source.
use super::*;
fn svg_tag(body: &str) -> String {
    format!("<rantai-artifact id=\"doc\" kind=\"svg\" title=\"Doc\">{body}</rantai-artifact>")
}

fn keep_output_email() -> AiPolicy {
    let mut policy = AiPolicy::default();
    for rule in &mut policy.pii.builtins {
        if rule.entity == BuiltinEntity::Email {
            rule.output = PiiAction::Allow;
        }
    }
    policy
}

fn blocking_output_secret() -> AiPolicy {
    let mut policy = AiPolicy::default();
    for rule in &mut policy.pii.builtins {
        if rule.entity == BuiltinEntity::Secret {
            rule.output = PiiAction::Block;
        }
    }
    policy
}

fn enforced_safety() -> AiPolicy {
    let mut policy = AiPolicy::default();
    for rule in &mut policy.safety.categories {
        if rule.category == SafetyCategory::Violence {
            rule.mode = GuardMode::Enforce;
        }
    }
    policy
}

async fn spawn_guard_stub(marker: &'static str) -> TestResult<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let Some(body) = read_http_body(&mut stream).await else {
                    return;
                };
                let verdict = if body.contains(marker) {
                    "Safety: Unsafe\nCategories: Violent"
                } else {
                    "Safety: Safe\nCategories: None"
                };
                let frame = sse_text(verdict);
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    frame.len(),
                    frame
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.flush().await;
            });
        }
    });
    Ok(format!("http://{addr}/v1"))
}

#[tokio::test]
async fn a_clean_repair_restores_the_sources_real_email_after_the_guards() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.set_policy(&keep_output_email()).await?;
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let email = "budi.santoso@example.co.id";
    fx.stub
        .enqueue(&svg_tag(&format!("<svg><text>{email}</text>")))?;
    fx.stub.enqueue("<svg><text>[EMAIL_1]</text></svg>")?;
    fx.turn(
        chat,
        json!({
            "content": "make an svg",
            "prismIntent": {"create": {"kind": "svg"}}
        }),
    )
    .await?;
    let occ = fx.wait_repair(chat, "repaired").await?;
    assert_eq!(occ.get("version").and_then(Value::as_i64), Some(2));
    assert_eq!(
        occ.get("validationStatus").and_then(Value::as_str),
        Some("ok")
    );

    let repair_calls: Vec<String> = fx
        .stub
        .bodies()
        .into_iter()
        .filter(|body| body.contains("failed its build check"))
        .collect();
    assert_eq!(repair_calls.len(), 1, "one repair call");
    let repair_call = repair_calls.first().ok_or("repair call missing")?;
    assert!(repair_call.contains("[EMAIL_1]"), "{repair_call}");
    assert!(
        !repair_call.contains(email),
        "the raw email reached the repair model: {repair_call}"
    );

    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("occurrence prism")?,
    )?;
    let versions = fx.versions(prism).await?;
    assert_eq!(
        versions.len(),
        2,
        "exactly one repaired version: {versions:?}"
    );
    let repaired = versions
        .iter()
        .find(|(version, _)| *version == 2)
        .ok_or("repaired version missing")?;
    assert!(repaired.1.contains(email), "{repaired:?}");
    assert!(!repaired.1.contains("[EMAIL_1]"), "{repaired:?}");
    Ok(())
}

#[tokio::test]
async fn a_repair_with_a_blocked_secret_two_tags_or_a_wrong_kind_creates_no_version() -> TestResult
{
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.set_policy(&blocking_output_secret()).await?;
    let secret = "sk-ABCDEFGHIJKLMNOPQRSTUVWX";
    let cases = [
        (
            "blocked-secret",
            format!("<svg><text>{secret}</text></svg>"),
        ),
        (
            "two-tags",
            "<rantai-artifact id=\"a\" kind=\"svg\"><svg/></rantai-artifact>\
             <rantai-artifact id=\"b\" kind=\"svg\"><svg/></rantai-artifact>"
                .to_owned(),
        ),
        (
            "wrong-kind",
            "<rantai-artifact id=\"a\" kind=\"html\"><p>x</p></rantai-artifact>".to_owned(),
        ),
    ];
    for (label, repair_reply) in cases {
        let chat = fx.chat(&fx.tok_owner, false).await?;
        fx.stub.enqueue(&svg_tag("<svg><text>broken</text>"))?;
        fx.stub.enqueue(&repair_reply)?;
        fx.turn(
            chat,
            json!({
                "content": "make an svg",
                "prismIntent": {"create": {"kind": "svg"}}
            }),
        )
        .await?;
        let occ = fx.wait_repair(chat, "failed").await?;
        assert_eq!(
            occ.get("version").and_then(Value::as_i64),
            Some(1),
            "{label}: {occ}"
        );
        let reg = fx.registry(chat).await?;
        let prism: Uuid = serde_json::from_value(
            reg.pointer("/occurrences/0/prismId")
                .cloned()
                .ok_or("occurrence prism")?,
        )?;
        assert_eq!(fx.versions(prism).await?.len(), 1, "{label}");
    }
    Ok(())
}

#[tokio::test]
async fn a_repair_refused_by_the_safety_model_creates_no_version() -> TestResult {
    let Some(mut fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.set_policy(&enforced_safety()).await?;
    let guard = spawn_guard_stub("UNSAFE_REPAIR").await?;
    fx.state.guard_platform = Some(Arc::new(GuardPlatformConfig {
        base_url: guard,
        model: "stub-guard".to_owned(),
        api_key: String::new(),
        timeout: Duration::from_secs(5),
    }));
    fx.state.safety_model_configured = true;
    fx.rebuild();
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&svg_tag("<svg><text>broken</text>"))?;
    fx.stub.enqueue("<svg><text>UNSAFE_REPAIR</text></svg>")?;
    fx.turn(
        chat,
        json!({
            "content": "make an svg",
            "prismIntent": {"create": {"kind": "svg"}}
        }),
    )
    .await?;
    let occ = fx.wait_repair(chat, "failed").await?;
    assert_eq!(occ.get("version").and_then(Value::as_i64), Some(1));
    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("occurrence prism")?,
    )?;
    assert_eq!(fx.versions(prism).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_unchecked_repair_leaves_the_version_and_occurrence_unchanged() -> TestResult {
    let Some(mut fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.state.sandbox = Arc::new(agents_sandbox::DockerSandboxExecutor::new(
        agents_sandbox::SandboxRuntimeConfig {
            mode: agents_sandbox::SandboxBackendMode::Docker,
            docker_bin: "/nonexistent/r1a-docker".to_owned(),
            ..Default::default()
        },
    ));
    fx.rebuild();
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(
        "<rantai-artifact id=\"doc\" kind=\"react\" title=\"App\">\
         export function helper() { return null; }</rantai-artifact>",
    )?;
    fx.stub
        .enqueue("export default function App() { return <div>Fixed</div>; }")?;
    fx.turn(
        chat,
        json!({
            "content": "make an app",
            "prismIntent": {"create": {"kind": "react"}}
        }),
    )
    .await?;
    let occ = fx.wait_repair(chat, "failed").await?;
    assert_eq!(occ.get("version").and_then(Value::as_i64), Some(1));
    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("occurrence prism")?,
    )?;
    assert_eq!(fx.versions(prism).await?.len(), 1);
    Ok(())
}
