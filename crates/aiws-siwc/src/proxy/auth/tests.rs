use std::collections::{BTreeMap, VecDeque};

use axum::{Json, Router, body::Bytes, http::StatusCode, response::IntoResponse, routing::post};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::Notify, time::timeout};

use super::*;

mod rotating;

const INITIAL: &str = "initial-refresh";

#[tokio::test]
async fn manual_access_uses_a_sensitive_bearer_header() -> Result<()> {
    let auth = Authorization::from_access_token("manual-access")?;
    let header = auth.header(None).await.expect("manual access");
    assert_eq!(header, "Bearer manual-access");
    assert!(header.is_sensitive());
    Ok(())
}

#[test]
fn access_cache_refreshes_before_expiry() -> Result<()> {
    let response: RefreshResponse =
        serde_json::from_value(Step::success(INITIAL, "access", "replacement").body)?;
    let started = Instant::now();
    let (access, shared) = response
        .access
        .context("access metadata")?
        .validate(started, 50)
        .expect("valid test access token");
    assert_eq!((shared.refresh_at, shared.expires_at), (3590, 3650));
    assert_eq!(response.refresh_token, "replacement");
    assert_eq!(access.header, "Bearer access");
    assert!(access.header.is_sensitive());
    assert_eq!(access.expires_at, started + Duration::from_secs(3600));
    assert_eq!(access.refresh_at, started + Duration::from_secs(3540));
    Ok(())
}

struct Step {
    refresh_token: &'static str,
    status: StatusCode,
    body: Value,
    pause: Option<(Arc<Notify>, Arc<Notify>)>,
}

impl Step {
    fn success(refresh_token: &'static str, access_token: &str, next_refresh_token: &str) -> Self {
        Self {
            refresh_token,
            status: StatusCode::OK,
            body: json!({"refresh_token": next_refresh_token, "access_token": access_token, "expires_in": 3600, "token_type": "Bearer", "scope": PLAN_SCOPE}),
            pause: None,
        }
    }

    fn error(refresh_token: &'static str, status: StatusCode, code: &str) -> Self {
        Self {
            refresh_token,
            status,
            body: json!({"error": code}),
            pause: None,
        }
    }
}

struct MockEndpoint {
    endpoint: Url,
    steps: Arc<Mutex<VecDeque<Step>>>,
}

impl MockEndpoint {
    async fn start(client_id: &str, steps: impl IntoIterator<Item = Step>) -> Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let endpoint = Url::parse(&format!("http://{}/token", listener.local_addr()?))?;
        let steps = Arc::new(Mutex::new(steps.into_iter().collect::<VecDeque<_>>()));
        let expected = steps.clone();
        let client_id = client_id.to_owned();
        let router = Router::new().route(
            "/token",
            post(move |body: Bytes| async move {
                let step = expected
                    .lock()
                    .await
                    .pop_front()
                    .expect("unexpected refresh attempt");
                let form: BTreeMap<_, _> = url::form_urlencoded::parse(&body).collect();
                assert_eq!(form.len(), 4);
                assert_eq!(form["grant_type"], "refresh_token");
                assert_eq!(form["client_id"], client_id);
                assert_eq!(form["refresh_token"], step.refresh_token);
                assert_eq!(form["resource"], RESOURCE);
                if let Some((arrived, resume)) = step.pause {
                    arrived.notify_one();
                    resume.notified().await;
                }
                (step.status, Json(step.body)).into_response()
            }),
        );
        tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(Self { endpoint, steps })
    }

    async fn remaining(&self) -> usize {
        self.steps.lock().await.len()
    }
}
