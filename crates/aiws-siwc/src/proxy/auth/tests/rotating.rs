//! Exercise the shared state machine with independent warm and cold workers.

use futures_util::future::BoxFuture;

use super::*;

const CLIENT: &str = "oaiapp_shared";

#[derive(Default)]
struct State {
    manual: Option<String>,
    revision: String,
    refresh: String,
    needs_login: bool,
    access: Option<Access>,
    owner: Option<Uuid>,
    lost_claim: bool,
    fail_commit: bool,
    lost_commit: bool,
    slow_commit: bool,
    replace_before_claim: bool,
    reads: usize,
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<State>>);

impl Shared {
    async fn replace(&self, refresh: &str, access: Option<&str>) {
        let now = unix_time();
        *self.0.lock().await = State {
            refresh: refresh.into(),
            revision: Uuid::new_v4().to_string(),
            access: access.map(|token| Access {
                token: token.into(),
                refresh_at: now + 600,
                expires_at: now + 660,
            }),
            ..State::default()
        };
    }

    async fn worker(&self, endpoint: &MockEndpoint) -> Result<Authorization> {
        let auth = Authorization::for_gateway(self.clone())?;
        let Mode::Refresh(session) = &auth.0 else {
            bail!("expected rotating authorization")
        };
        let mut worker = session.lock().await;
        worker.endpoint = endpoint.endpoint.clone();
        worker.http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()?;
        drop(worker);
        Ok(auth)
    }
}

impl OAuthStore for Shared {
    fn load(&self) -> BoxFuture<'_, Result<Grant>> {
        Box::pin(async move {
            let mut state = self.0.lock().await;
            state.reads += 1;
            if let Some(token) = &state.manual {
                return Ok(Grant::Manual(token.clone()));
            }
            if state.owner.is_some() {
                return Ok(Grant::Busy);
            }
            if state.needs_login || state.refresh.is_empty() {
                return Ok(Grant::Revoked);
            }
            Ok(Grant::Active(
                Attempt::new(CLIENT.into(), state.revision.clone())?,
                state.access.clone(),
            ))
        })
    }

    fn claim<'a>(&'a self, attempt: &'a Attempt) -> BoxFuture<'a, Result<Claim>> {
        Box::pin(async move {
            let mut state = self.0.lock().await;
            if std::mem::take(&mut state.replace_before_claim) {
                drop(state);
                self.replace("new-session", Some("new-access")).await;
                return Ok(Claim::Changed);
            }
            if state.revision != attempt.version
                || state.owner.is_some_and(|id| id != attempt.owner)
            {
                return Ok(Claim::Changed);
            }
            state.owner = Some(attempt.owner);
            if std::mem::take(&mut state.lost_claim) {
                bail!("lost claim response");
            }
            Ok(Claim::Acquired(state.refresh.clone()))
        })
    }

    fn finish<'a>(&'a self, owner: Uuid, update: &'a Update) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let mut state = self.0.lock().await;
            if state.owner != Some(owner) {
                return Ok(state.revision == owner.to_string());
            }
            if std::mem::take(&mut state.fail_commit) {
                bail!("commit did not reach storage");
            }
            match update {
                Update::Rotate(token, access) => {
                    state.refresh = token.clone();
                    state.access = access.clone();
                }
                Update::RequireLogin(token) => {
                    if let Some(token) = token {
                        state.refresh = token.clone();
                    }
                    state.access = None;
                    state.needs_login = true;
                }
                Update::Revoke => {
                    state.refresh.clear();
                    state.access = None;
                }
                Update::Keep => (),
            }
            state.revision = owner.to_string();
            state.owner = None;
            if std::mem::take(&mut state.slow_commit) {
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(4)).await;
            }
            if std::mem::take(&mut state.lost_commit) {
                bail!("lost commit response");
            }
            Ok(true)
        })
    }
}

async fn recheck(auth: &Authorization) {
    let Mode::Refresh(session) = &auth.0 else {
        panic!("expected rotating authorization")
    };
    let mut session = session.lock().await;
    session.reload_at = Instant::now();
    session.retry_at = Instant::now();
}

