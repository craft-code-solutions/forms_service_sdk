use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use uuid::Uuid;

use super::*;
use crate::validate_tests::{BASE, GOLDEN};

const TEST: u128 = 0x1234;
const LIVE: u128 = 0x7777;
const SECOND_TEST: u128 = 0x2222;

struct ManualClock {
    start: Instant,
    offset: Mutex<Duration>,
}

impl ManualClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            start: Instant::now(),
            offset: Mutex::default(),
        })
    }
    fn advance(&self, by: Duration) {
        *self.offset.lock().unwrap() += by;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.start + *self.offset.lock().unwrap()
    }
}

/// Replies in order, and what was asked.
#[derive(Default)]
struct Scripted {
    replies: Mutex<VecDeque<Result<Reply, TransportError>>>,
    requests: Mutex<Vec<(String, Option<String>)>>,
}

impl Scripted {
    fn push(&self, reply: Result<Reply, TransportError>) {
        self.replies.lock().unwrap().push_back(reply);
    }
    fn requests(&self) -> Vec<(String, Option<String>)> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl Transport for Scripted {
    async fn get(&self, url: &str, inm: Option<&str>) -> Result<Reply, TransportError> {
        self.requests
            .lock()
            .unwrap()
            .push((url.to_owned(), inm.map(str::to_owned)));
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("an unexpected request")
    }
}

#[allow(clippy::unnecessary_wraps)] // the shape the transport returns
fn ok(body: &str, etag: &str) -> Result<Reply, TransportError> {
    Ok(Reply {
        status: 200,
        content_type: Some("text/html; charset=utf-8".into()),
        etag: Some(etag.into()),
        cache_control: Some("public, max-age=60".into()),
        age: None,
        body: body.as_bytes().to_vec(),
    })
}

#[allow(clippy::unnecessary_wraps)] // the shape the transport returns
fn status(code: u16) -> Result<Reply, TransportError> {
    Ok(Reply {
        status: code,
        content_type: Some("application/json".into()),
        etag: None,
        cache_control: Some("no-store".into()),
        age: None,
        body: br#"{"error":"x"}"#.to_vec(),
    })
}

#[allow(clippy::unnecessary_wraps)] // the shape the transport returns
fn not_modified() -> Result<Reply, TransportError> {
    Ok(Reply {
        status: 304,
        content_type: None,
        etag: None,
        cache_control: Some("public, max-age=60".into()),
        age: None,
        body: Vec::new(),
    })
}

/// A second form's markup: the golden one under another id and prefix.
fn second_form() -> String {
    GOLDEN
        .replace("contact_", "trip_")
        .replace("000000001234", "000000002222")
}

fn placements() -> Vec<PlacementConfig> {
    vec![
        PlacementConfig {
            name: "contact".into(),
            prefix: "contact".into(),
            test_id: Uuid::from_u128(TEST),
            live_id: Some(Uuid::from_u128(LIVE)),
        },
        PlacementConfig {
            name: "trip".into(),
            prefix: "trip".into(),
            test_id: Uuid::from_u128(SECOND_TEST),
            live_id: None,
        },
    ]
}

fn client(mode: Mode) -> (FormsClient, Arc<Scripted>, Arc<ManualClock>) {
    let mut list = placements();
    if mode == Mode::Test {
        list[0].live_id = Some(Uuid::from_u128(LIVE));
    }
    let transport = Arc::new(Scripted::default());
    let clock = ManualClock::new();
    let config = Config::new(BASE, mode, list).unwrap();
    (
        FormsClient::with(config, transport.clone(), clock.clone()),
        transport,
        clock,
    )
}

fn url(id: u128, prefix: &str) -> String {
    format!("{BASE}/api/{}/form?prefix={prefix}", Uuid::from_u128(id))
}

#[tokio::test]
async fn first_200_fresh_hit_expired_304_and_changed_200() {
    let (client, transport, clock) = client(Mode::Test);
    transport.push(ok(GOLDEN, "\"a\""));
    let first = client.get("contact").await.unwrap();
    assert_eq!(first.source, Source::Fetched);
    assert_eq!(first.html.as_str(), GOLDEN);
    assert_eq!(transport.requests(), [(url(TEST, "contact"), None)]);

    // Fresh: no I/O at all, up to the 60 seconds the service allows.
    clock.advance(Duration::from_secs(59));
    assert_eq!(client.get("contact").await.unwrap().source, Source::Cached);
    assert_eq!(transport.requests().len(), 1);

    // Expired: revalidated with the validator; a 304 extends the known copy.
    clock.advance(Duration::from_secs(2));
    transport.push(not_modified());
    let again = client.get("contact").await.unwrap();
    assert_eq!(again.source, Source::Revalidated);
    assert_eq!(again.html.as_str(), GOLDEN);
    assert_eq!(
        transport.requests()[1],
        (url(TEST, "contact"), Some("\"a\"".to_owned()))
    );
    clock.advance(Duration::from_secs(30));
    assert_eq!(client.get("contact").await.unwrap().source, Source::Cached);
    assert_eq!(transport.requests().len(), 2);

    // Changed: a 200 replaces the copy and its validator.
    clock.advance(Duration::from_secs(31));
    let changed = GOLDEN.replace("Send message", "Send it");
    transport.push(ok(&changed, "\"b\""));
    let third = client.get("contact").await.unwrap();
    assert_eq!(third.source, Source::Fetched);
    assert!(third.html.as_str().contains("Send it"));
    clock.advance(Duration::from_secs(61));
    transport.push(not_modified());
    client.get("contact").await.unwrap();
    assert_eq!(transport.requests()[3].1.as_deref(), Some("\"b\""));
}

#[tokio::test]
async fn freshness_is_the_replys_max_age_never_more_than_sixty_seconds() {
    for (cache_control, fresh) in [
        ("public, max-age=10", 10),
        ("public, max-age=3600", 60),
        ("public, max-age=60, no-cache", 0),
        ("", 0),
    ] {
        let (client, transport, clock) = client(Mode::Test);
        let mut reply = ok(GOLDEN, "\"a\"").unwrap();
        reply.cache_control = (!cache_control.is_empty()).then(|| cache_control.to_owned());
        transport.push(Ok(reply));
        client.get("contact").await.unwrap();
        clock.advance(Duration::from_secs(fresh.max(1) - 1));
        if fresh > 0 {
            assert_eq!(
                client.get("contact").await.unwrap().source,
                Source::Cached,
                "{cache_control}"
            );
        }
        clock.advance(Duration::from_secs(u64::from(fresh > 0)));
        transport.push(not_modified());
        assert_eq!(
            client.get("contact").await.unwrap().source,
            Source::Revalidated,
            "{cache_control}"
        );
    }
}

#[tokio::test]
async fn an_outage_uses_the_last_verified_copy_for_fifteen_minutes_then_the_fallback() {
    let (client, transport, clock) = client(Mode::Test);
    transport.push(ok(GOLDEN, "\"a\""));
    client.get("contact").await.unwrap();
    clock.advance(Duration::from_secs(61));
    transport.push(Err(TransportError::Timeout));
    let stale = client.get("contact").await.unwrap();
    assert_eq!(stale.source, Source::Stale);
    assert_eq!(stale.html.as_str(), GOLDEN);
    // A failed refresh is not retried for a few seconds: the page stays fast.
    assert_eq!(client.get("contact").await.unwrap().source, Source::Stale);
    assert_eq!(transport.requests().len(), 2);
    // Still down at ten minutes (a 5xx this time): still the copy.
    clock.advance(Duration::from_secs(600));
    transport.push(status(503));
    assert_eq!(client.get("contact").await.unwrap().source, Source::Stale);
    // Fifteen minutes after the last successful check, no more copy.
    clock.advance(Duration::from_secs(300));
    transport.push(Err(TransportError::Other("refused".into())));
    assert_eq!(client.get("contact").await, Err(Unavailable::Down));
    // The service is back: a plain 200, since nothing is kept to revalidate.
    clock.advance(Duration::from_secs(6));
    transport.push(ok(GOLDEN, "\"a\""));
    let back = client.get("contact").await.unwrap();
    assert_eq!(back.source, Source::Fetched);
    assert_eq!(transport.requests().last().unwrap().1, None);
}

#[tokio::test]
async fn a_cold_outage_is_the_fallback_and_asks_again_after_a_pause() {
    let (client, transport, clock) = client(Mode::Test);
    transport.push(Err(TransportError::Timeout));
    assert_eq!(client.get("contact").await, Err(Unavailable::Down));
    assert_eq!(client.get("contact").await, Err(Unavailable::Down));
    assert_eq!(
        transport.requests().len(),
        1,
        "no hammering a failing service"
    );
    clock.advance(RETRY_AFTER_FAILURE);
    transport.push(ok(GOLDEN, "\"a\""));
    assert_eq!(client.get("contact").await.unwrap().source, Source::Fetched);
}

#[tokio::test]
async fn disabled_unknown_or_invalid_drops_the_copy_at_once() {
    for (reply, why) in [
        (status(404), Unavailable::Gone),
        (status(403), Unavailable::Gone),
        (status(400), Unavailable::Invalid),
        (status(302), Unavailable::Invalid),
        (ok("<p>not a form</p>", "\"x\""), Unavailable::Invalid),
        (
            ok(
                &GOLDEN.replace("</craft-form>", "<script>x</script></craft-form>"),
                "\"x\"",
            ),
            Unavailable::Invalid,
        ),
        (Err(TransportError::TooLarge), Unavailable::Invalid),
        (status(418), Unavailable::Invalid),
    ] {
        let (client, transport, clock) = client(Mode::Test);
        transport.push(ok(GOLDEN, "\"a\""));
        client.get("contact").await.unwrap();
        clock.advance(Duration::from_secs(61));
        transport.push(reply);
        assert_eq!(client.get("contact").await, Err(why), "{why}");
        // Nothing stands in for it, not even inside the outage window.
        transport.push(Err(TransportError::Timeout));
        assert_eq!(client.get("contact").await, Err(Unavailable::Down));
    }
}

#[tokio::test]
async fn a_304_without_a_copy_is_invalid() {
    let (client, transport, _) = client(Mode::Test);
    transport.push(not_modified());
    assert_eq!(client.get("contact").await, Err(Unavailable::Invalid));
}

#[tokio::test]
async fn placements_never_share_a_copy_and_unknown_ones_are_refused() {
    let (client, transport, _) = client(Mode::Test);
    transport.push(ok(GOLDEN, "\"a\""));
    transport.push(ok(&second_form(), "\"t\""));
    let contact = client.get("contact").await.unwrap();
    let trip = client.get("trip").await.unwrap();
    assert!(contact.html.as_str().contains("contact_trap"));
    assert!(trip.html.as_str().contains("trip_trap"));
    assert!(!trip.html.as_str().contains("contact_trap"));
    assert_eq!(
        transport
            .requests()
            .iter()
            .map(|r| r.0.clone())
            .collect::<Vec<_>>(),
        [url(TEST, "contact"), url(SECOND_TEST, "trip")]
    );
    assert_eq!(
        client.get("other").await,
        Err(Unavailable::UnknownPlacement)
    );
    assert_eq!(client.get("").await, Err(Unavailable::UnknownPlacement));
    assert_eq!(transport.requests().len(), 2);
}

#[tokio::test]
async fn another_placements_markup_is_refused_even_from_the_right_url() {
    // A proxy or bug answering the trip form's URL with the contact form's markup.
    let (client, transport, _) = client(Mode::Test);
    transport.push(ok(GOLDEN, "\"a\""));
    assert_eq!(client.get("trip").await, Err(Unavailable::Invalid));
}

#[tokio::test]
async fn one_refresh_at_a_time_per_placement() {
    let (client, transport, _) = client(Mode::Test);
    let client = Arc::new(client);
    transport.push(ok(GOLDEN, "\"a\""));
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let client = client.clone();
            tokio::spawn(async move { client.get("contact").await })
        })
        .collect();
    for task in tasks {
        assert_eq!(task.await.unwrap().unwrap().html.as_str(), GOLDEN);
    }
    assert_eq!(transport.requests().len(), 1);
}

