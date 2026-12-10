// Rust sqlparser-rs benchmark for SQLite parsing.
// Comparison baseline for Gale-generated SQLite parser.
//
// Reports parsing throughput (MB/s). The iteration count auto-calibrates so
// the timed loop runs for about a second.

use sqlparser::dialect::SQLiteDialect;
use sqlparser::parser::Parser;

#[path = "../harness.rs"]
mod harness;
use harness::bench;

fn main() {
    let sql = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/queries.sql"))
        .expect("Failed to read queries.sql");
    let size = sql.len();
    let dialect = SQLiteDialect {};

    println!("sqlite-parse (sqlparser-rs): {size} bytes");

    let stmt_count = bench("sqlite-parse", "", size as f64, "B", || {
        Parser::parse_sql(&dialect, &sql)
            .expect("Parse error")
            .len()
    });

    println!("Parsed {stmt_count} statements per iteration");
}
