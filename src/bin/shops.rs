use std::env;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let token = env::var("PRINTIFY_TOKEN").unwrap_or_default();

    let client = reqwest::Client::new();

    let resp = client
        .get("https://api.printify.com/v1/shops.json")
        .bearer_auth(&token)
        .header("User-Agent", "save-stargate")
        .send()
        .await?;

    let status = resp.status();
    println!("HTTP {status}");

    let body: serde_json::Value = resp.json().await?;
    println!("{}", serde_json::to_string_pretty(&body)?);

    Ok(())
}