#[tokio::test]
async fn test_is_the_default_and_production_must_be_chosen_in_so_many_words() {
    assert_eq!(Mode::parse(None).unwrap(), Mode::Test);
    assert_eq!(Mode::parse(Some("")).unwrap(), Mode::Test);
    assert_eq!(Mode::parse(Some("test")).unwrap(), Mode::Test);
    assert_eq!(Mode::parse(Some("production")).unwrap(), Mode::Production);
    for typo in ["prod", "Production", "live", "true", "1"] {
        assert!(Mode::parse(Some(typo)).is_err(), "{typo}");
    }
    let test = Config::new(BASE, Mode::Test, placements()).unwrap();
    assert_eq!(test.id_of("contact"), Some(Uuid::from_u128(TEST)));
    assert_eq!(test.id_of("trip"), Some(Uuid::from_u128(SECOND_TEST)));
    // The live id exists in the config and is still not used.
    let (client, transport, _) = client(Mode::Test);
    transport.push(ok(GOLDEN, "\"a\""));
    client.get("contact").await.unwrap();
    assert!(
        !transport.requests()[0]
            .0
            .contains(&Uuid::from_u128(LIVE).to_string())
    );

    // Production uses the live id, and refuses a placement that has none rather than
    // falling back to its test id.
    let mut with_live = placements();
    with_live[1].live_id = Some(Uuid::from_u128(0x3333));
    let live = Config::new(BASE, Mode::Production, with_live).unwrap();
    assert_eq!(live.id_of("contact"), Some(Uuid::from_u128(LIVE)));
    assert_eq!(
        Config::new(BASE, Mode::Production, placements()).unwrap_err(),
        ConfigError::MissingLiveId("trip".into())
    );
    let transport = Arc::new(Scripted::default());
    let production = FormsClient::with(live, transport.clone(), ManualClock::new());
    let live_form = GOLDEN.replace("000000001234", "000000007777");
    transport.push(ok(&live_form, "\"l\""));
    production.get("contact").await.unwrap();
    assert_eq!(transport.requests()[0].0, url(LIVE, "contact"));
    // Markup posting to the test id is not accepted for the live placement.
    transport.push(ok(GOLDEN, "\"a\""));
    let mut other = placements();
    other[1].live_id = Some(Uuid::from_u128(0x3333));
    let production = FormsClient::with(
        Config::new(BASE, Mode::Production, other).unwrap(),
        transport.clone(),
        ManualClock::new(),
    );
    assert_eq!(production.get("contact").await, Err(Unavailable::Invalid));
}