#[tokio::test]
async fn warm_worker_picks_up_a_login_and_expired_grants_rotate_once_across_workers() -> Result<()>
{
    let store = Shared::default();
    store.0.lock().await.manual = Some("legacy".into());
    let endpoint =
        MockEndpoint::start(CLIENT, [Step::success(INITIAL, "fresh", "rotated")]).await?;
    let warm = store.worker(&endpoint).await?;
    assert_eq!(warm.header(None).await.expect("manual"), "Bearer legacy");
    assert_eq!(store.0.lock().await.reads, 1);
    store.replace(INITIAL, Some("signed-in")).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(59)).await;
    assert_eq!(warm.header(None).await.expect("cached"), "Bearer legacy");
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(
        warm.header(None).await.expect("new login"),
        "Bearer signed-in"
    );
    tokio::time::resume();
    assert_eq!(endpoint.remaining().await, 1);
    let mut state = store.0.lock().await;
    let access = state.access.as_mut().expect("access");
    access.expires_at = unix_time() - 1;
    access.refresh_at = access.expires_at - 1;
    drop(state);
    recheck(&warm).await;
    let (a, b) = tokio::join!(warm.header(None), warm.header(None));
    assert_eq!(a, b);
    assert_eq!(a.expect("renewed"), "Bearer fresh");
    assert_eq!(store.0.lock().await.refresh, "rotated");
    let cold = store.worker(&endpoint).await?;
    assert_eq!(cold.header(None).await.expect("shared"), "Bearer fresh");
    assert_eq!(endpoint.remaining().await, 0);
    Ok(())
}

#[tokio::test]
async fn temporary_failure_backs_off_without_consuming_the_grant() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    let endpoint = MockEndpoint::start(
        CLIENT,
        [
            Step::error(
                INITIAL,
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
            ),
            Step::success(INITIAL, "fresh", "rotated"),
        ],
    )
    .await?;
    let worker = store.worker(&endpoint).await?;
    assert_eq!(worker.header(None).await, Err(Failure::Unavailable));
    assert_eq!(worker.header(None).await, Err(Failure::Unavailable));
    assert_eq!(endpoint.remaining().await, 1);
    assert!(store.0.lock().await.owner.is_none());
    tokio::time::pause();
    tokio::time::advance(RETRY_DELAY).await;
    tokio::time::resume();
    assert_eq!(worker.header(None).await.expect("retry"), "Bearer fresh");
    assert_eq!(store.0.lock().await.refresh, "rotated");
    Ok(())
}

#[tokio::test]
async fn host_finishes_rotation_after_the_caller_disconnects() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    let arrived = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let mut step = Step::success(INITIAL, "fresh", "rotated");
    step.pause = Some((arrived.clone(), resume.clone()));
    let endpoint = MockEndpoint::start(CLIENT, [step]).await?;
    let auth = store.worker(&endpoint).await?;
    let other = store.worker(&endpoint).await?;
    let (scheduled, mut tasks) = tokio::sync::mpsc::unbounded_channel();
    let spawner = RefreshSpawner::new(move |task| {
        let _ = scheduled.send(task);
    });
    let caller = tokio::spawn({
        let auth = auth.clone();
        async move { auth.header(Some(&spawner)).await }
    });
    let task = timeout(Duration::from_secs(2), tasks.recv())
        .await?
        .context("Refresh must be handed off to the host")?;
    let refresh = tokio::spawn(task);
    timeout(Duration::from_secs(2), arrived.notified()).await?;
    assert_eq!(other.header(None).await, Err(Failure::RefreshInProgress));
    caller.abort();
    let _ = caller.await;
    resume.notify_one();
    timeout(Duration::from_secs(2), refresh).await??;
    auth.close().await?;
    assert_eq!(store.0.lock().await.refresh, "rotated");
    recheck(&other).await;
    assert_eq!(other.header(None).await.expect("shared"), "Bearer fresh");
    Ok(())
}

