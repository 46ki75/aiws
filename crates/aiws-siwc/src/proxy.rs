//! Streaming inference routes for requests authenticated by API Gateway.

use std::{convert::Infallible, net::IpAddr, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    body::Body,
    extract::{FromRequestParts, Request, State, rejection::JsonRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use url::Url;

pub use auth::oauth;
use auth::{Authorization, Failure};

const PATH: &str = "/v1/responses";
const REQUEST_ID: &str = "x-request-id";

mod auth;
mod chat;
pub(crate) mod history;
mod input;
mod messages;
mod output;
#[cfg(test)]
mod tests;

struct Proxy {
    http: reqwest::Client,
    upstream: Url,
    authorization: Authorization,
}

impl Proxy {
    fn new(authorization: Authorization) -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(120))
                .build()
                .context("Cannot initialize the Responses HTTP client")?,
            upstream: Url::parse(&format!("{}/responses", super::RESOURCE))?,
            authorization,
        })
    }
}

/// Schedules refresh work independently of the lifetime of the client request.
///
/// Hosts can put this in a request extension. Without one, the proxy uses Tokio.
#[derive(Clone)]
pub struct RefreshSpawner(Arc<dyn Fn(BoxFuture<'static, ()>) + Send + Sync>);

impl RefreshSpawner {
    /// Wraps a scheduler that starts the task and keeps it alive after a disconnect.
    pub fn new(spawn: impl Fn(BoxFuture<'static, ()>) + Send + Sync + 'static) -> Self {
        Self(Arc::new(spawn))
    }

    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        (self.0)(Box::pin(task));
    }
}

/// Request extension set by a trusted host only after checking gateway authorization.
/// Never derive this marker from client-supplied headers.
#[derive(Clone, Copy)]
pub struct GatewayAuthorized;

/// The proxy router and its shared OAuth state.
pub struct InferenceProxy {
    router: Router,
    authorization: Authorization,
}

impl InferenceProxy {
    /// Requires [`GatewayAuthorized`] on every request. If the host supplies no
    /// upstream token, use `AIWS_SIWC_ACCESS_TOKEN` from the process environment.
    pub async fn for_gateway(access_token: Option<&str>) -> Result<Self> {
        let authorization = match access_token {
            Some(token) => Authorization::from_access_token(token)?,
            None => Authorization::from_env()?,
        };
        Self::new(authorization)
    }

    /// Follow shared OAuth credentials, rechecking the active grant once per active minute.
    /// The host must authenticate each request before setting `GatewayAuthorized`.
    pub fn for_gateway_store(store: impl oauth::OAuthStore + 'static) -> Result<Self> {
        Self::new(Authorization::for_gateway(store)?)
    }

    fn new(authorization: Authorization) -> Result<Self> {
        let proxy = Proxy::new(authorization.clone())?;
        Ok(Self {
            router: router(proxy),
            authorization,
        })
    }

    /// Returns a router sharing this instance's token cache and refresh state.
    ///
    /// Every route requires [`GatewayAuthorized`]. Invocation logs use the
    /// `IpAddr` request extension supplied by the gateway adapter.
    pub fn router(&self) -> Router {
        self.router.clone()
    }

    /// Recheck credential storage for a release probe without using a refresh
    /// token or performing inference. This does not verify issuer acceptance.
    pub async fn credentials_ready(&self) -> bool {
        self.authorization.ready().await
    }

    /// Lets an in-flight token rotation finish before the host runtime stops.
    pub async fn close(&self) -> Result<()> {
        self.authorization.close().await
    }
}

async fn require_gateway(request: Request, next: Next) -> Response {
    if request.extensions().get::<GatewayAuthorized>().is_some() {
        return next.run(request).await;
    }
    let message = "Missing API Gateway authorization";
    if request.uri().path() == messages::PATH {
        messages::error(StatusCode::UNAUTHORIZED, message)
    } else {
        api_error(StatusCode::UNAUTHORIZED, "authentication_error", message)
    }
}

fn router(proxy: Proxy) -> Router {
    Router::new()
        .route(PATH, post(responses))
        .merge(chat::router())
        .merge(messages::router())
        .route_layer(middleware::from_fn(require_gateway))
        .with_state(Arc::new(proxy))
}

struct Invocation {
    source_ip: Option<IpAddr>,
    refresh: Option<RefreshSpawner>,
}

impl<S: Sync> FromRequestParts<S> for Invocation {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Self {
            source_ip: parts.extensions.get::<IpAddr>().copied(),
            refresh: parts.extensions.get::<RefreshSpawner>().cloned(),
        })
    }
}

