// src/bin/import.rs
//
// Reads products from Printify and writes them into a local Turso DB.
// Three tables, design-first:
//   designs   — one row per Printify product (the "design" unit, 1:1 today;
//               becomes 1:design-with-many-products if you add multi-blueprint art)
//   variants  — one row per ENABLED variant (drives picker + order call)
//   ... mockups live as a JSON column on designs (read-together, never queried into)
//
// Run:  cargo run --bin import
// Needs: PRINTIFY_TOKEN in env/.env

use serde::Deserialize;
use std::env;
use turso::Builder;

const SHOP_ID: &str = "28007568"; // Merch Test (custom_integration)
const DB_PATH: &str = "test.db";

// ---------- Printify response shapes (only the fields we use) ----------

#[derive(Deserialize)]
struct ProductsPage {
    data: Vec<Product>,
    last_page: i64,
    current_page: i64,
}

#[derive(Deserialize)]
struct Product {
    id: String,
    title: String,
    description: String,
    tags: Vec<String>,
    blueprint_id: i64,
    print_provider_id: i64,
    options: Vec<OptionDef>,
    variants: Vec<Variant>,
    images: Vec<Image>,
}

#[derive(Deserialize)]
struct OptionDef {
    #[serde(rename = "type")]
    kind: String, // "color" | "size"
    values: Vec<OptionValue>,
}

#[derive(Deserialize)]
struct OptionValue {
    id: i64,
    title: String,
    #[serde(default)]
    colors: Vec<String>, // present only for color options; first entry is the hex
}

#[derive(Deserialize)]
struct Variant {
    id: i64,
    options: Vec<i64>, // [color_value_id, size_value_id]
    price: i64,
    cost: i64,
    sku: String,
    is_enabled: bool,
    is_default: bool,
}

#[derive(Deserialize)]
struct Image {
    src: String,
    position: String,
    is_default: bool,
    #[serde(default)]
    variant_ids: Vec<i64>,
}

