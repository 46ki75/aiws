//! Per-registration refresh state and in-memory access tokens for the proxy.

use std::{
    collections::BTreeMap,
    env,
    io::{self, IsTerminal, Read, Write},
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, bail, ensure};
use axum::http::HeaderValue;
use serde::Deserialize;
use tokio::{
    sync::{Mutex, oneshot},
    time::Instant,
};
use url::Url;
use uuid::Uuid;

use oauth::{Access, Attempt, Claim, Grant, OAuthStore, Update};
use store::{Seed, Store};

use super::RefreshSpawner;
use crate::{ISSUER, PLAN_SCOPE, RESOURCE};

const ACCESS_TOKEN: &str = "AIWS_SIWC_ACCESS_TOKEN";
pub(super) const REDIS_URL: &str = "REDIS_URL";
const KV_URL: &str = "KV_URL";
const SETTINGS: [&str; 3] = [ACCESS_TOKEN, REDIS_URL, KV_URL];
const MAX_IMPORT_BYTES: u64 = 1024 * 1024;
const RECHECK: Duration = Duration::from_secs(60);
const RETRY_DELAY: Duration = Duration::from_secs(10);
const CONTENTION_DELAY: Duration = Duration::from_secs(1);

pub mod oauth;
mod store;
#[cfg(test)]
mod tests;

#[derive(Clone)]
pub(super) struct Authorization(Mode);

#[derive(Clone)]
enum Mode {
    Static(HeaderValue),
    Refresh(Arc<Mutex<Session>>),
}

impl Authorization {
    pub(super) async fn from_settings(mut settings: BTreeMap<String, String>) -> Result<Self> {
        if let Some(token) = settings.remove(ACCESS_TOKEN) {
            return Self::from_access_token(&token);
        }
        let redis_url = settings.remove(REDIS_URL).context(
            "Set REDIS_URL for automatic refresh, or AIWS_SIWC_ACCESS_TOKEN for manual mode",
        )?;
        Self::rotating(Store::active(&redis_url).await?, None)
    }

    pub(super) fn for_gateway(store: impl OAuthStore + 'static) -> Result<Self> {
        // Load only for authenticated requests and explicit release probes.
        // A tombstone must not crash the runtime before it can return a 401.
        Self::rotating(store, Some(Instant::now()))
    }

    fn rotating(store: impl OAuthStore + 'static, reload_at: Option<Instant>) -> Result<Self> {
        let endpoint = Url::parse(&format!("{ISSUER}/api/accounts/oauth/token"))?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(15))
            .build()
            .context("Cannot initialize the refresh HTTP client")?;
        let mut session = Session::new(store, http, endpoint);
        session.reload_at = reload_at;
        Ok(Self(Mode::Refresh(Arc::new(Mutex::new(session)))))
    }

    pub(super) fn from_access_token(token: &str) -> Result<Self> {
        Ok(Self(Mode::Static(
            bearer_header(token).context("AIWS_SIWC_ACCESS_TOKEN is invalid")?,
        )))
    }

    pub(super) async fn header(
        &self,
        spawner: Option<&RefreshSpawner>,
    ) -> Result<HeaderValue, Failure> {
        match &self.0 {
            Mode::Static(header) => Ok(header.clone()),
            Mode::Refresh(session) => {
                if let Some(header) = session.lock().await.usable_now() {
                    return Ok(header);
                }
                let session = session.clone();
                // A downstream disconnect must not cancel an exchange that may rotate the token.
                let (send, receive) = oneshot::channel();
                let refresh = async move {
                    let result = session.lock().await.header().await;
                    let _ = send.send(result);
                };
                if let Some(spawner) = spawner {
                    spawner.spawn(refresh);
                } else {
                    drop(tokio::spawn(refresh));
                }
                receive.await.map_err(|_| Failure::Unavailable)?
            }
        }
    }

    pub(super) async fn ready(&self) -> bool {
        let Mode::Refresh(session) = &self.0 else {
            return true;
        };
        let mut session = session.lock().await;
        if session.closed {
            return false;
        }
        match session.store.probe().await {
            Ok(Grant::Manual(token)) => session.pending.is_none() && bearer_header(&token).is_ok(),
            Ok(Grant::Active(attempt, access)) => {
                if access.is_some_and(|value| value.cached().is_err()) {
                    return false;
                }
                if let Some((owner, _)) = &session.pending {
                    // Only gateway stores report an authoritative, unclaimed
                    // revision. It either confirms our write or fences it out.
                    if session.reload_at.is_none() {
                        return false;
                    }
                    if attempt.version != owner.to_string() {
                        let now = Instant::now();
                        session.reload_at = Some(now);
                        session.retry_at = now;
                    }
                    session.pending = None;
                }
                true
            }
            Ok(Grant::Busy | Grant::Revoked) | Err(_) => false,
        }
    }

    pub(super) async fn close(&self) -> Result<()> {
        if let Mode::Refresh(session) = &self.0 {
            let mut session = session.lock().await;
            session.closed = true;
            session.flush().await?;
        }
        Ok(())
    }
}