#[tokio::test]
async fn lost_claim_and_commit_replies_do_not_repeat_the_exchange() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    store.0.lock().await.lost_claim = true;
    store.0.lock().await.lost_commit = true;
    let endpoint =
        MockEndpoint::start(CLIENT, [Step::success(INITIAL, "fresh", "rotated")]).await?;
    let auth = store.worker(&endpoint).await?;
    assert_eq!(auth.header(None).await, Err(Failure::Storage));
    let owner = store.0.lock().await.owner.expect("claim persisted");
    assert_eq!(endpoint.remaining().await, 1);
    recheck(&auth).await;
    assert_eq!(auth.header(None).await, Err(Failure::Storage));
    assert_eq!(store.0.lock().await.revision, owner.to_string());
    assert_eq!(auth.header(None).await.expect("committed"), "Bearer fresh");
    assert_eq!(endpoint.remaining().await, 0);
    Ok(())
}

#[tokio::test]
async fn release_probe_recognizes_confirmed_or_superseded_pending_commits() -> Result<()> {
    for recovered in [true, false] {
        let store = Shared::default();
        store.replace(INITIAL, None).await;
        store.0.lock().await.lost_commit = true;
        let endpoint =
            MockEndpoint::start(CLIENT, [Step::success(INITIAL, "fresh", "rotated")]).await?;
        let worker = store.worker(&endpoint).await?;
        assert_eq!(worker.header(None).await, Err(Failure::Storage));
        let expected = if recovered {
            store.replace("new-session", Some("new-login")).await;
            "Bearer new-login"
        } else {
            "Bearer fresh"
        };
        let revision = store.0.lock().await.revision.clone();
        assert!(worker.ready().await, "recovered={recovered}");
        assert_eq!(worker.header(None).await.expect("ready"), expected);
        assert_eq!(store.0.lock().await.revision, revision);
    }
    Ok(())
}

#[tokio::test]
async fn release_probe_does_not_flush_or_discard_an_unresolved_commit() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    store.0.lock().await.fail_commit = true;
    let endpoint =
        MockEndpoint::start(CLIENT, [Step::success(INITIAL, "fresh", "rotated")]).await?;
    let worker = store.worker(&endpoint).await?;
    assert_eq!(worker.header(None).await, Err(Failure::Storage));
    let owner = store.0.lock().await.owner.expect("still claimed");
    assert!(!worker.ready().await);
    assert_eq!(store.0.lock().await.owner, Some(owner));
    assert_eq!(worker.header(None).await.expect("resumed"), "Bearer fresh");
    assert_eq!(store.0.lock().await.revision, owner.to_string());
    Ok(())
}

#[tokio::test]
async fn resuming_a_lost_claim_after_the_cache_deadline_uses_the_new_token() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    store.0.lock().await.lost_claim = true;
    let endpoint =
        MockEndpoint::start(CLIENT, [Step::success(INITIAL, "fresh", "rotated")]).await?;
    let auth = store.worker(&endpoint).await?;
    assert_eq!(auth.header(None).await, Err(Failure::Storage));
    let owner = store.0.lock().await.owner.expect("persisted claim");
    tokio::time::pause();
    tokio::time::advance(RECHECK + RETRY_DELAY).await;
    tokio::time::resume();
    let header = auth.header(None).await;
    assert_eq!(store.0.lock().await.revision, owner.to_string());
    assert_eq!(header.expect("already committed"), "Bearer fresh");
    Ok(())
}

#[tokio::test]
async fn missing_replacement_leaves_the_claim_unresolved() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    let mut step = Step::success(INITIAL, "access", "rotated");
    step.body = json!({"access_token":"missing-replacement"});
    let endpoint = MockEndpoint::start(CLIENT, [step]).await?;
    let auth = store.worker(&endpoint).await?;
    assert_eq!(auth.header(None).await, Err(Failure::RefreshUncertain));
    let other = store.worker(&endpoint).await?;
    assert_eq!(other.header(None).await, Err(Failure::RefreshInProgress));
    assert!(store.0.lock().await.owner.is_some());
    Ok(())
}

