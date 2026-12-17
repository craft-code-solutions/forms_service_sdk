use uuid::Uuid;

use super::validate::verify;

/// What the service really draws (a sample of the markup), for `contact` at id 0x1234.
pub const GOLDEN: &str = include_str!("../tests/fixtures/contact-form.html");
pub const BASE: &str = "https://forms.example.com";
pub const HTML: Option<&str> = Some("text/html; charset=utf-8");

fn id() -> Uuid {
    Uuid::from_u128(0x1234)
}

fn check(html: &str) -> Result<String, String> {
    verify(HTML, html.as_bytes(), BASE, id(), "contact").map_err(|e| e.0.to_owned())
}

#[test]
fn accepts_what_the_service_draws() {
    assert_eq!(check(GOLDEN).unwrap(), GOLDEN);
}

#[test]
fn refuses_the_wrong_type_charset_or_bytes() {
    let ok = |ct: Option<&str>, body: &[u8]| verify(ct, body, BASE, id(), "contact").is_ok();
    assert!(ok(Some("TEXT/HTML; Charset=UTF-8"), GOLDEN.as_bytes()));
    assert!(!ok(Some("application/json"), GOLDEN.as_bytes()));
    assert!(!ok(Some("text/html; charset=latin1"), GOLDEN.as_bytes()));
    assert!(!ok(None, GOLDEN.as_bytes()));
    assert!(!ok(HTML, &[0xff, 0xfe, 0x3c]));
    assert!(!ok(HTML, b""));
}

#[test]
fn refuses_a_form_that_posts_anywhere_else() {
    let action = "https://forms.example.com/api/00000000-0000-0000-0000-000000001234";
    for bad in [
        "https://evil.example/api/00000000-0000-0000-0000-000000001234",
        "https://forms.example.com/api/00000000-0000-0000-0000-000000001235",
        "http://forms.example.com/api/00000000-0000-0000-0000-000000001234",
        "https://forms.example.com:8443/api/00000000-0000-0000-0000-000000001234",
        "https://forms.example.com/api/00000000-0000-0000-0000-000000001234?x=1",
        "/api/00000000-0000-0000-0000-000000001234",
        "https://forms.example.com/api/00000000-0000-0000-0000-000000001234/",
        "https://forms.example.com&#47;api/00000000-0000-0000-0000-000000001234",
    ] {
        assert!(check(&GOLDEN.replace(action, bad)).is_err(), "{bad}");
    }
    // Another form's markup (its id and prefix) is not this placement's.
    assert!(
        verify(
            HTML,
            GOLDEN.as_bytes(),
            BASE,
            Uuid::from_u128(0x99),
            "contact"
        )
        .is_err(),
        "another id"
    );
    assert!(
        verify(HTML, GOLDEN.as_bytes(), BASE, id(), "other").is_err(),
        "another prefix"
    );
    assert!(
        verify(
            HTML,
            GOLDEN.as_bytes(),
            "https://forms.example.org",
            id(),
            "contact"
        )
        .is_err(),
        "another base"
    );
    assert!(check(&GOLDEN.replace("method=\"post\"", "method=\"get\"")).is_err());
}

#[test]
fn refuses_markup_that_could_run_or_restyle_a_page() {
    let hostile = [
        "<script>alert(1)</script>",
        "<SCRIPT src=x></SCRIPT>",
        "<iframe src=\"https://evil.example\"></iframe>",
        "<link rel=stylesheet href=\"https://evil.example/x.css\">",
        "<style>body{display:none}</style>",
        "<base href=\"https://evil.example/\">",
        "<meta http-equiv=refresh content=\"0;url=https://evil.example\">",
        "<svg onload=alert(1)></svg>",
        "<object data=x></object>",
        "<p onclick=\"alert(1)\">x</p>",
        "<p style=\"position:fixed\">x</p>",
        "<a href=\" JavaScript:alert(1)\">x</a>",
        "<a href=\"data:text/html,x\">x</a>",
        "<button formaction=\"https://evil.example\">x</button>",
        "<!-- a comment -->",
        "<form action=\"https://evil.example\" method=\"post\"></form>",
        "<p",
    ];
    for extra in hostile {
        let html = GOLDEN.replace("</craft-form>", &format!("{extra}</craft-form>"));
        assert!(check(&html).is_err(), "{extra}");
    }
}

#[test]
fn refuses_a_reply_that_is_not_exactly_one_craft_form() {
    assert!(check(&format!("<p>a page</p>{GOLDEN}")).is_err());
    assert!(check(&format!("{GOLDEN}<p>after</p>")).is_err());
    assert!(check(&format!("{GOLDEN}{GOLDEN}")).is_err());
    assert!(check("<!doctype html><html><body>Not found</body></html>").is_err());
    assert!(check(r#"{"error":"not_found"}"#).is_err());
    // No trap for the prefix, or none at all.
    assert!(check(&GOLDEN.replace("contact_trap", "contact_other")).is_err());
}

#[test]
fn text_that_looks_like_markup_is_escaped_by_the_service_and_so_passes() {
    // The renderer escapes `<` in labels; an escaped tag in text is not a tag.
    let html = GOLDEN.replace("Full Name", "&lt;script&gt;alert(1)&lt;/script&gt;");
    assert!(check(&html).is_ok());
}
