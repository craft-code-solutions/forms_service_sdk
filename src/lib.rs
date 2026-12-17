//! A host's client for the Forms service's drawn forms (`GET /api/<id>/form?prefix=…`).
//!
//! `FormsClient::get("contact")` returns markup the host may put in a page as trusted HTML,
//! or says why it cannot, and never fails a page: the host shows its own fallback instead.
//! It knows nothing of any web framework. See the README for how a page uses it.
//!
//! * Which id is used comes from the host's trusted [`Config`]: the test id unless the host
//!   said `production`, and a missing setting never falls back to the live id.
//! * One GET per refresh: no redirects, cookies, forwarded headers or proxy, two seconds in
//!   all, 256 KiB at most, and the reply must be exactly the expected form ([`validate`]).
//! * Fragments are cached in process for a placement, for the reply's `max-age` up to 60
//!   seconds, then revalidated with the `ETag`. During an outage the last verified copy
//!   is used for up to 15 minutes after its last successful check. A 403 or 404 (the form
//!   is disabled) or an invalid reply drops the copy at once.
mod config;
mod transport;
pub mod validate;

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

pub use config::{Config, ConfigError, Mode, PlacementConfig};
pub use transport::{HttpTransport, MAX_BODY, Reply, TIMEOUT, Transport, TransportError};
pub use uuid::Uuid;

/// The longest a copy is used without asking the service.
pub const MAX_FRESH: Duration = Duration::from_secs(60);
/// How long a copy may stand in for an unreachable service, from its last successful check.
pub const MAX_STALE: Duration = Duration::from_mins(15);
/// After a failed refresh, how long before the service is asked again for that placement.
pub const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(5);

/// Time as the client reads it; tests move it by hand.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Markup that has passed [`validate::verify`] for one placement. Only this type is meant to
/// reach a host's raw-HTML insertion point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedHtml(String);

impl TrustedHtml {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Where a returned fragment came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// A 200 just now.
    Fetched,
    /// A copy still fresh: no request was made.
    Cached,
    /// A 304 just now.
    Revalidated,
    /// The service could not be reached; the last verified copy.
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    pub html: TrustedHtml,
    pub source: Source,
}

/// Why there is no form to show. The host shows its own contact fallback for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Unavailable {
    #[error("not a placement the host declared")]
    UnknownPlacement,
    /// 403, 404 or disabled.
    #[error("the service has no form for this id")]
    Gone,
    /// The reply was not the expected form, type, status or size.
    #[error("the service's reply was not usable")]
    Invalid,
    /// Timeout, connection failure, 5xx or 429, with no copy young enough.
    #[error("the service could not be reached")]
    Down,
}

struct Entry {
    html: TrustedHtml,
    etag: Option<String>,
    /// The last successful check (200 or 304).
    checked: Instant,
    fresh_until: Instant,
    /// How long the last reply allowed a copy to be used, for a 304 that says nothing.
    ttl: Duration,
    /// Whether the copy may stand in for an unreachable service. Not after `no-cache`, which
    /// means "revalidate before every reuse".
    stale_ok: bool,
}

#[derive(Default)]
struct State {
    entry: Option<Entry>,
    /// No request before this time: the last one failed.
    retry_at: Option<Instant>,
}

struct Slot {
    url: String,
    base: String,
    id: Uuid,
    prefix: String,
    /// Held across a refresh: one request at a time per placement, others wait for its result.
    state: tokio::sync::Mutex<State>,
}

pub struct FormsClient {
    config: Config,
    slots: BTreeMap<String, Slot>,
    transport: Arc<dyn Transport>,
    clock: Arc<dyn Clock>,
}

impl FormsClient {
    /// With the real HTTP transport and clock.
    ///
    /// # Errors
    ///
    /// Returns the failure of building the HTTP client.
    pub fn new(config: Config) -> Result<Self, TransportError> {
        Ok(Self::with(
            config,
            Arc::new(HttpTransport::new()?),
            Arc::new(SystemClock),
        ))
    }

    #[must_use]
    pub fn with(config: Config, transport: Arc<dyn Transport>, clock: Arc<dyn Clock>) -> Self {
        let slots = config
            .placements
            .iter()
            .map(|(name, placement)| {
                let url = format!(
                    "{}/api/{}/form?prefix={}",
                    config.base, placement.id, placement.prefix
                );
                let slot = Slot {
                    url,
                    base: config.base.clone(),
                    id: placement.id,
                    prefix: placement.prefix.clone(),
                    state: tokio::sync::Mutex::default(),
                };
                (name.clone(), slot)
            })
            .collect();
        Self {
            config,
            slots,
            transport,
            clock,
        }
    }

    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The form for a declared placement.
    ///
    /// # Errors
    ///
    /// `Unavailable`, for which the host shows its own fallback.
    pub async fn get(&self, placement: &str) -> Result<Fragment, Unavailable> {
        let slot = self
            .slots
            .get(placement)
            .ok_or(Unavailable::UnknownPlacement)?;
        let mut state = slot.state.lock().await;
        let now = self.clock.now();
        if let Some(entry) = &state.entry
            && now < entry.fresh_until
        {
            return Ok(fragment(entry, Source::Cached));
        }
        if state.retry_at.is_some_and(|at| now < at) {
            return outage(&mut state, now);
        }
        let if_none_match = state.entry.as_ref().and_then(|e| e.etag.clone());
        let reply = self
            .transport
            .get(&slot.url, if_none_match.as_deref())
            .await;
        let now = self.clock.now();
        match reply {
            Err(TransportError::TooLarge) => Err(discard(&mut state, Unavailable::Invalid)),
            Err(_) => fail(&mut state, now),
            Ok(reply) => accept(slot, &mut state, reply, now),
        }
    }
}