/// Imports login JSON from stdin, storing only the issued client ID and refresh token in Redis.
pub async fn seed_redis() -> Result<()> {
    let stdin = io::stdin();
    ensure!(
        !stdin.is_terminal(),
        "Pipe the credential JSON from aiws-siwc login: aiws-siwc login | aiws-siwc redis"
    );
    let mut settings = load_process_settings(&[])?;
    let url = settings
        .remove(REDIS_URL)
        .context("Set REDIS_URL or KV_URL")?;
    let credentials = read_import(stdin.lock())?;
    let status = Store::activate(&url, &credentials.client_id, &credentials.refresh_token).await?;
    if status == Seed::Existing {
        eprintln!("Selected the existing Redis session without overwriting its refresh token.");
    }
    writeln!(io::stdout().lock(), "{}", credentials.client_id)
        .context("Cannot write the selected client ID to stdout")?;
    Ok(())
}

#[derive(Deserialize)]
struct ImportedCredentials {
    client_id: String,
    refresh_token: String,
    scope: Option<String>,
}

fn read_import(input: impl Read) -> Result<ImportedCredentials> {
    let mut json = Vec::new();
    input
        .take(MAX_IMPORT_BYTES + 1)
        .read_to_end(&mut json)
        .context("Cannot read credential JSON from stdin")?;
    ensure!(
        json.len() as u64 <= MAX_IMPORT_BYTES,
        "Credential JSON is too large"
    );
    let credentials: ImportedCredentials = serde_json::from_slice(&json).context(
        "Expected credential JSON with client_id and refresh_token from aiws-siwc login",
    )?;
    ensure!(
        credentials.scope.as_deref().is_none_or(|scope| scope
            .split_ascii_whitespace()
            .any(|scope| scope == PLAN_SCOPE)),
        "ChatGPT plan usage was not granted; sign in again and grant it"
    );
    Ok(credentials)
}

pub(super) fn load_process_settings(extra: &[&str]) -> Result<BTreeMap<String, String>> {
    let mut settings = BTreeMap::new();
    for &key in SETTINGS.iter().chain(extra) {
        match env::var(key) {
            Ok(value) => {
                settings.insert(key.to_owned(), value);
            }
            Err(env::VarError::NotPresent) => {}
            Err(error) => return Err(error).with_context(|| format!("Cannot read {key}")),
        }
    }
    apply_redis_url_fallback(&mut settings);
    Ok(settings)
}

fn apply_redis_url_fallback(settings: &mut BTreeMap<String, String>) {
    // KV_URL is the alternate TCP URL supplied by the Upstash Marketplace integration.
    let redis_url = settings.remove(REDIS_URL).filter(|url| !url.is_empty());
    let kv_url = settings.remove(KV_URL).filter(|url| !url.is_empty());
    if let Some(url) = redis_url.or(kv_url) {
        settings.insert(REDIS_URL.to_owned(), url);
    }
}