#[tokio::test]
async fn interrupted_exchange_never_replays_and_new_login_recovers_warm_workers() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    let endpoint = MockEndpoint::start(
        CLIENT,
        [Step {
            refresh_token: INITIAL,
            status: StatusCode::BAD_GATEWAY,
            body: json!({}),
            pause: None,
        }],
    )
    .await?;
    let auth = store.worker(&endpoint).await?;
    assert_eq!(auth.header(None).await, Err(Failure::RefreshUncertain));
    let other = store.worker(&endpoint).await?;
    assert_eq!(other.header(None).await, Err(Failure::RefreshInProgress));
    recheck(&auth).await;
    assert_eq!(auth.header(None).await, Err(Failure::RefreshInProgress));
    store.replace("new-session", Some("signed-in")).await;
    recheck(&auth).await;
    assert_eq!(
        auth.header(None).await.expect("new login"),
        "Bearer signed-in"
    );
    Ok(())
}

#[tokio::test]
async fn invalid_access_metadata_does_not_discard_a_valid_replacement() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    let mut step = Step::success(INITIAL, "invalid", "rotated");
    step.body["expires_in"] = json!(null);
    let endpoint =
        MockEndpoint::start(CLIENT, [step, Step::success("rotated", "fresh", "next")]).await?;
    let worker = store.worker(&endpoint).await?;
    assert_eq!(worker.header(None).await, Err(Failure::Unavailable));
    assert!(store.0.lock().await.access.is_none());
    assert_eq!(store.0.lock().await.refresh, "rotated");
    recheck(&worker).await;
    assert_eq!(
        worker.header(None).await.expect("recovered"),
        "Bearer fresh"
    );
    Ok(())
}

#[tokio::test]
async fn never_forward_a_token_that_expired_during_commit() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    store.0.lock().await.slow_commit = true;
    let mut step = Step::success(INITIAL, "expired", "rotated");
    step.body["expires_in"] = json!(3);
    let endpoint = MockEndpoint::start(CLIENT, [step]).await?;
    let worker = store.worker(&endpoint).await?;
    assert_eq!(worker.header(None).await, Err(Failure::Unavailable));
    assert_eq!(store.0.lock().await.refresh, "rotated");
    Ok(())
}

#[tokio::test]
async fn generic_gateway_and_timeout_errors_cannot_release_a_claim() -> Result<()> {
    for (status, code) in [
        (StatusCode::GATEWAY_TIMEOUT, "server_error"),
        (StatusCode::BAD_GATEWAY, "temporarily_unavailable"),
        (StatusCode::REQUEST_TIMEOUT, "temporarily_unavailable"),
        (StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    ] {
        let store = Shared::default();
        store.replace(INITIAL, None).await;
        let endpoint = MockEndpoint::start(CLIENT, [Step::error(INITIAL, status, code)]).await?;
        let owner = store.worker(&endpoint).await?;
        let other = store.worker(&endpoint).await?;
        assert_eq!(
            owner.header(None).await,
            Err(Failure::RefreshUncertain),
            "{status}"
        );
        assert_eq!(other.header(None).await, Err(Failure::RefreshInProgress));
        assert!(store.0.lock().await.owner.is_some());
    }
    Ok(())
}

#[tokio::test]
async fn explicit_scope_denial_survives_malformed_access_metadata() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    let mut denied = Step::success(INITIAL, "unusable", "replacement");
    denied.body["scope"] = json!("openid");
    denied.body["expires_in"] = json!(null);
    let endpoint = MockEndpoint::start(CLIENT, [denied]).await?;
    let owner = store.worker(&endpoint).await?;
    let other = store.worker(&endpoint).await?;
    assert_eq!(
        owner.header(None).await,
        Err(Failure::MissingPlanPermission)
    );
    assert_eq!(store.0.lock().await.refresh, "replacement");
    assert_eq!(other.header(None).await, Err(Failure::Reauthorize));
    Ok(())
}

#[tokio::test]
async fn revoked_grants_block_release_but_cold_workers_can_handle_reauthorization() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    let endpoint = MockEndpoint::start(
        CLIENT,
        [Step::error(
            INITIAL,
            StatusCode::BAD_REQUEST,
            "invalid_grant",
        )],
    )
    .await?;
    let worker = store.worker(&endpoint).await?;
    assert_eq!(worker.header(None).await, Err(Failure::Reauthorize));
    let cold = store.worker(&endpoint).await?;
    assert!(!cold.ready().await);
    assert_eq!(cold.header(None).await, Err(Failure::Reauthorize));
    store.replace("new", Some("signed-in")).await;
    recheck(&cold).await;
    assert!(cold.ready().await);
    assert_eq!(
        cold.header(None).await.expect("recovered"),
        "Bearer signed-in"
    );
    Ok(())
}

