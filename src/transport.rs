//! One bounded GET. The trait lets a host's tests (and this crate's) script replies.
use std::time::Duration;

use async_trait::async_trait;

/// The service's reply, as read: nothing is interpreted here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub cache_control: Option<String>,
    /// The `Age` header in seconds: how long a cache in front has already held this reply.
    pub age: Option<u64>,
    pub body: Vec<u8>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TransportError {
    #[error("the request timed out")]
    Timeout,
    #[error("the reply is larger than the limit")]
    TooLarge,
    #[error("the request failed: {0}")]
    Other(String),
}

#[async_trait]
pub trait Transport: Send + Sync {
    /// `GET url` with `Accept: text/html` and, when given, `If-None-Match`.
    async fn get(&self, url: &str, if_none_match: Option<&str>) -> Result<Reply, TransportError>;
}

/// Two seconds in all and 256 KiB: this client's own design defaults, apart from the POST cap.
pub const TIMEOUT: Duration = Duration::from_secs(2);
pub const MAX_BODY: usize = 256 * 1024;

/// Over reqwest: no redirects, no cookie store, no proxy from the environment, no headers
/// but `Accept`, `If-None-Match` and the user agent, and no compression (so the size limit
/// is on what is read).
pub struct HttpTransport {
    client: reqwest::Client,
    max_body: usize,
}

impl HttpTransport {
    /// # Errors
    ///
    /// Returns the failure of building the HTTP client.
    pub fn new() -> Result<Self, TransportError> {
        Self::with_limits(TIMEOUT, MAX_BODY)
    }

    /// # Errors
    ///
    /// Returns the failure of building the HTTP client.
    pub fn with_limits(timeout: Duration, max_body: usize) -> Result<Self, TransportError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .no_proxy()
            .user_agent("craftcode-forms-sdk")
            .build()
            .map_err(|error| TransportError::Other(error.to_string()))?;
        Ok(Self { client, max_body })
    }
}

fn failure(error: reqwest::Error) -> TransportError {
    if error.is_timeout() {
        TransportError::Timeout
    } else {
        TransportError::Other(error.without_url().to_string())
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn get(&self, url: &str, if_none_match: Option<&str>) -> Result<Reply, TransportError> {
        let mut request = self.client.get(url).header("accept", "text/html");
        if let Some(tag) = if_none_match {
            request = request.header("if-none-match", tag);
        }
        let mut response = request.send().await.map_err(failure)?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let (content_type, etag, cache_control) = (
            header("content-type"),
            header("etag"),
            header("cache-control"),
        );
        let age = header("age").and_then(|value| value.trim().parse().ok());
        let status = response.status().as_u16();
        if response
            .content_length()
            .is_some_and(|length| length > self.max_body as u64)
        {
            return Err(TransportError::TooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(failure)? {
            if body.len() + chunk.len() > self.max_body {
                return Err(TransportError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Reply {
            status,
            content_type,
            etag,
            cache_control,
            age,
            body,
        })
    }
}