fn bearer_header(token: &str) -> Result<HeaderValue> {
    let token = token.trim();
    ensure!(
        !token.is_empty() && !token.contains(char::is_whitespace),
        "Expected one nonempty access token"
    );
    let mut header = HeaderValue::from_str(&format!("Bearer {token}"))
        .context("Access token cannot be used as a bearer token")?;
    header.set_sensitive(true);
    Ok(header)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Failure {
    Reauthorize,
    InvalidClient,
    MissingPlanPermission,
    Unavailable,
    Storage,
    RefreshInProgress,
    RefreshUncertain,
}

struct Session {
    store: Box<dyn OAuthStore>,
    // Redis pins a registration at startup. Lambda follows new logins while warm.
    reload_at: Option<Instant>,
    http: reqwest::Client,
    endpoint: Url,
    access: Option<CachedAccess>,
    blocked: Option<Failure>,
    retry_at: Instant,
    acquiring: Option<Attempt>,
    pending: Option<(Uuid, Update)>,
    closed: bool,
}

impl Session {
    fn new(store: impl OAuthStore + 'static, http: reqwest::Client, endpoint: Url) -> Self {
        Self {
            store: Box::new(store),
            reload_at: None,
            http,
            endpoint,
            access: None,
            blocked: None,
            retry_at: Instant::now(),
            acquiring: None,
            pending: None,
            closed: false,
        }
    }

    fn usable_now(&self) -> Option<HeaderValue> {
        let now = Instant::now();
        self.access
            .as_ref()
            .filter(|token| {
                self.pending.is_none()
                    && !self.closed
                    && self.reload_at.is_none_or(|deadline| now < deadline)
                    && now < token.expires_at
                    && (now < token.refresh_at || now < self.retry_at)
            })
            .map(|token| token.header.clone())
    }

    async fn header(&mut self) -> Result<HeaderValue, Failure> {
        if self.closed {
            return Err(Failure::Unavailable);
        }
        self.flush().await.map_err(|_| Failure::Storage)?;
        if self
            .reload_at
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.blocked = None;
            self.access = None;
        }
        if let Some(error) = self.blocked {
            return Err(error);
        }
        if let Some(header) = self.usable_now() {
            return Ok(header);
        }
        if Instant::now() < self.retry_at {
            return Err(Failure::Unavailable);
        }

        // If another worker finished between read and claim, use its new
        // credential. Re-read once, not an unbounded loop on a busy grant.
        let mut raced = false;
        loop {
            let attempt = if let Some(attempt) = self.acquiring.take() {
                attempt
            } else {
                let grant = match self.store.load().await {
                    Ok(grant) => grant,
                    Err(_) => return self.defer(Failure::Storage, RETRY_DELAY),
                };
                if let Some(deadline) = &mut self.reload_at {
                    *deadline = Instant::now() + RECHECK;
                    self.access = None;
                }
                match grant {
                    Grant::Manual(token) => {
                        let access = CachedAccess::manual(&token).map_err(|_| Failure::Storage)?;
                        let header = access.header.clone();
                        self.access = Some(access);
                        return Ok(header);
                    }
                    Grant::Revoked => return self.block(Failure::Reauthorize),
                    Grant::Busy => return self.defer(Failure::RefreshInProgress, CONTENTION_DELAY),
                    Grant::Active(attempt, access) => {
                        if let Some(access) = access {
                            self.access = access.cached()?;
                            if let Some(header) = self.usable_now() {
                                return Ok(header);
                            }
                        }
                        attempt
                    }
                }
            };
            match self.store.claim(&attempt).await {
                Ok(Claim::Acquired(token)) => return self.refresh(attempt, &token).await,
                Ok(Claim::Changed) if self.reload_at.is_some() && !raced => {
                    self.access = None;
                    raced = true;
                }
                Ok(Claim::Busy | Claim::Changed) => {
                    if self.reload_at.is_some() {
                        self.access = None;
                    }
                    return self.defer(Failure::RefreshInProgress, CONTENTION_DELAY);
                }
                Ok(Claim::NoToken) => return self.block(Failure::Reauthorize),
                Err(_) => {
                    // Only a lost claim reply can be retried, with the same owner.
                    self.acquiring = Some(attempt);
                    return self.defer(Failure::Storage, RETRY_DELAY);
                }
            }
        }
    }

    async fn refresh(
        &mut self,
        attempt: Attempt,
        refresh_token: &str,
    ) -> Result<HeaderValue, Failure> {
        let started = Instant::now();
        // A successful conditional claim confirms the current revision even
        // when a lost reply was retried after the previous cache deadline.
        if let Some(deadline) = &mut self.reload_at {
            *deadline = started + RECHECK;
        }
        let issued_at = unix_time();
        let (update, result) = match self.exchange(&attempt.client_id, refresh_token).await {
            Ok(response) => {
                self.access = None;
                // Explicitly denied scope trumps even malformed access fields.
                let access = if response.scope_denied {
                    Err(Failure::MissingPlanPermission)
                } else {
                    response
                        .access
                        .ok_or(Failure::Unavailable)
                        .and_then(|value| value.validate(started, issued_at))
                };
                match access {
                    Ok((cached, shared)) => {
                        self.access = Some(cached);
                        (Update::Rotate(response.refresh_token, Some(shared)), Ok(()))
                    }
                    Err(Failure::MissingPlanPermission) => (
                        Update::RequireLogin(Some(response.refresh_token)),
                        self.block(Failure::MissingPlanPermission),
                    ),
                    Err(error) => {
                        self.retry_at = Instant::now() + RETRY_DELAY;
                        (Update::Rotate(response.refresh_token, None), Err(error))
                    }
                }
            }
            Err(Failure::Reauthorize) => (Update::Revoke, self.block(Failure::Reauthorize)),
            Err(Failure::InvalidClient) => (
                Update::RequireLogin(None),
                self.block(Failure::InvalidClient),
            ),
            // The issuer may already have consumed the token. Leave the durable claim
            // in place rather than letting another process replay the same token.
            Err(Failure::RefreshUncertain) => return self.block(Failure::RefreshUncertain),
            Err(error) => (Update::Keep, self.defer(error, RETRY_DELAY).map(|_| ())),
        };
        self.pending = Some((attempt.owner, update));
        self.flush().await.map_err(|_| Failure::Storage)?;
        result?;
        // Even a successful durable write can outlast a short-lived token.
        self.usable_now().ok_or(Failure::Unavailable)
    }

    async fn exchange(
        &self,
        client_id: &str,
        refresh_token: &str,
    ) -> Result<RefreshResponse, Failure> {
        let response = self
            .http
            .post(self.endpoint.clone())
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", client_id),
                ("refresh_token", refresh_token),
                ("resource", RESOURCE),
            ])
            .send()
            .await
            .map_err(|error| {
                if error.is_connect() {
                    Failure::Unavailable
                } else {
                    Failure::RefreshUncertain
                }
            })?;
        if response.status().is_success() {
            let response: RefreshResponse = response
                .json()
                .await
                .map_err(|_| Failure::RefreshUncertain)?;
            if !oauth::valid_refresh_token(&response.refresh_token) {
                return Err(Failure::RefreshUncertain);
            }
            return Ok(response);
        }
        // A proxy timeout or gateway error may hide a successful exchange,
        // even if the gateway returned an OAuth-shaped error body.
        if matches!(response.status().as_u16(), 400 | 401 | 403 | 429) {
            let error = response
                .json::<OAuthError>()
                .await
                .map_err(|_| Failure::RefreshUncertain)?;
            return Err(match error.error.as_str() {
                "invalid_client" | "unauthorized_client" => Failure::InvalidClient,
                "invalid_grant"
                | "invalid_refresh_token"
                | "token_expired"
                | "refresh_token_expired"
                | "refresh_token_invalidated"
                | "refresh_token_reused" => Failure::Reauthorize,
                "invalid_request"
                | "invalid_scope"
                | "unsupported_grant_type"
                | "temporarily_unavailable"
                | "rate_limit_exceeded" => Failure::Unavailable,
                _ => Failure::RefreshUncertain,
            });
        }
        if response.status() == axum::http::StatusCode::SERVICE_UNAVAILABLE
            && let Ok(error) = response.json::<OAuthError>().await
            && error.error == "temporarily_unavailable"
        {
            return Err(Failure::Unavailable);
        }
        Err(Failure::RefreshUncertain)
    }

    fn defer(&mut self, error: Failure, delay: Duration) -> Result<HeaderValue, Failure> {
        self.retry_at = Instant::now() + delay;
        self.usable_now().ok_or(error)
    }

    fn block<T>(&mut self, error: Failure) -> Result<T, Failure> {
        self.access = None;
        self.blocked = Some(error);
        Err(error)
    }

    async fn flush(&mut self) -> Result<()> {
        if let Some((owner, update)) = &self.pending {
            let committed = self.store.finish(*owner, update).await?;
            self.pending = None;
            if !committed {
                self.access = None;
                self.blocked = Some(Failure::RefreshUncertain);
                if let Some(deadline) = &mut self.reload_at {
                    *deadline = Instant::now();
                }
                bail!("OAuth refresh ownership changed");
            }
        }
        Ok(())
    }
}

