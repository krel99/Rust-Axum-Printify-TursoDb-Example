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

// use turso::Builder;

// #[tokio::main]
// async fn main() -> turso::Result<()> {
//     // Open (or create) the database file. Use ":memory:" for a throwaway.
//     let db = Builder::new_local("test.db").build().await?;
//     let conn = db.connect()?;

//     // CREATE TABLE IF NOT EXISTS
//     conn.execute(
//         r#"CREATE TABLE IF NOT EXISTS pings (
//             id         INTEGER PRIMARY KEY AUTOINCREMENT,
//             created_at TEXT NOT NULL
//         )"#,
//         (),
//     )
//     .await?;

//     // Write one row: current time as ISO-8601 via SQLite's own datetime()
//     let inserted = conn
//         .execute(
//             "INSERT INTO pings (created_at) VALUES (datetime('now'))",
//             (),
//         )
//         .await?;
//     println!("Inserted {inserted} row(s)");

//     // SELECT * and print
//     let mut rows = conn.query("SELECT * FROM pings", ()).await?;
//     println!("--- pings ---");
//     while let Some(row) = rows.next().await? {
//         let id: i64 = row.get(0)?;
//         let created_at: String = row.get(1)?;
//         println!("id={id}  created_at={created_at}");
//     }

//     Ok(())
// }

// #[cfg(test)]
// mod tests {
//     use turso::Builder;

//     #[tokio::test]
//     async fn insert_and_read_back() -> turso::Result<()> {
//         // Fresh in-memory DB — no file, no leftover state, scoped to this test.
//         let db = Builder::new_local(":memory:").build().await?;
//         let conn = db.connect()?;

//         conn.execute(
//             r#"CREATE TABLE IF NOT EXISTS pings (
//                 id         INTEGER PRIMARY KEY AUTOINCREMENT,
//                 created_at TEXT NOT NULL
//             )"#,
//             (),
//         )
//         .await?;

//         let inserted = conn
//             .execute(
//                 "INSERT INTO pings (created_at) VALUES (?1)",
//                 ["2026-06-21 12:00:00"],
//             )
//             .await?;
//         assert_eq!(inserted, 1);

//         // Read it back and verify the value round-trips.
//         let mut rows = conn.query("SELECT id, created_at FROM pings", ()).await?;
//         let row = rows.next().await?.expect("expected one row");
//         let id: i64 = row.get(0)?;
//         let created_at: String = row.get(1)?;

//         assert_eq!(id, 1);
//         assert_eq!(created_at, "2026-06-21 12:00:00");

//         // Confirm there's exactly one row.
//         assert!(rows.next().await?.is_none(), "expected only one row");

//         Ok(())
//     }
// }