#[test]
fn the_service_address_must_be_https_or_loopback_and_nothing_more() {
    let build = |base: &str| Config::new(base, Mode::Test, placements());
    assert_eq!(
        build("https://forms.example.com").unwrap().base(),
        "https://forms.example.com"
    );
    assert_eq!(
        build("https://forms.example.com/").unwrap().base(),
        "https://forms.example.com"
    );
    assert_eq!(
        build("http://localhost:8080").unwrap().base(),
        "http://localhost:8080"
    );
    assert_eq!(
        build("http://127.0.0.1:8080").unwrap().base(),
        "http://127.0.0.1:8080"
    );
    for bad in [
        "http://forms.example.com",
        "ftp://localhost",
        "https://user:pw@forms.example.com",
        "https://forms.example.com/api",
        "https://forms.example.com?x=1",
        "https://forms.example.com#x",
        "forms.example.com",
        "",
        "http://localhost.evil.example",
    ] {
        assert!(build(bad).is_err(), "{bad}");
    }
}

#[test]
fn placements_are_checked_when_declared() {
    let mut list = placements();
    list[0].prefix = "Bad Prefix".into();
    assert!(matches!(
        Config::new(BASE, Mode::Test, list).unwrap_err(),
        ConfigError::Prefix(_)
    ));
    let mut list = placements();
    list[1].name = "contact".into();
    assert!(matches!(
        Config::new(BASE, Mode::Test, list).unwrap_err(),
        ConfigError::DuplicatePlacement(_)
    ));
    let mut list = placements();
    list[0].live_id = Some(Uuid::from_u128(TEST));
    assert!(matches!(
        Config::new(BASE, Mode::Test, list).unwrap_err(),
        ConfigError::SameId(_)
    ));
}

