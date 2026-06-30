use std::env;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let token = env::var("PRINTIFY_TOKEN").unwrap_or_default();

    let client = reqwest::Client::new();

    let resp = client
        .get("https://api.printify.com/v1/shops/28007568/products.json")
        .bearer_auth(&token)
        .header("User-Agent", "save-stargate")
        .send()
        .await?;

    let status = resp.status();
    let text = resp.text().await?; // always succeeds, JSON or not
    println!("HTTP {status}");

    if !status.is_success() {
        println!("{text}"); // show the raw error body
        return Ok(());
    }

    let body: serde_json::Value = serde_json::from_str(&text)?;
    println!("{}", serde_json::to_string_pretty(&body)?);

    let body: serde_json::Value = serde_json::from_str(&text)?;
    let pretty = serde_json::to_string_pretty(&body)?;
    println!("{pretty}");

    std::fs::write("products.json", &pretty)?;
    println!("(saved to products.json)");

    Ok(())
}