async fn responses(
    State(proxy): State<Arc<Proxy>>,
    invocation: Invocation,
    body: Result<Json<Map<String, Value>>, JsonRejection>,
) -> Response {
    let mut request = match body {
        Ok(Json(request)) => request,
        Err(error) => {
            return api_error(
                error.status(),
                "invalid_request_error",
                "Expected a JSON object",
            );
        }
    };
    for (field, required) in [("stream", true), ("store", false)] {
        if let Some(value) = request.insert(field.to_owned(), Value::Bool(required))
            && value != Value::Bool(required)
        {
            return api_error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &format!("{field} must be {required}"),
            );
        }
    }

    match upstream_response(&proxy, PATH, &request, invocation).await {
        Ok(response) => passthrough(response),
        Err(error) => error,
    }
}

async fn upstream_response(
    proxy: &Proxy,
    endpoint: &'static str,
    request: &Map<String, Value>,
    invocation: Invocation,
) -> Result<reqwest::Response, Response> {
    let authorization = proxy
        .authorization
        .header(invocation.refresh.as_ref())
        .await
        .map_err(auth_error)?;
    tracing::info!(
        source_ip = invocation.source_ip.map(tracing::field::display),
        endpoint,
        model = request.get("model").and_then(log_label),
        reasoning_effort = request
            .get("reasoning")
            .and_then(|r| r.get("effort"))
            .and_then(log_label),
        "inference"
    );
    match proxy
        .http
        .post(proxy.upstream.clone())
        .header(header::AUTHORIZATION, authorization)
        .json(request)
        .send()
        .await
    {
        Ok(response) => Ok(response),
        Err(error) if error.is_timeout() => Err(api_error(
            StatusCode::GATEWAY_TIMEOUT,
            "server_error",
            "OpenAI did not respond in time",
        )),
        Err(_) => Err(api_error(
            StatusCode::BAD_GATEWAY,
            "server_error",
            "Could not reach OpenAI",
        )),
    }
}

// Both labels are arbitrary client input; keep log records bounded and single-line.
fn log_label(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| {
        !s.is_empty() && s.len() <= 256 && s.bytes().all(|byte| byte.is_ascii_graphic())
    })
}

fn passthrough(upstream: reqwest::Response) -> Response {
    (
        upstream.status(),
        response_headers(upstream.headers()),
        Body::from_stream(upstream.bytes_stream()),
    )
        .into_response()
}

fn response_headers(upstream: &HeaderMap) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for name in [
        header::CONTENT_TYPE,
        header::RETRY_AFTER,
        header::HeaderName::from_static(REQUEST_ID),
    ] {
        if let Some(value) = upstream.get(&name) {
            headers.insert(name, value.clone());
        }
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers
}

fn auth_error(error: Failure) -> Response {
    let (status, kind, message) = match error {
        Failure::Reauthorize => (
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "The ChatGPT session has expired or been revoked. The proxy operator must sign in again.",
        ),
        Failure::InvalidClient => (
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "OpenAI rejected the OAuth client for this grant. The proxy operator must sign in again.",
        ),
        Failure::MissingPlanPermission => (
            StatusCode::FORBIDDEN,
            "permission_error",
            "ChatGPT plan usage was not granted. Sign in again and grant it.",
        ),
        Failure::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "Could not refresh the ChatGPT access token. Try again shortly.",
        ),
        Failure::Storage => (
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "ChatGPT credentials are temporarily unavailable.",
        ),
        Failure::RefreshInProgress => (
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "Another refresh is in progress. Retry shortly. If it was interrupted, the proxy operator must sign in again.",
        ),
        Failure::RefreshUncertain => (
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "Could not confirm token rotation. The proxy operator must sign in again.",
        ),
    };
    api_error(status, kind, message)
}

fn api_error(status: StatusCode, kind: &str, message: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "error": { "type": kind, "message": message } })),
    )
        .into_response()
}