fn aged(mut reply: Result<Reply, TransportError>, age: u64) -> Result<Reply, TransportError> {
    if let Ok(reply) = &mut reply {
        reply.age = Some(age);
    }
    reply
}

fn with_cache_control(
    mut reply: Result<Reply, TransportError>,
    value: &str,
) -> Result<Reply, TransportError> {
    if let Ok(reply) = &mut reply {
        reply.cache_control = Some(value.to_owned());
    }
    reply
}

#[tokio::test]
async fn remaining_freshness_is_the_capped_lifetime_less_the_age_already_spent() {
    // max-age=60 with Age=55: five seconds left, not a fresh minute.
    let (client, transport, clock) = client(Mode::Test);
    transport.push(aged(ok(GOLDEN, "\"a\""), 55));
    client.get("contact").await.unwrap();
    clock.advance(Duration::from_secs(4));
    assert_eq!(client.get("contact").await.unwrap().source, Source::Cached);
    clock.advance(Duration::from_secs(1));
    transport.push(not_modified());
    assert_eq!(
        client.get("contact").await.unwrap().source,
        Source::Revalidated
    );
    assert_eq!(
        transport.requests().len(),
        2,
        "asked again at five seconds, not at sixty"
    );

    // Age at or past the lifetime: expired on arrival, revalidated on the next request.
    for age in [60, 61, 3600] {
        let (client, transport, _) = self::client(Mode::Test);
        transport.push(aged(ok(GOLDEN, "\"a\""), age));
        assert_eq!(client.get("contact").await.unwrap().source, Source::Fetched);
        transport.push(not_modified());
        assert_eq!(
            client.get("contact").await.unwrap().source,
            Source::Revalidated,
            "Age={age}"
        );
    }

    // The cap applies before the age: max-age=3600, Age=50 leaves ten seconds, not 3550.
    let (client, transport, clock) = self::client(Mode::Test);
    transport.push(aged(
        with_cache_control(ok(GOLDEN, "\"a\""), "max-age=3600"),
        50,
    ));
    client.get("contact").await.unwrap();
    clock.advance(Duration::from_secs(9));
    assert_eq!(client.get("contact").await.unwrap().source, Source::Cached);
    clock.advance(Duration::from_secs(1));
    transport.push(not_modified());
    assert_eq!(
        client.get("contact").await.unwrap().source,
        Source::Revalidated
    );
}