#[tokio::test]
async fn rejected_registrations_require_a_new_login_across_workers() -> Result<()> {
    let mut denied = Step::success(INITIAL, "unusable", "replacement");
    denied.body["scope"] = json!("openid");
    for (step, failure, expected) in [
        (
            Step::error(INITIAL, StatusCode::BAD_REQUEST, "unauthorized_client"),
            Failure::InvalidClient,
            INITIAL,
        ),
        (
            Step::error(INITIAL, StatusCode::UNAUTHORIZED, "invalid_client"),
            Failure::InvalidClient,
            INITIAL,
        ),
        (denied, Failure::MissingPlanPermission, "replacement"),
    ] {
        let store = Shared::default();
        store.replace(INITIAL, None).await;
        let endpoint = MockEndpoint::start(
            CLIENT,
            [step, Step::success(expected, "unexpected", "wrong")],
        )
        .await?;
        let owner = store.worker(&endpoint).await?;
        let other = store.worker(&endpoint).await?;
        assert_eq!(owner.header(None).await, Err(failure));
        assert_eq!(store.0.lock().await.refresh, expected);
        let revision = store.0.lock().await.revision.clone();
        assert_eq!(other.header(None).await, Err(Failure::Reauthorize));
        recheck(&owner).await;
        assert_eq!(owner.header(None).await, Err(Failure::Reauthorize));
        let cold = store.worker(&endpoint).await?;
        assert!(!cold.ready().await);
        assert_eq!(cold.header(None).await, Err(Failure::Reauthorize));
        assert_eq!(endpoint.remaining().await, 1);
        assert_eq!(store.0.lock().await.revision, revision);
        store.replace("different", Some("signed-in")).await;
        recheck(&owner).await;
        assert_eq!(
            owner.header(None).await.expect("recovered"),
            "Bearer signed-in"
        );
    }
    Ok(())
}

#[tokio::test]
async fn ambiguous_client_error_never_releases_a_refresh_token() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    let endpoint = MockEndpoint::start(
        CLIENT,
        [Step {
            refresh_token: INITIAL,
            status: StatusCode::REQUEST_TIMEOUT,
            body: json!({}),
            pause: None,
        }],
    )
    .await?;
    let worker = store.worker(&endpoint).await?;
    assert_eq!(worker.header(None).await, Err(Failure::RefreshUncertain));
    assert!(store.0.lock().await.owner.is_some());
    Ok(())
}

#[tokio::test]
async fn lost_claim_race_uses_the_winners_credential_instead_of_the_stale_cache() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, Some("stale")).await;
    store
        .0
        .lock()
        .await
        .access
        .as_mut()
        .expect("cached")
        .refresh_at = unix_time() - 1;
    store.0.lock().await.replace_before_claim = true;
    let endpoint = MockEndpoint::start(CLIENT, []).await?;
    let worker = store.worker(&endpoint).await?;
    assert_eq!(
        worker.header(None).await.expect("new login"),
        "Bearer new-access"
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_login_fences_off_an_inflight_refresh() -> Result<()> {
    let store = Shared::default();
    store.replace(INITIAL, None).await;
    let arrived = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let mut step = Step::success(INITIAL, "stale", "old-rotation");
    step.pause = Some((arrived.clone(), resume.clone()));
    let endpoint = MockEndpoint::start(CLIENT, [step]).await?;
    let auth = store.worker(&endpoint).await?;
    let other = store.worker(&endpoint).await?;
    let refresh = tokio::spawn({
        let auth = auth.clone();
        async move { auth.header(None).await }
    });
    timeout(Duration::from_secs(2), arrived.notified()).await?;
    assert_eq!(other.header(None).await, Err(Failure::RefreshInProgress));
    store.replace("new-session", Some("signed-in")).await;
    resume.notify_one();
    assert_eq!(refresh.await?, Err(Failure::Storage));
    assert_eq!(
        auth.header(None).await.expect("new login"),
        "Bearer signed-in"
    );
    assert_eq!(store.0.lock().await.refresh, "new-session");
    Ok(())
}
