//! Storage contract for the proxy's rotating OAuth session. Never log these values.

use anyhow::{Result, ensure};
use futures_util::future::BoxFuture;
use uuid::Uuid;

/// A previously validated access token shared across execution environments.
#[cfg_attr(test, derive(Clone))]
pub struct Access {
    /// Raw bearer credential, without the scheme.
    pub token: String,
    /// Unix time in seconds to start refreshing before expiry.
    pub refresh_at: u64,
    /// Unix time in seconds after which this credential must not be used.
    pub expires_at: u64,
}

/// One conditional acquisition. Retries must use the same identity and revision.
pub struct Attempt {
    /// Random operation ID, also used to identify an acknowledged commit.
    pub owner: Uuid,
    /// Registration that issued the refresh token, not the registration entry point.
    pub client_id: String,
    /// Last committed revision observed before claiming.
    pub version: String,
}

impl Attempt {
    /// Start an independent attempt against a specific registration and revision.
    pub fn new(client_id: String, version: String) -> Result<Self> {
        validate_client(&client_id)?;
        Ok(Self {
            owner: Uuid::new_v4(),
            client_id,
            version,
        })
    }
}

pub(super) fn validate_client(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 200
            && id != crate::REGISTRATION_CLIENT
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
        "Expected the issued OAuth client ID"
    );
    Ok(())
}

/// Check the opaque token format without exposing its value in diagnostics.
pub fn valid_refresh_token(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Current credentials and the revision from which an exchange may start.
pub enum Grant {
    /// Legacy manual access while migrating to an OAuth session.
    Manual(String),
    /// An active registration and optional shared access token.
    Active(Attempt, Option<Access>),
    /// The grant was revoked or requires fresh consent. Never fall back to an old login.
    Revoked,
    /// Another worker owns the refresh. Never steal a claim by elapsed time.
    Busy,
}

/// Outcome of a conditional claim on the rotating refresh token.
pub enum Claim {
    /// Only the owner may submit this token to the issuer.
    Acquired(String),
    /// A different operation owns the claim.
    Busy,
    /// The registration or its revision changed. Read it again.
    Changed,
    /// No usable grant exists.
    NoToken,
}

/// A definite issuer outcome to persist atomically before using new credentials.
pub enum Update {
    /// The issuer did not consume the refresh token.
    Keep,
    /// Replace the refresh token, even if the returned access token was unusable.
    Rotate(String, Option<Access>),
    /// Quarantine a rejected registration, retaining the replacement token if issued.
    RequireLogin(Option<String>),
    /// Leave a tombstone rather than permitting replay of a revoked token.
    Revoke,
}

/// Atomic store for a single upstream OAuth session, shared by all proxy routes.
pub trait OAuthStore: Send + Sync {
    /// Read the active grant, without claiming it.
    fn load(&self) -> BoxFuture<'_, Result<Grant>>;
    /// Read the grant for a deployment probe. Gateway stores must return a
    /// strongly consistent revision, report unresolved claims as `Busy`, and
    /// verify that renewal credentials are present before returning `Active`.
    fn probe(&self) -> BoxFuture<'_, Result<Grant>> {
        self.load()
    }
    /// Acquire the observed revision exclusively, or resume this same owner.
    fn claim<'a>(&'a self, attempt: &'a Attempt) -> BoxFuture<'a, Result<Claim>>;
    /// Finish a claim exactly once. Return false if ownership was lost.
    fn finish<'a>(&'a self, owner: Uuid, update: &'a Update) -> BoxFuture<'a, Result<bool>>;
}
