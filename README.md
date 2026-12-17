# craftcode-forms-sdk

A small Rust client for [Craft Code's forms service](https://forms.craftcode.solutions): a host's
server asks the service for a form's HTML, checks it, caches it, and puts it in the page it is
rendering. The crate knows no web framework (use it with axum, sorta-next, or anything else).

```toml
[dependencies]
craftcode-forms-sdk = "0.1"
```

The library is imported as `craftcode_forms_sdk`.

## Use

```rust
use craftcode_forms_sdk::{Config, FormsClient, Mode, PlacementConfig, Uuid};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let config = Config::new(
    "https://forms.example.com",           // the service's public address (https; http only for localhost)
    Mode::Production,                      // or Mode::Test: which of a form's two ids is used
    vec![PlacementConfig {
        name: "contact".into(),            // what your pages call it
        prefix: "contact".into(),          // prefix of the ids in the markup; unique per form on a page
        test_id: Uuid::parse_str("00000000-0000-0000-0000-000000000001")?,
        live_id: Some(Uuid::parse_str("00000000-0000-0000-0000-000000000002")?),
    }],
)?;
let client = FormsClient::new(config)?;           // build once, share it (it holds the cache)

match client.get("contact").await {
    Ok(fragment) => {
        // fragment.html is verified markup: put it in the page as trusted HTML.
        let _html: &str = fragment.html.as_str();
    }
    Err(_) => { /* show your own fallback, e.g. an email address */ }
}
# Ok(()) }
```

Also load the service's stylesheet and script once in the page's `<head>`
(`<base>/api/embed/form.css` and `<base>/api/embed/form.js`) and allow the service's origin in
your Content Security Policy (`script-src`, `style-src`, `connect-src`, `form-action`).
A runnable sketch is in `examples/render_form.rs`.

## What it does

- **Trusted configuration.** The address and the ids come from your server's settings, never a
  request. Test mode uses the test id; only `Mode::Production` uses the live id, and a missing
  live id is an error, not a fallback.
- **One bounded GET per refresh.** No redirects, cookies, forwarded headers or proxy; two seconds
  in all and 256 KiB at most.
- **Verified before use.** The reply must be a 200 `text/html` UTF-8 document with exactly one
  `<craft-form>` whose single `<form method="post">` posts to `<base>/api/<id>`, has this
  placement's trap field, and contains no script, iframe, link, style, base or meta tag, event
  handler, inline style, or `javascript:`/`data:` link. Anything else is "unavailable".
- **Cache.** In process, per placement: used without a request for the reply's `max-age` (at most
  60 seconds), then revalidated with its `ETag`, one request at a time. If the service cannot be
  reached, the last verified copy is used for up to 15 minutes. A 403, 404 or invalid reply drops
  the copy at once.
- The page that holds the fragment should itself be revalidated on every request
  (`Cache-Control: no-cache`) so it is never kept longer than the form inside it.

## Tests

`cargo test` runs offline against scripted replies and a local test server.

## License

MIT. See `LICENSE`.
