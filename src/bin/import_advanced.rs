// src/bin/import.rs
//
// Imports Printify products into a local Turso DB, grouping products into
// DESIGNS by a "#marker" prefix in the product title.
//
//   Title format in Printify:  "#spqr SPQR Shirt - Ancient Rome Tee"
//                                ^marker ^clean product name
//   Products sharing a marker  -> one design (e.g. same art on shirt + hoodie).
//   A product with no #marker  -> its own standalone design (keyed by product id).
//
// Tables:
//   designs   — one row per marker; representative name/hero/price for the group
//   products  — one row per Printify product; FK design_key; clean name + mockups
//   variants  — one row per ENABLED variant; PK (product_id, variant_id)
//
// Run:   cargo run --bin import_advanced
// Needs: PRINTIFY_TOKEN in env/.env

use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::env;
use turso::Builder;

const SHOP_ID: &str = "28007568"; // Merch Test (custom_integration)
const DB_PATH: &str = "matta.db";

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
    options: Vec<i64>, // [color_value_id, size_value_id] (resolved by lookup, not position)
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

// ---------- a product after we've processed it, ready to write ----------

struct ProcessedProduct<'a> {
    raw: &'a Product,
    design_key: String, // "#spqr" or "unassigned:<id>"
    clean_name: String, // title with the marker stripped
    hero: String,
    mockups_json: String,
    tags_json: String,
    price_from: i64,
    enabled: Vec<ProcessedVariant>,
}

struct ProcessedVariant {
    id: i64,
    color_id: i64,
    color_title: String,
    color_hex: String,
    size_id: i64,
    size_title: String,
    price: i64,
    cost: i64,
    sku: String,
    is_default: bool,
}

const WANTED_POSITIONS: [&str; 4] = ["front", "back", "left_sleeve", "right_sleeve"];

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    dotenvy::dotenv().ok();
    let token = env::var("PRINTIFY_TOKEN").expect("PRINTIFY_TOKEN not set");

    let db = Builder::new_local(DB_PATH).build().await?;
    let mut conn = db.connect()?;
    create_schema(&conn).await?;

    // ---- 1. fetch all products (paginated) ----
    let client = reqwest::Client::new();
    let mut all: Vec<Product> = Vec::new();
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
        all.extend(parsed.data);
        if page >= last {
            break;
        }
        page += 1;
    }
    println!("Total products fetched: {}", all.len());

    // ---- 2. process each product (resolve options, filter, extract marker) ----
    let mut processed: Vec<ProcessedProduct> = Vec::new();
    for p in &all {
        match process_product(p) {
            Some(pp) => processed.push(pp),
            None => eprintln!("  ! {} has no enabled variants, skipping", p.id),
        }
    }

    // ---- 3. group processed products by design_key (preserve first-seen order) ----
    let mut design_order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, pp) in processed.iter().enumerate() {
        groups
            .entry(pp.design_key.clone())
            .or_insert_with(|| {
                design_order.push(pp.design_key.clone());
                Vec::new()
            })
            .push(i);
    }

    // ---- 4. write everything in one transaction ----
    let tx = conn.transaction().await?;
    let mut design_count = 0;
    let mut product_count = 0;
    let mut variant_count = 0;

    for key in &design_order {
        let members = &groups[key];
        let first = &processed[members[0]];

        let design_name = &first.clean_name;
        let design_hero = &first.hero;
        let design_price_from = members
            .iter()
            .map(|&i| processed[i].price_from)
            .min()
            .unwrap_or(0);

        tx.execute(
            r#"INSERT INTO designs (design_key, name, hero_image, price_from, units_sold, updated_at)
               VALUES (?1, ?2, ?3, ?4, 0, datetime('now'))
               ON CONFLICT(design_key) DO UPDATE SET
                 name=excluded.name,
                 hero_image=excluded.hero_image,
                 price_from=excluded.price_from,
                 updated_at=datetime('now')"#,
            turso::params![
                key.clone(),
                design_name.clone(),
                design_hero.clone(),
                design_price_from,
            ],
        )
        .await?;
        design_count += 1;

        for &i in members {
            let pp = &processed[i];
            tx.execute(
                r#"INSERT INTO products
                    (product_id, design_key, name, description, hero_image, mockups,
                     price_from, blueprint_id, print_provider_id, tags, updated_at)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, datetime('now'))
                   ON CONFLICT(product_id) DO UPDATE SET
                     design_key=excluded.design_key,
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
                    pp.raw.id.clone(),
                    key.clone(),
                    pp.clean_name.clone(),
                    pp.raw.description.clone(),
                    pp.hero.clone(),
                    pp.mockups_json.clone(),
                    pp.price_from,
                    pp.raw.blueprint_id,
                    pp.raw.print_provider_id,
                    pp.tags_json.clone(),
                ],
            )
            .await?;
            product_count += 1;

            tx.execute(
                "DELETE FROM variants WHERE product_id = ?1",
                [pp.raw.id.clone()],
            )
            .await?;

            for v in &pp.enabled {
                tx.execute(
                    r#"INSERT INTO variants
                        (variant_id, product_id, color_id, color_title, color_hex,
                         size_id, size_title, price, cost, sku, is_default)
                       VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)"#,
                    turso::params![
                        v.id,
                        pp.raw.id.clone(),
                        v.color_id,
                        v.color_title.clone(),
                        v.color_hex.clone(),
                        v.size_id,
                        v.size_title.clone(),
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
    }

    tx.commit().await?;
    println!(
        "Wrote {design_count} designs, {product_count} products, {variant_count} variants to {DB_PATH}"
    );

    Ok(())
}