fn accept(
    slot: &Slot,
    state: &mut State,
    reply: Reply,
    now: Instant,
) -> Result<Fragment, Unavailable> {
    match reply.status {
        200 => {
            let verified = validate::verify(
                reply.content_type.as_deref(),
                &reply.body,
                &slot.base,
                slot.id,
                &slot.prefix,
            );
            let Ok(html) = verified else {
                return Err(discard(state, Unavailable::Invalid));
            };
            let policy = Policy::of(reply.cache_control.as_deref(), reply.age);
            if policy == Policy::NoStore {
                // Served for this request only: nothing of it is kept, and whatever was kept
                // before is no longer the service's word.
                state.entry = None;
                state.retry_at = None;
                return Ok(Fragment {
                    html: TrustedHtml(html),
                    source: Source::Fetched,
                });
            }
            let entry = Entry {
                html: TrustedHtml(html),
                etag: reply.etag,
                checked: now,
                fresh_until: now + policy.remaining(),
                ttl: policy.lifetime(),
                stale_ok: policy.stale_ok(),
            };
            let out = fragment(&entry, Source::Fetched);
            state.entry = Some(entry);
            state.retry_at = None;
            Ok(out)
        }
        304 => {
            // A 304 can only mean "the copy sent in `If-None-Match` is current".
            let Some(entry) = state.entry.as_mut().filter(|e| e.etag.is_some()) else {
                return Err(discard(state, Unavailable::Invalid));
            };
            // What the 304 says about caching wins; saying nothing keeps what was known.
            let policy = match reply.cache_control.as_deref() {
                Some(value) => Policy::of(Some(value), reply.age),
                None => Policy::Fresh {
                    lifetime: entry.ttl,
                    age: Duration::from_secs(reply.age.unwrap_or(0)),
                    stale_ok: entry.stale_ok,
                },
            };
            if policy == Policy::NoStore {
                let out = fragment(entry, Source::Revalidated);
                discard(state, Unavailable::Gone);
                return Ok(out);
            }
            entry.ttl = policy.lifetime();
            entry.stale_ok = policy.stale_ok();
            entry.checked = now;
            entry.fresh_until = now + policy.remaining();
            let out = fragment(entry, Source::Revalidated);
            state.retry_at = None;
            Ok(out)
        }
        403 | 404 => Err(discard(state, Unavailable::Gone)),
        429 | 500..=599 => fail(state, now),
        _ => Err(discard(state, Unavailable::Invalid)),
    }
}

fn fragment(entry: &Entry, source: Source) -> Fragment {
    Fragment {
        html: entry.html.clone(),
        source,
    }
}

fn discard(state: &mut State, why: Unavailable) -> Unavailable {
    state.entry = None;
    state.retry_at = None;
    why
}

fn fail(state: &mut State, now: Instant) -> Result<Fragment, Unavailable> {
    state.retry_at = Some(now + RETRY_AFTER_FAILURE);
    outage(state, now)
}

/// The last verified copy while it is young enough, else nothing (and the copy is dropped).
fn outage(state: &mut State, now: Instant) -> Result<Fragment, Unavailable> {
    match &state.entry {
        Some(entry)
            if entry.stale_ok && now.saturating_duration_since(entry.checked) <= MAX_STALE =>
        {
            Ok(fragment(entry, Source::Stale))
        }
        _ => {
            state.entry = None;
            Err(Unavailable::Down)
        }
    }
}

/// What a reply says about keeping it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Policy {
    /// `no-store`: used for this request and never kept.
    NoStore,
    /// A lifetime (the reply's `max-age`, at most [`MAX_FRESH`]; none means zero) of which
    /// `age` has already passed in a cache in front. `stale_ok` is false after `no-cache`.
    Fresh {
        lifetime: Duration,
        age: Duration,
        stale_ok: bool,
    },
}

impl Policy {
    fn of(cache_control: Option<&str>, age: Option<u64>) -> Self {
        let age = Duration::from_secs(age.unwrap_or(0));
        let mut lifetime = Duration::ZERO;
        let mut stale_ok = true;
        let directives: Vec<String> = cache_control
            .unwrap_or_default()
            .split(',')
            .map(|d| d.trim().to_ascii_lowercase())
            .collect();
        // `no-store` wins over everything, wherever it is written.
        if directives.iter().any(|d| d == "no-store") {
            return Self::NoStore;
        }
        for directive in &directives {
            if directive == "no-cache" {
                lifetime = Duration::ZERO;
                stale_ok = false;
                break;
            }
            if let Some(n) = directive.strip_prefix("max-age=") {
                lifetime = Duration::from_secs(n.trim_matches('"').parse().unwrap_or(0));
            }
        }
        Self::Fresh {
            lifetime: lifetime.min(MAX_FRESH),
            age,
            stale_ok,
        }
    }

    fn lifetime(self) -> Duration {
        match self {
            Self::NoStore => Duration::ZERO,
            Self::Fresh { lifetime, .. } => lifetime,
        }
    }

    /// The lifetime left: what remains of the capped lifetime after `Age`, never negative.
    fn remaining(self) -> Duration {
        match self {
            Self::NoStore => Duration::ZERO,
            Self::Fresh { lifetime, age, .. } => lifetime.saturating_sub(age),
        }
    }

    fn stale_ok(self) -> bool {
        matches!(self, Self::Fresh { stale_ok: true, .. })
    }
}

#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod transport_tests;
#[cfg(test)]
mod validate_tests;