#[tokio::test]
async fn an_aged_304_extends_the_copy_only_by_what_is_left() {
    let (client, transport, clock) = client(Mode::Test);
    transport.push(ok(GOLDEN, "\"a\""));
    client.get("contact").await.unwrap();
    clock.advance(Duration::from_secs(61));
    transport.push(aged(not_modified(), 40)); // max-age=60, 40 already spent: 20 left
    assert_eq!(
        client.get("contact").await.unwrap().source,
        Source::Revalidated
    );
    clock.advance(Duration::from_secs(19));
    assert_eq!(client.get("contact").await.unwrap().source, Source::Cached);
    clock.advance(Duration::from_secs(1));
    transport.push(aged(not_modified(), 70)); // past the lifetime: expired at once
    assert_eq!(
        client.get("contact").await.unwrap().source,
        Source::Revalidated
    );
    transport.push(not_modified());
    assert_eq!(
        client.get("contact").await.unwrap().source,
        Source::Revalidated
    );
    assert_eq!(transport.requests().len(), 4);
}

#[tokio::test]
async fn no_store_is_served_once_and_never_kept_or_revalidated_or_used_in_an_outage() {
    // Written alone or with no-cache, in either order: no-store wins.
    for directive in [
        "no-store",
        "no-cache, no-store",
        "no-store, no-cache",
        "max-age=60, no-store",
    ] {
        no_store_case(directive).await;
    }
}