/// Resolve options, filter to enabled variants, extract the #marker from the title.
/// Returns None if the product has no enabled variants.
fn process_product(p: &Product) -> Option<ProcessedProduct<'_>> {
    let mut color_map: HashMap<i64, (String, Option<String>)> = HashMap::new();
    let mut size_map: HashMap<i64, String> = HashMap::new();
    for opt in &p.options {
        match opt.kind.as_str() {
            "color" => {
                for v in &opt.values {
                    color_map.insert(v.id, (v.title.clone(), v.colors.first().cloned()));
                }
            }
            "size" => {
                for v in &opt.values {
                    size_map.insert(v.id, v.title.clone());
                }
            }
            _ => {}
        }
    }

    let enabled_raw: Vec<&Variant> = p.variants.iter().filter(|v| v.is_enabled).collect();
    if enabled_raw.is_empty() {
        return None;
    }
    let price_from = enabled_raw.iter().map(|v| v.price).min().unwrap_or(0);

    let enabled: Vec<ProcessedVariant> = enabled_raw
        .iter()
        .map(|v| {
            let mut color_id = 0;
            let mut size_id = 0;
            for &oid in &v.options {
                if color_map.contains_key(&oid) {
                    color_id = oid;
                } else if size_map.contains_key(&oid) {
                    size_id = oid;
                }
            }
            let (color_title, color_hex) = color_map
                .get(&color_id)
                .map(|(t, h)| (t.clone(), h.clone().unwrap_or_default()))
                .unwrap_or_default();
            let size_title = size_map.get(&size_id).cloned().unwrap_or_default();
            ProcessedVariant {
                id: v.id,
                color_id,
                color_title,
                color_hex,
                size_id,
                size_title,
                price: v.price,
                cost: v.cost,
                sku: v.sku.clone(),
                is_default: v.is_default,
            }
        })
        .collect();

    let hero = p
        .images
        .iter()
        .find(|i| i.is_default)
        .map(|i| i.src.clone())
        .unwrap_or_default();

    let default_variant_id = enabled
        .iter()
        .find(|v| v.is_default)
        .map(|v| v.id)
        .unwrap_or(enabled[0].id);
    let mut seen: HashSet<String> = HashSet::new();
    let mockups: Vec<serde_json::Value> = p
        .images
        .iter()
        .filter(|i| !i.is_default)
        .filter(|i| i.variant_ids.contains(&default_variant_id))
        .filter(|i| WANTED_POSITIONS.contains(&i.position.as_str()))
        .filter(|i| seen.insert(i.position.clone()))
        .map(|i| serde_json::json!({ "src": i.src, "position": i.position }))
        .collect();

    let (design_key, clean_name) = extract_marker(&p.title, &p.id);

    Some(ProcessedProduct {
        raw: p,
        design_key,
        clean_name,
        hero,
        mockups_json: serde_json::to_string(&mockups).unwrap_or_else(|_| "[]".into()),
        tags_json: serde_json::to_string(&p.tags).unwrap_or_else(|_| "[]".into()),
        price_from,
        enabled,
    })
}

/// Title "#spqr SPQR Shirt..." -> ("#spqr", "SPQR Shirt...").
/// No leading #marker -> ("unassigned:<product_id>", original title).
fn extract_marker(title: &str, product_id: &str) -> (String, String) {
    let trimmed = title.trim_start();
    if trimmed.starts_with('#') {
        match trimmed.split_once(char::is_whitespace) {
            Some((marker, rest)) => (marker.to_string(), rest.trim_start().to_string()),
            None => (trimmed.to_string(), trimmed.to_string()),
        }
    } else {
        (format!("unassigned:{product_id}"), title.to_string())
    }
}

async fn create_schema(conn: &turso::Connection) -> Result<(), Box<dyn std::error::Error>> {
    conn.execute(
        r#"CREATE TABLE IF NOT EXISTS designs (
            design_key  TEXT PRIMARY KEY,
            name        TEXT NOT NULL,
            hero_image  TEXT,
            price_from  INTEGER,
            units_sold  INTEGER DEFAULT 0,
            updated_at  TEXT
        )"#,
        (),
    )
    .await?;

    conn.execute(
        r#"CREATE TABLE IF NOT EXISTS products (
            product_id        TEXT PRIMARY KEY,
            design_key        TEXT NOT NULL,
            name              TEXT NOT NULL,
            description       TEXT,
            hero_image        TEXT,
            mockups           TEXT,
            price_from        INTEGER,
            blueprint_id      INTEGER,
            print_provider_id INTEGER,
            tags              TEXT,
            updated_at        TEXT,
            FOREIGN KEY (design_key) REFERENCES designs(design_key)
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
            FOREIGN KEY (product_id) REFERENCES products(product_id)
        )"#,
        (),
    )
    .await?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_products_design ON products(design_key)",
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