fn unix_time() -> u64 {
    SystemTime::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs()
}

impl Access {
    fn cached(&self) -> Result<Option<CachedAccess>, Failure> {
        let started = Instant::now();
        let now = SystemTime::UNIX_EPOCH
            .elapsed()
            .map_err(|_| Failure::Storage)?;
        if self.refresh_at > self.expires_at {
            return Err(Failure::Storage);
        }
        if now.as_secs() >= self.expires_at {
            return Ok(None);
        }
        let deadline = |at: u64| {
            started
                .checked_add(Duration::from_secs(at).saturating_sub(now))
                .ok_or(Failure::Storage)
        };
        Ok(Some(CachedAccess {
            header: bearer_header(&self.token).map_err(|_| Failure::Storage)?,
            refresh_at: deadline(self.refresh_at)?,
            expires_at: deadline(self.expires_at)?,
        }))
    }
}

struct CachedAccess {
    header: HeaderValue,
    refresh_at: Instant,
    expires_at: Instant,
}

impl CachedAccess {
    fn manual(token: &str) -> Result<Self> {
        let deadline = Instant::now() + RECHECK;
        Ok(Self {
            header: bearer_header(token)?,
            refresh_at: deadline,
            expires_at: deadline,
        })
    }
}

#[derive(Deserialize)]
struct RefreshResponse {
    refresh_token: String,
    // Only omission means unchanged scope. Invalid or explicitly narrower
    // scope must block the replacement even if access metadata is malformed.
    #[serde(default, rename = "scope", deserialize_with = "scope_denied")]
    scope_denied: bool,
    // A successful rotation must survive malformed or missing access fields.
    #[serde(flatten)]
    access: Option<IssuedAccess>,
}