async fn no_store_case(directive: &str) {
    let (client, transport, clock) = client(Mode::Test);
    transport.push(ok(GOLDEN, "\"a\""));
    client.get("contact").await.unwrap();
    clock.advance(Duration::from_secs(61));
    // The service now says no-store: this request gets the verified form...
    let changed = GOLDEN.replace("Send message", "Send it");
    transport.push(with_cache_control(ok(&changed, "\"b\""), directive));
    let once = client.get("contact").await.unwrap();
    assert_eq!(once.source, Source::Fetched);
    assert!(once.html.as_str().contains("Send it"));
    // ...and nothing is kept: the next request asks again, with no validator.
    transport.push(Err(TransportError::Timeout));
    assert_eq!(client.get("contact").await, Err(Unavailable::Down));
    let requests = transport.requests();
    assert_eq!(
        requests[1].1.as_deref(),
        Some("\"a\""),
        "the earlier copy was revalidated once"
    );
    assert_eq!(requests[2].1, None, "no validator from a no-store reply");
    // Not even the earlier copy comes back during the outage.
    clock.advance(RETRY_AFTER_FAILURE);
    transport.push(Err(TransportError::Other("refused".into())));
    assert_eq!(client.get("contact").await, Err(Unavailable::Down));
    assert_eq!(transport.requests()[3].1, None);
}

#[tokio::test]
async fn a_304_that_says_no_store_is_served_once_and_drops_the_copy() {
    let (client, transport, clock) = client(Mode::Test);
    transport.push(ok(GOLDEN, "\"a\""));
    client.get("contact").await.unwrap();
    clock.advance(Duration::from_secs(61));
    transport.push(with_cache_control(not_modified(), "no-store"));
    assert_eq!(
        client.get("contact").await.unwrap().source,
        Source::Revalidated
    );
    transport.push(Err(TransportError::Timeout));
    assert_eq!(client.get("contact").await, Err(Unavailable::Down));
    assert_eq!(transport.requests()[2].1, None);
}

#[tokio::test]
async fn no_cache_is_revalidated_every_time_and_never_reused_unvalidated() {
    let (client, transport, _) = client(Mode::Test);
    transport.push(with_cache_control(ok(GOLDEN, "\"a\""), "no-cache"));
    client.get("contact").await.unwrap();
    // Kept for revalidation: the next request carries the validator and a 304 serves the copy.
    transport.push(with_cache_control(not_modified(), "no-cache"));
    assert_eq!(
        client.get("contact").await.unwrap().source,
        Source::Revalidated
    );
    assert_eq!(transport.requests()[1].1.as_deref(), Some("\"a\""));
    // But in an outage it is not a stand-in: no unvalidated reuse.
    transport.push(Err(TransportError::Timeout));
    assert_eq!(client.get("contact").await, Err(Unavailable::Down));
    // Ordinary (max-age) copies keep their stale fallback: see the outage test above.
}
