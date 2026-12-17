use super::*;

pub(super) struct ReplayChild<'a> {
    pub(super) state: &'a Value,
    pub(super) pool: &'a DbPool,
    pub(super) app: &'a Router,
    pub(super) tenant: TenantId,
    pub(super) owner: UserId,
    pub(super) owner_token: &'a str,
    pub(super) viewer_token: &'a str,
}

pub(super) async fn run_replay_child() -> Result<(), Box<dyn Error>> {
    let state: Value = serde_json::from_str(&std::fs::read_to_string(std::env::var(
        "REAUDIT_REPLAY_STATE",
    )?)?)?;
    let db_url = std::env::var("DATABASE_URL")?;
    let pool = DbPool::connect(&db_url, 16).await?;
    let tenant = TenantId::from_uuid(state_uuid(&state, "/tenant_a")?);
    let owner = UserId::from_uuid(state_uuid(&state, "/owner")?);
    let app_state = AppState {
        db: Some(pool.clone()),
        ..AppState::default()
    };
    let (app, _) = build_router_and_openapi(app_state);
    let owner_token = state_str(&state, "/tokens/owner")?;
    let viewer_token = state_str(&state, "/tokens/viewer")?;
    let child = ReplayChild {
        state: &state,
        pool: &pool,
        app: &app,
        tenant,
        owner,
        owner_token,
        viewer_token,
    };
    super::creation::check(&child).await?;
    super::review::check(&child).await?;
    super::proposals::check(&child).await?;
    Ok(())
}
