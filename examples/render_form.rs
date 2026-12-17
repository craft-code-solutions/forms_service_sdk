//! Fetches a form from a service at `FORMS_BASE_URL` and prints how much verified markup came back.
//! `FORMS_BASE_URL=http://localhost:8080 FORM_TEST_ID=<uuid> cargo run --example render_form`
use craftcode_forms_sdk::{Config, FormsClient, Mode, PlacementConfig, Uuid};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let base = std::env::var("FORMS_BASE_URL")?;
    let test_id = Uuid::parse_str(&std::env::var("FORM_TEST_ID")?)?;
    let config = Config::new(
        &base,
        Mode::Test,
        vec![PlacementConfig {
            name: "contact".into(),
            prefix: "contact".into(),
            test_id,
            live_id: None,
        }],
    )?;
    let client = FormsClient::new(config)?;
    match client.get("contact").await {
        Ok(fragment) => println!(
            "{} bytes of verified markup ({:?})",
            fragment.html.as_str().len(),
            fragment.source
        ),
        Err(error) => println!("unavailable: {error}"),
    }
    Ok(())
}