fn scope_denied<'de, D: serde::Deserializer<'de>>(input: D) -> Result<bool, D::Error> {
    let scope = serde_json::Value::deserialize(input)?;
    Ok(!scope
        .as_str()
        .is_some_and(|scope| scope.split_ascii_whitespace().any(|s| s == PLAN_SCOPE)))
}

#[derive(Deserialize)]
struct IssuedAccess {
    access_token: String,
    expires_in: u64,
    token_type: String,
}

impl IssuedAccess {
    fn validate(self, started: Instant, issued_at: u64) -> Result<(CachedAccess, Access), Failure> {
        if self.expires_in == 0 || !self.token_type.eq_ignore_ascii_case("bearer") {
            return Err(Failure::Unavailable);
        }
        let lifetime = Duration::from_secs(self.expires_in);
        let expires_at = started.checked_add(lifetime).ok_or(Failure::Unavailable)?;
        if Instant::now() >= expires_at {
            return Err(Failure::Unavailable);
        }
        let cached = CachedAccess {
            header: bearer_header(&self.access_token).map_err(|_| Failure::Unavailable)?,
            refresh_at: expires_at - (lifetime / 10).min(Duration::from_secs(60)),
            expires_at,
        };
        let shared = Access {
            token: self.access_token,
            refresh_at: issued_at.saturating_add((cached.refresh_at - started).as_secs()),
            expires_at: issued_at.saturating_add(self.expires_in),
        };
        Ok((cached, shared))
    }
}

#[derive(Deserialize)]
struct OAuthError {
    error: String,
}