// ---------- main ----------

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let token = env::var("PRINTIFY_TOKEN").expect("PRINTIFY_TOKEN not set");

    // 1. Open DB and create schema.
    let db = Builder::new_local(DB_PATH).build().await?;
    let mut conn = db.connect()?;
    create_schema(&conn).await?;

    // 2. Fetch all products from Printify (paginated).
    let client = reqwest::Client::new();
    let mut all_products: Vec<Product> = Vec::new();
    let mut page = 1;
    loop {
        let url = format!(
            "https://api.printify.com/v1/shops/{SHOP_ID}/products.json?page={page}&limit=50"
        );
        let resp = client
            .get(&url)
            .bearer_auth(&token)
            .header("User-Agent", "matta-clossa-import")
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            eprintln!("HTTP {status} on page {page}:\n{text}");
            return Ok(());
        }

        let parsed: ProductsPage = serde_json::from_str(&text)?;
        println!(
            "Fetched page {}/{} ({} products)",
            parsed.current_page,
            parsed.last_page,
            parsed.data.len()
        );
        let last = parsed.last_page;
        all_products.extend(parsed.data);
        if page >= last {
            break;
        }
        page += 1;
    }

    println!("Total products fetched: {}", all_products.len());

    // 3. Write everything inside a single transaction.
    let tx = conn.transaction().await?;
    let mut design_count = 0;
    let mut variant_count = 0;

    for p in &all_products {
        // --- resolve the color/size option dictionaries for this product ---
        // Map option-value-id -> (title, hex?) split by option kind.
        let mut color_map: std::collections::HashMap<i64, (String, Option<String>)> =
            std::collections::HashMap::new();
        let mut size_map: std::collections::HashMap<i64, String> = std::collections::HashMap::new();

        for opt in &p.options {
            match opt.kind.as_str() {
                "color" => {
                    for v in &opt.values {
                        let hex = v.colors.first().cloned();
                        color_map.insert(v.id, (v.title.clone(), hex));
                    }
                }
                "size" => {
                    for v in &opt.values {
                        size_map.insert(v.id, v.title.clone());
                    }
                }
                _ => {} // ignore any other option dimension for now
            }
        }

        // --- enabled variants only ---
        let enabled: Vec<&Variant> = p.variants.iter().filter(|v| v.is_enabled).collect();
        if enabled.is_empty() {
            eprintln!("  ! {} has no enabled variants, skipping", p.id);
            continue;
        }
        let price_from = enabled.iter().map(|v| v.price).min().unwrap_or(0);

        // --- hero image + mockups JSON ---
        let hero = p
            .images
            .iter()
            .find(|i| i.is_default)
            .map(|i| i.src.clone())
            .unwrap_or_default();

        // Pick a few representative mockups for the product page rather than all
        // ~180. Strategy: images of the DEFAULT variant, one per useful position.
        // (Printify emits dozens of "other" lifestyle shots per color; we keep the
        // structured angles only.)
        let default_variant_id = enabled
            .iter()
            .find(|v| v.is_default)
            .map(|v| v.id)
            .unwrap_or(enabled[0].id);
        const WANTED_POSITIONS: [&str; 4] = ["front", "back", "left_sleeve", "right_sleeve"];
        let mut seen_positions: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mockups: Vec<serde_json::Value> = p
            .images
            .iter()
            .filter(|i| !i.is_default) // hero already stored separately
            .filter(|i| i.variant_ids.contains(&default_variant_id))
            .filter(|i| WANTED_POSITIONS.contains(&i.position.as_str()))
            .filter(|i| seen_positions.insert(i.position.clone()))
            .map(|i| serde_json::json!({ "src": i.src, "position": i.position }))
            .collect();
        let mockups_json = serde_json::to_string(&mockups)?;
        let tags_json = serde_json::to_string(&p.tags)?;

        // --- upsert design ---
        tx.execute(
            r#"INSERT INTO designs
                (product_id, name, description, hero_image, mockups,
                 price_from, blueprint_id, print_provider_id, tags, units_sold, updated_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, datetime('now'))
               ON CONFLICT(product_id) DO UPDATE SET
                 name=excluded.name,
                 description=excluded.description,
                 hero_image=excluded.hero_image,
                 mockups=excluded.mockups,
                 price_from=excluded.price_from,
                 blueprint_id=excluded.blueprint_id,
                 print_provider_id=excluded.print_provider_id,
                 tags=excluded.tags,
                 updated_at=datetime('now')"#,
            turso::params![
                p.id.clone(),
                p.title.clone(),
                p.description.clone(),
                hero,
                mockups_json,
                price_from,
                p.blueprint_id,
                p.print_provider_id,
                tags_json,
            ],
        )
        .await?;
        design_count += 1;

        // Replace this design's variants wholesale (simplest correct refresh).
        tx.execute("DELETE FROM variants WHERE product_id = ?1", [p.id.clone()])
            .await?;

        for v in &enabled {
            // options = [color_id, size_id] but resolve by lookup, not by position,
            // so a future size-first blueprint won't silently swap them.
            let mut color_id = None;
            let mut size_id = None;
            for &oid in &v.options {
                if color_map.contains_key(&oid) {
                    color_id = Some(oid);
                } else if size_map.contains_key(&oid) {
                    size_id = Some(oid);
                }
            }

            let (color_title, color_hex) = color_id
                .and_then(|id| color_map.get(&id))
                .map(|(t, h)| (t.clone(), h.clone()))
                .unwrap_or_else(|| (String::new(), None));
            let size_title = size_id
                .and_then(|id| size_map.get(&id).cloned())
                .unwrap_or_default();

            tx.execute(
                r#"INSERT INTO variants
                    (variant_id, product_id, color_id, color_title, color_hex,
                     size_id, size_title, price, cost, sku, is_default)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"#,
                turso::params![
                    v.id,
                    p.id.clone(),
                    color_id.unwrap_or(0),
                    color_title,
                    color_hex.unwrap_or_default(),
                    size_id.unwrap_or(0),
                    size_title,
                    v.price,
                    v.cost,
                    v.sku.clone(),
                    v.is_default as i64,
                ],
            )
            .await?;
            variant_count += 1;
        }
    }

    tx.commit().await?;
    println!("Wrote {design_count} designs, {variant_count} variants to {DB_PATH}");

    Ok(())
}

async fn create_schema(conn: &turso::Connection) -> Result<(), Box<dyn std::error::Error>> {
    conn.execute(
        r#"CREATE TABLE IF NOT EXISTS designs (
            product_id        TEXT PRIMARY KEY,
            name              TEXT NOT NULL,
            description       TEXT,
            hero_image        TEXT,
            mockups           TEXT,            -- JSON array of {src, position}
            price_from        INTEGER,         -- cents, min over enabled variants
            blueprint_id      INTEGER,
            print_provider_id INTEGER,
            tags              TEXT,            -- JSON array
            units_sold        INTEGER DEFAULT 0,
            updated_at        TEXT
        )"#,
        (),
    )
    .await?;

    conn.execute(
        r#"CREATE TABLE IF NOT EXISTS variants (
                    variant_id   INTEGER NOT NULL,
                    product_id   TEXT NOT NULL,
                    color_id     INTEGER,
                    color_title  TEXT,
                    color_hex    TEXT,
                    size_id      INTEGER,
                    size_title   TEXT,
                    price        INTEGER,
                    cost         INTEGER,
                    sku          TEXT,
                    is_default   INTEGER,
                    PRIMARY KEY (product_id, variant_id),
                    FOREIGN KEY (product_id) REFERENCES designs(product_id)
                )"#,
        (),
    )
    .await?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_variants_product ON variants(product_id)",
        (),
    )
    .await?;

    Ok(())
}
