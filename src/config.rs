//! What a host tells the client, from its own trusted configuration: the Forms origin, which
//! mode it runs in and the placements it declares. Nothing here comes from a request.
use std::collections::BTreeMap;

use uuid::Uuid;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("the Forms address `{0}` is not usable: {1}")]
    Base(String, &'static str),
    #[error("mode `{0}` is not `test` or `production`")]
    Mode(String),
    #[error("placement `{0}` is declared twice")]
    DuplicatePlacement(String),
    #[error(
        "`{0}` is not an id prefix: lowercase letters, digits and hyphens, starting with a letter, at most 48 characters"
    )]
    Prefix(String),
    #[error("production mode needs a live id for placement `{0}`")]
    MissingLiveId(String),
    #[error("placement `{0}` has the same id for live and test")]
    SameId(String),
}

/// Which of a form's two ids is used. Test is the default: the live id is used only when the
/// host says `production` in so many words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Test,
    Production,
}

impl Mode {
    /// An unset or empty value is `Test`. Anything but `test` and `production` is an error,
    /// so a typo never selects the live id (or silently the test one).
    ///
    /// # Errors
    ///
    /// Returns `ConfigError::Mode` for any other value.
    pub fn parse(value: Option<&str>) -> Result<Self, ConfigError> {
        match value.map(str::trim) {
            None | Some("" | "test") => Ok(Self::Test),
            Some("production") => Ok(Self::Production),
            Some(other) => Err(ConfigError::Mode(other.to_owned())),
        }
    }
}

/// A form the host declares it will draw somewhere.
#[derive(Debug, Clone)]
pub struct PlacementConfig {
    /// What pages call it.
    pub name: String,
    /// The id prefix of its markup: unique per occurrence on a page.
    pub prefix: String,
    pub test_id: Uuid,
    /// Needed only in production mode.
    pub live_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub(crate) struct Placement {
    pub prefix: String,
    pub id: Uuid,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// `scheme://host[:port]`, no trailing slash: exactly what a form's action starts with.
    pub(crate) base: String,
    pub(crate) mode: Mode,
    pub(crate) placements: BTreeMap<String, Placement>,
}

impl Config {
    /// `base` must be the service's `FORMS_PUBLIC_URL`: `https://host`, or `http://` only for
    /// a loopback host. The id each placement uses is picked here, once.
    ///
    /// # Errors
    ///
    /// Returns a `ConfigError` for an unusable address, a bad or repeated placement or a
    /// production mode without live ids. A missing setting never selects another id.
    pub fn new(
        base: &str,
        mode: Mode,
        placements: Vec<PlacementConfig>,
    ) -> Result<Self, ConfigError> {
        let base = normalize_base(base)?;
        let mut chosen = BTreeMap::new();
        for placement in placements {
            if !is_prefix(&placement.prefix) {
                return Err(ConfigError::Prefix(placement.prefix));
            }
            if placement.live_id == Some(placement.test_id) {
                return Err(ConfigError::SameId(placement.name));
            }
            let id = match mode {
                Mode::Test => placement.test_id,
                Mode::Production => placement
                    .live_id
                    .ok_or_else(|| ConfigError::MissingLiveId(placement.name.clone()))?,
            };
            let entry = Placement {
                prefix: placement.prefix,
                id,
            };
            if chosen.insert(placement.name.clone(), entry).is_some() {
                return Err(ConfigError::DuplicatePlacement(placement.name));
            }
        }
        Ok(Self {
            base,
            mode,
            placements: chosen,
        })
    }

    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The origin the assets (`/api/embed/form.js`, `form.css`) are loaded from.
    #[must_use]
    pub fn base(&self) -> &str {
        &self.base
    }

    /// The id a placement posts to in the chosen mode.
    #[must_use]
    pub fn id_of(&self, placement: &str) -> Option<Uuid> {
        self.placements.get(placement).map(|p| p.id)
    }
}

fn is_prefix(prefix: &str) -> bool {
    prefix.len() <= 48
        && prefix.starts_with(|c: char| c.is_ascii_lowercase())
        && prefix
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn normalize_base(base: &str) -> Result<String, ConfigError> {
    let bad = |why| ConfigError::Base(base.to_owned(), why);
    let url = reqwest::Url::parse(base).map_err(|_| bad("not an address"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("no credentials"));
    }
    if url.query().is_some() || url.fragment().is_some() || url.path() != "/" {
        return Err(bad("no path, query or fragment"));
    }
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        _ => return Err(bad("use https (http only for localhost)")),
    }
    Ok(url.origin().ascii_serialization())
}
