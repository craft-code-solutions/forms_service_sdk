//! The check a fragment passes before the host may put it in a page as trusted HTML. The
//! Forms service escapes everything it draws, so this is a second lock, not the first: it
//! refuses anything that is not one form posting to the one address expected.
use uuid::Uuid;

/// Why a reply is not accepted.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("the reply is not the expected form: {0}")]
pub struct Invalid(pub &'static str);

/// Tags a drawn form never holds. Anything that can run, load, restyle or re-base a page.
const FORBIDDEN_TAGS: [&str; 14] = [
    "script", "iframe", "frame", "object", "embed", "link", "style", "base", "meta", "svg", "math",
    "template", "noscript", "title",
];

/// Checks one reply and returns the markup as text.
///
/// # Errors
///
/// `Invalid` for the wrong type, bytes that are not UTF-8, a root other than one
/// `<craft-form>`, a form that does not post to `{base}/api/{id}`, a missing trap for the
/// prefix, a forbidden tag, an event handler, inline style or a script or data link.
pub fn verify(
    content_type: Option<&str>,
    body: &[u8],
    base: &str,
    id: Uuid,
    prefix: &str,
) -> Result<String, Invalid> {
    let content_type = content_type.unwrap_or_default().to_ascii_lowercase();
    let mut parts = content_type.split(';').map(str::trim);
    if parts.next() != Some("text/html") {
        return Err(Invalid("not text/html"));
    }
    for parameter in parts {
        if let Some(charset) = parameter.strip_prefix("charset=")
            && charset.trim_matches('"') != "utf-8"
        {
            return Err(Invalid("not UTF-8"));
        }
    }
    let html = std::str::from_utf8(body).map_err(|_| Invalid("not UTF-8"))?;
    let trimmed = html.trim();
    if !trimmed.starts_with("<craft-form")
        || !trimmed.ends_with("</craft-form>")
        || html.matches("<craft-form").count() != 1
        || html.matches("</craft-form>").count() != 1
    {
        return Err(Invalid("not one <craft-form>"));
    }
    let expected = format!("{base}/api/{id}");
    let mut forms = 0;
    let mut trap = false;
    let wanted_trap = format!("{prefix}_trap");
    for tag in tags(html)? {
        if FORBIDDEN_TAGS.contains(&tag.name.as_str()) {
            return Err(Invalid("a forbidden tag"));
        }
        if tag.name == "form" && !tag.closing {
            forms += 1;
            let action = tag.attribute("action");
            let method = tag.attribute("method").map(str::to_ascii_lowercase);
            if action != Some(expected.as_str()) || method.as_deref() != Some("post") {
                return Err(Invalid("the form does not post to the expected address"));
            }
        }
        if tag.attribute("id") == Some(wanted_trap.as_str()) {
            trap = true;
        }
        for (name, value) in &tag.attributes {
            let name = name.as_str();
            if name.starts_with("on") || matches!(name, "style" | "srcdoc" | "formaction") {
                return Err(Invalid("an event handler or inline style"));
            }
            if matches!(name, "href" | "src" | "xlink:href") {
                let value = value.trim_start().to_ascii_lowercase();
                if value.starts_with("javascript:")
                    || value.starts_with("data:")
                    || value.starts_with("vbscript:")
                {
                    return Err(Invalid("a script or data link"));
                }
            }
        }
    }
    if forms != 1 {
        return Err(Invalid("not exactly one <form>"));
    }
    if !trap {
        return Err(Invalid("not drawn for the placement's prefix"));
    }
    Ok(html.to_owned())
}

struct Tag {
    name: String,
    closing: bool,
    attributes: Vec<(String, String)>,
}

impl Tag {
    fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Every tag, by a plain scan: the service escapes `<` in text, so each `<` starts a tag.
/// Attribute values are taken as written (entities are not decoded), which is the safe
/// reading for the comparisons above: an entity-encoded address does not equal the expected.
fn tags(html: &str) -> Result<Vec<Tag>, Invalid> {
    let bytes = html.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let broken = Invalid("markup that cannot be read as tags");
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        i += 1;
        let closing = bytes.get(i) == Some(&b'/');
        if closing {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
            i += 1;
        }
        if i == start {
            return Err(broken); // `<!--`, `<!doctype`, `<?` and a bare `<`
        }
        let name = html[start..i].to_ascii_lowercase();
        let mut attributes = Vec::new();
        loop {
            while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
                i += 1;
            }
            match bytes.get(i) {
                None => return Err(broken),
                Some(b'>') => {
                    i += 1;
                    break;
                }
                _ => {}
            }
            let start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'=' | b'>' | b'/')
            {
                i += 1;
            }
            if i == start || html[start..i].contains('<') {
                return Err(broken);
            }
            let attr = html[start..i].to_ascii_lowercase();
            let mut value = "";
            if bytes.get(i) == Some(&b'=') {
                i += 1;
                if let Some(&quote @ (b'"' | b'\'')) = bytes.get(i) {
                    i += 1;
                    let start = i;
                    while i < bytes.len() && bytes[i] != quote {
                        i += 1;
                    }
                    if i >= bytes.len() {
                        return Err(broken);
                    }
                    value = &html[start..i];
                    i += 1;
                } else {
                    let start = i;
                    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                        i += 1;
                    }
                    value = &html[start..i];
                }
            }
            attributes.push((attr, value.to_owned()));
        }
        out.push(Tag {
            name,
            closing,
            attributes,
        });
    }
    Ok(out)
}
