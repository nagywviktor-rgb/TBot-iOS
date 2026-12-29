use super::db::{execute, query_rows, Db};
use crate::log::log;
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::Ordering;

const TABLES: &str = r#"
CREATE TABLE IF NOT EXISTS torrents (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  clean_title TEXT,
  info_hash TEXT UNIQUE,
  magnet_link TEXT NOT NULL,
  size_bytes INTEGER,
  size_text TEXT,
  seeders INTEGER DEFAULT 0,
  leechers INTEGER DEFAULT 0,
  category TEXT,
  source TEXT,
  published_date DATETIME,
  bitrate_kbps INTEGER,
  date_added DATETIME DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE IF NOT EXISTS torrent_alt_magnets (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  torrent_id INTEGER NOT NULL REFERENCES torrents(id) ON DELETE CASCADE,
  magnet_link TEXT NOT NULL,
  info_hash TEXT,
  source TEXT,
  added_at DATETIME DEFAULT CURRENT_TIMESTAMP,
  UNIQUE(torrent_id, info_hash)
);
CREATE TABLE IF NOT EXISTS mini4k_subjects (
  subject_url TEXT PRIMARY KEY,
  subject_key TEXT NOT NULL,
  subject_title TEXT NOT NULL,
  subject_type TEXT,
  release_year INTEGER,
  created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
  updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE IF NOT EXISTS mini4k_subject_torrents (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  subject_url TEXT NOT NULL,
  torrent_id INTEGER,
  info_hash TEXT,
  magnet_link TEXT,
  torrent_path TEXT,
  title TEXT NOT NULL,
  title_key TEXT NOT NULL,
  created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
  updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
  UNIQUE(subject_url, title_key)
);
CREATE VIRTUAL TABLE IF NOT EXISTS torrents_fts USING fts5(
  title,
  content='torrents',
  content_rowid='id'
);
CREATE TABLE IF NOT EXISTS crawler_status (
  source TEXT PRIMARY KEY,
  status TEXT,
  last_run DATETIME,
  last_message TEXT,
  items_collected INTEGER DEFAULT 0
);
CREATE TABLE IF NOT EXISTS settings (
  key TEXT PRIMARY KEY,
  value TEXT
);
CREATE TABLE IF NOT EXISTS smart_stack_feedback (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  query TEXT NOT NULL,
  query_norm TEXT NOT NULL,
  feedback_group TEXT NOT NULL DEFAULT 'primary',
  stack_key TEXT,
  title_key TEXT NOT NULL,
  torrent_id INTEGER,
  info_hash TEXT,
  title TEXT NOT NULL,
  clean_title TEXT,
  proposed_stack_key TEXT,
  decision TEXT NOT NULL CHECK(decision IN ('include', 'discard')),
  created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
  updated_at DATETIME DEFAULT CURRENT_TIMESTAMP,
  UNIQUE(query_norm, feedback_group, title_key)
);
"#;

const LATER_COLUMNS: &[(&str, &str)] = &[
    ("bitrate_kbps", "INTEGER"),
    ("release_year", "INTEGER"),
    ("alist_path", "TEXT"),
    ("clean_title", "TEXT"),
    ("resource_meta", "TEXT"),
    ("title_aliases", "TEXT NOT NULL DEFAULT '[]'"),
];

const INDEXES: &[(&str, &str)] = &[
    ("idx_torrents_title", "torrents(title)"),
    ("idx_torrents_category", "torrents(category)"),
    ("idx_torrents_source", "torrents(source)"),
    ("idx_torrents_seeders", "torrents(seeders)"),
    ("idx_torrents_published", "torrents(published_date)"),
    ("idx_torrents_size", "torrents(size_bytes)"),
    ("idx_torrents_clean_title", "torrents(clean_title)"),
    ("idx_torrents_year", "torrents(release_year)"),
    ("idx_torrents_alist_path", "torrents(alist_path)"),
    ("idx_torrents_magnet_link", "torrents(magnet_link)"),
    (
        "idx_alt_magnets_torrent_id",
        "torrent_alt_magnets(torrent_id)",
    ),
    (
        "idx_alt_magnets_info_hash",
        "torrent_alt_magnets(info_hash)",
    ),
    ("idx_mini4k_subjects_key", "mini4k_subjects(subject_key)"),
    (
        "idx_mini4k_subjects_title",
        "mini4k_subjects(subject_title)",
    ),
    (
        "idx_mini4k_subject_torrents_subject",
        "mini4k_subject_torrents(subject_url)",
    ),
    (
        "idx_mini4k_subject_torrents_hash",
        "mini4k_subject_torrents(info_hash)",
    ),
    (
        "idx_mini4k_subject_torrents_path",
        "mini4k_subject_torrents(torrent_path)",
    ),
    (
        "idx_mini4k_subject_torrents_key",
        "mini4k_subject_torrents(title_key)",
    ),
    (
        "idx_mini4k_subject_torrents_torrent",
        "mini4k_subject_torrents(torrent_id)",
    ),
    (
        "idx_smart_stack_feedback_query",
        "smart_stack_feedback(query_norm)",
    ),
    (
        "idx_smart_stack_feedback_hash",
        "smart_stack_feedback(info_hash)",
    ),
    (
        "idx_smart_stack_feedback_decision",
        "smart_stack_feedback(decision)",
    ),
    (
        "idx_smart_stack_feedback_torrent",
        "smart_stack_feedback(torrent_id)",
    ),
];

const REQUIRED_TABLES: &[&str] = &[
    "torrents",
    "torrent_alt_magnets",
    "mini4k_subjects",
    "mini4k_subject_torrents",
    "torrents_fts",
    "crawler_status",
    "settings",
    "smart_stack_feedback",
];

pub fn cjk_segment_sql(expr: &str) -> String {
    let u = format!("unicode(substr({expr}, cjk_i, 1))");
    let segmented = format!(
        "COALESCE((
    WITH RECURSIVE cjk_seg(cjk_i) AS (
      SELECT 1 WHERE length({expr}) > 0
      UNION ALL SELECT cjk_i + 1 FROM cjk_seg WHERE cjk_i < length({expr})
    )
    SELECT group_concat(
      CASE WHEN {u} BETWEEN 13312 AND 19903
             OR {u} BETWEEN 19968 AND 40959
             OR {u} BETWEEN 63744 AND 64255
             OR {u} BETWEEN 12352 AND 12543
             OR {u} BETWEEN 44032 AND 55215
           THEN ' ' || substr({expr}, cjk_i, 1) || ' '
           ELSE substr({expr}, cjk_i, 1) END, '' ORDER BY cjk_i)
    FROM cjk_seg
  ), '')"
    );

    format!(
        "CASE WHEN CAST({expr} AS TEXT) GLOB '*[㐀-䶿一-鿿豈-﫿぀-ヿ가-힯]*'
         OR instr(CAST({expr} AS TEXT), char(0)) > 0
         THEN {segmented} ELSE COALESCE(CAST({expr} AS TEXT), '') END"
    )
}

const CJK_FTS_DDL: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS torrents_cjk_fts USING fts5(
      title,
      content='',
      columnsize=1,
      contentless_delete=1
    )";

fn update_trigger_sql(cjk: bool) -> String {
    let extra = if cjk {
        format!(
            "DELETE FROM torrents_cjk_fts WHERE rowid = old.id;
      INSERT INTO torrents_cjk_fts(rowid, title) VALUES (new.id, {});",
            cjk_segment_sql("new.title")
        )
    } else {
        String::new()
    };
    format!(
        "CREATE TRIGGER torrents_au
    AFTER UPDATE OF title, id ON torrents
    WHEN old.title IS NOT new.title OR old.id IS NOT new.id BEGIN
      INSERT INTO torrents_fts(torrents_fts, rowid, title) VALUES('delete', old.id, old.title);
      INSERT INTO torrents_fts(rowid, title) VALUES (new.id, new.title);
      {extra}
    END"
    )
}

fn triggers(cjk: bool) -> Vec<(&'static str, String)> {
    let seg = cjk_segment_sql("new.title");
    let (insert, delete) = if cjk {
        (
            format!(
                "CREATE TRIGGER torrents_ai AFTER INSERT ON torrents BEGIN
      INSERT INTO torrents_fts(rowid, title) VALUES (new.id, new.title);
      INSERT INTO torrents_cjk_fts(rowid, title) VALUES (new.id, {seg});
    END"
            ),
            "CREATE TRIGGER torrents_ad AFTER DELETE ON torrents BEGIN
      INSERT INTO torrents_fts(torrents_fts, rowid, title) VALUES('delete', old.id, old.title);
      DELETE FROM torrents_cjk_fts WHERE rowid = old.id;
    END"
            .to_string(),
        )
    } else {
        (
            "CREATE TRIGGER torrents_ai AFTER INSERT ON torrents BEGIN
      INSERT INTO torrents_fts(rowid, title) VALUES (new.id, new.title);
    END"
            .to_string(),
            "CREATE TRIGGER torrents_ad AFTER DELETE ON torrents BEGIN
      INSERT INTO torrents_fts(torrents_fts, rowid, title) VALUES('delete', old.id, old.title);
    END"
            .to_string(),
        )
    };
    vec![
        ("torrents_ai", insert),
        ("torrents_ad", delete),
        ("torrents_au", update_trigger_sql(cjk)),
    ]
}

fn fill_cjk_index(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(&format!(
        "INSERT INTO torrents_cjk_fts(rowid, title) SELECT id, {} FROM torrents",
        cjk_segment_sql("title")
    ))
}

fn install_triggers(connection: &Connection, wanted: &[(&str, String)]) -> rusqlite::Result<()> {
    for (name, sql) in wanted {
        connection.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}; {sql};"))?;
    }
    Ok(())
}

fn normalize_sql(sql: &str) -> String {
    sql.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(';')
        .trim()
        .to_lowercase()
}

fn setting(connection: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    let rows = query_rows(
        connection,
        "SELECT value FROM settings WHERE key = ?",
        &[json!(key)],
    )?;
    Ok(rows
        .into_iter()
        .next()
        .and_then(|r| r.get("value").and_then(Value::as_str).map(str::to_string)))
}

pub fn prepare(connection: &Connection, db: &Db) -> rusqlite::Result<()> {
    let started = std::time::Instant::now();

    let objects = query_rows(connection, "SELECT type, name, sql FROM sqlite_master", &[])?;
    let names: HashSet<String> = objects
        .iter()
        .filter_map(|o| o.get("name")?.as_str().map(str::to_string))
        .collect();
    let trigger_sql = |name: &str| {
        objects
            .iter()
            .find(|o| {
                o.get("type").and_then(Value::as_str) == Some("trigger")
                    && o.get("name").and_then(Value::as_str) == Some(name)
            })
            .and_then(|o| o.get("sql").and_then(Value::as_str).map(normalize_sql))
    };
    let columns: HashSet<String> = if names.contains("torrents") {
        query_rows(connection, "PRAGMA table_info(torrents)", &[])?
            .into_iter()
            .filter_map(|c| c.get("name")?.as_str().map(str::to_string))
            .collect()
    } else {
        HashSet::new()
    };

    let mut ddl = Vec::<String>::new();
    if REQUIRED_TABLES.iter().any(|t| !names.contains(*t)) {
        ddl.push(TABLES.to_string());
    }
    for (column, declaration) in LATER_COLUMNS {
        let missing = if names.contains("torrents") {
            !columns.contains(*column)
        } else {
            !["bitrate_kbps", "clean_title"].contains(column)
        };
        if missing {
            ddl.push(format!(
                "ALTER TABLE torrents ADD COLUMN {column} {declaration}"
            ));
        }
    }
    for (name, target) in INDEXES {
        if !names.contains(*name) {
            ddl.push(format!("CREATE INDEX IF NOT EXISTS {name} ON {target}"));
        }
    }
    if !ddl.is_empty() {
        let transaction =
            rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
        for statement in &ddl {
            transaction.execute_batch(statement)?;
        }
        if !names.contains("torrents_fts") {
            transaction.execute(
                "DELETE FROM settings WHERE key = 'fts_index_verified_v2'",
                [],
            )?;
            transaction.execute(
                "INSERT INTO torrents_fts(torrents_fts) VALUES('rebuild')",
                [],
            )?;
            transaction.execute(
                "INSERT INTO torrents_fts(torrents_fts,rank) VALUES('integrity-check',1)",
                [],
            )?;
        }
        transaction.commit()?;
    }

    let cjk_marker = setting(connection, "cjk_fts_built")?;
    let empty_library =
        query_rows(connection, "SELECT 1 AS one FROM torrents LIMIT 1", &[])?.is_empty();
    let cjk = cjk_marker.is_some() || empty_library;
    let wanted = triggers(cjk);
    let stale = cjk && (cjk_marker.is_none() || !names.contains("torrents_cjk_fts"))
        || wanted
            .iter()
            .any(|(name, sql)| trigger_sql(name).as_deref() != Some(&normalize_sql(sql)));
    if stale {
        let transaction =
            rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
        if cjk {
            transaction.execute_batch(CJK_FTS_DDL)?;
            if !names.contains("torrents_cjk_fts") {
                fill_cjk_index(&transaction)?;
            }
        }
        install_triggers(&transaction, &wanted)?;
        if cjk && cjk_marker.is_none() {
            execute(
                &transaction,
                "INSERT INTO settings (key, value) VALUES ('cjk_fts_built', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                &[json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true))],
            )?;
        }
        transaction.commit()?;
    }
    db.cjk_fts_ready.store(cjk, Ordering::SeqCst);
    if cjk {
        log("[Database] CJK substring index active.");
    }

    if setting(connection, "migration_tv_fix_done")?.is_none() {
        let transaction =
            rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
        let mut patterns: Vec<String> = (1..=20).map(|n| format!("%S{n:02}%")).collect();
        patterns.extend(["%season%", "%episodes%", "%episode%"].map(String::from));
        for pattern in patterns {
            execute(&transaction, "UPDATE torrents SET category = 'TV Shows' WHERE category = 'Movies' AND title LIKE ?", &[json!(pattern)])?;
        }
        execute(
            &transaction,
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('migration_tv_fix_done', '1')",
            &[],
        )?;
        transaction.commit()?;
    }

    retire_sources(connection)?;
    if columns.contains("release_company") {
        retire_label_indexes(connection)?;
    }
    log(format!(
        "[Database] Schema checked in {}ms ({} DDL statement group(s)).",
        started.elapsed().as_millis(),
        ddl.len() + stale as usize
    ));
    Ok(())
}

const LABELS: [&str; 3] = ["country", "genre", "release_company"];
const LABEL_INDEXES: [&str; 3] = [
    "idx_torrents_country",
    "idx_torrents_genre",
    "idx_torrents_company",
];
const LABELS_KEY: &str = "migration_labels_retired_20261011";

fn retire_label_indexes(connection: &Connection) -> rusqlite::Result<()> {
    if setting(connection, LABELS_KEY)?.is_some() {
        return Ok(());
    }
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    let filled = crate::engine::search::library::fill_unclassified_years(&transaction)?;
    if filled > 0 {
        log(format!(
            "[Migration] Filled release years for {filled} unclassified rows."
        ));
    }
    for index in LABEL_INDEXES {
        transaction.execute_batch(&format!("DROP INDEX IF EXISTS {index}"))?;
    }
    execute(
        &transaction,
        "INSERT INTO settings (key, value) VALUES (?, '1')",
        &[json!(LABELS_KEY)],
    )?;
    transaction.commit()
}

fn drop_label_columns(connection: &mut Connection) -> rusqlite::Result<()> {
    let present: Vec<String> = query_rows(connection, "PRAGMA table_info(torrents)", &[])?
        .into_iter()
        .filter_map(|c| c.get("name")?.as_str().map(str::to_string))
        .filter(|name| LABELS.contains(&name.as_str()))
        .collect();
    if present.is_empty() || setting(connection, LABELS_KEY)?.is_none() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    log("[Migration] Removing the unused country, genre and studio columns (one time)...");
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for column in &present {
        transaction.execute_batch(&format!("ALTER TABLE torrents DROP COLUMN {column}"))?;
    }
    transaction.execute("DELETE FROM settings WHERE key = ?", [LABELS_KEY])?;
    transaction.commit()?;
    log(format!(
        "[Migration] Removed them in {}ms.",
        started.elapsed().as_millis()
    ));
    Ok(())
}

const RETIRED: &[&str] = &[
    "torlock",
    "pomo",
    "eztv",
    "yts",
    "mukaku",
    "the pirate bay",
    "bitsearch web",
    "不太灵（filmparser.xyz)",
    "filmparser",
];
const RETIRE_KEY: &str = "migration_retired_sources_ios_1_1_5";

fn surviving(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !RETIRED.contains(&s.to_lowercase().as_str()))
        .map(str::to_string)
        .collect()
}

fn promote_alternate(c: &Connection, id: i64) -> rusqlite::Result<bool> {
    use rusqlite::OptionalExtension;
    let alt: Option<i64> = c
        .query_row(
            "SELECT a.id FROM torrent_alt_magnets a WHERE a.torrent_id=?1
         AND trim(a.source) <> '' AND NOT EXISTS (
            SELECT 1 FROM torrents t WHERE t.info_hash=a.info_hash AND t.id<>?1
         ) ORDER BY a.id LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(alt) = alt else { return Ok(false) };
    c.execute(
        "UPDATE torrents SET (magnet_link, info_hash, source) =
        (SELECT magnet_link, info_hash, source FROM torrent_alt_magnets WHERE id=?1)
        WHERE id=?2",
        [alt, id],
    )?;
    c.execute("DELETE FROM torrent_alt_magnets WHERE id=?1", [alt])?;
    Ok(true)
}

fn retire_sources(connection: &Connection) -> rusqlite::Result<()> {
    if setting(connection, RETIRE_KEY)?.is_some() {
        return Ok(());
    }
    log("[Migration] Updating retired-source cache entries before startup (one time)...");
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    let placeholders = |n: usize| vec!["?"; n].join(",");

    let retired_like = RETIRED
        .iter()
        .map(|name| format!("lower(source) LIKE '%{name}%'"))
        .collect::<Vec<_>>()
        .join(" OR ");
    for table in ["torrent_alt_magnets", "torrents"] {
        let mut after = 0i64;
        loop {
            let rows = query_rows(
                &transaction,
                &format!(
                    "SELECT id, source, magnet_link FROM {table}
          WHERE id > ? AND ({retired_like}
          OR magnet_link LIKE 'pending:mukaku:%'
          OR magnet_link LIKE 'pending:pomo:%') ORDER BY id LIMIT 500"
                ),
                &[json!(after)],
            )?;
            if rows.is_empty() {
                break;
            }
            let mut deletions = Vec::new();
            let mut updates: Vec<(String, Vec<i64>)> = Vec::new();
            for row in &rows {
                let id = row.get("id").and_then(Value::as_i64).unwrap_or(0);
                after = id;
                let source = row.get("source").and_then(Value::as_str).unwrap_or("");
                let keep = surviving(source);
                if keep.is_empty() {
                    // Alternates have already been cleaned in the first pass.
                    if table == "torrents" && promote_alternate(&transaction, id)? {
                        continue;
                    }
                    deletions.push(id);
                } else if keep.join(",") != source {
                    let joined = keep.join(",");
                    match updates.iter_mut().find(|(s, _)| *s == joined) {
                        Some((_, ids)) => ids.push(id),
                        None => updates.push((joined, vec![id])),
                    }
                }
            }
            if !deletions.is_empty() {
                let ids: Vec<Value> = deletions.iter().map(|id| json!(id)).collect();
                if table == "torrents" {
                    execute(
                        &transaction,
                        &format!(
                            "DELETE FROM torrent_alt_magnets WHERE torrent_id IN ({})",
                            placeholders(ids.len())
                        ),
                        &ids,
                    )?;
                }
                execute(
                    &transaction,
                    &format!(
                        "DELETE FROM {table} WHERE id IN ({})",
                        placeholders(ids.len())
                    ),
                    &ids,
                )?;
            }
            for (source, ids) in updates {
                let mut params = vec![json!(source)];
                params.extend(ids.iter().map(|id| json!(id)));
                execute(
                    &transaction,
                    &format!(
                        "UPDATE {table} SET source = ? WHERE id IN ({})",
                        placeholders(ids.len())
                    ),
                    &params,
                )?;
            }
        }
    }
    let retired: Vec<Value> = RETIRED.iter().map(|s| json!(s)).collect();
    execute(
        &transaction,
        &format!(
            "DELETE FROM crawler_status WHERE lower(source) IN ({})",
            placeholders(retired.len())
        ),
        &retired,
    )?;
    if let Some(raw) = setting(&transaction, "live_source_toggles")? {
        if let Ok(Value::Object(mut toggles)) = serde_json::from_str::<Value>(&raw) {
            toggles.retain(|key, _| !RETIRED.contains(&key.to_lowercase().as_str()));
            execute(
                &transaction,
                "UPDATE settings SET value = ? WHERE key = ?",
                &[
                    json!(Value::Object(toggles).to_string()),
                    json!("live_source_toggles"),
                ],
            )?;
        }
    }
    execute(
        &transaction,
        "INSERT INTO settings (key, value) VALUES (?, ?)",
        &[json!(RETIRE_KEY), json!("1")],
    )?;
    transaction.commit()
}

fn backfill_cjk_index(connection: &mut Connection, db: &Db) -> rusqlite::Result<()> {
    if db.cjk_fts_ready.load(Ordering::SeqCst) {
        return Ok(());
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute_batch(CJK_FTS_DDL)?;
    transaction.execute("DELETE FROM torrents_cjk_fts", [])?;
    fill_cjk_index(&transaction)?;
    install_triggers(&transaction, &triggers(true))?;
    transaction.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('cjk_fts_built', ?)",
        [chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)],
    )?;
    transaction.commit()?;
    db.cjk_fts_ready.store(true, Ordering::SeqCst);
    log("[Migration] CJK substring index activated.");
    Ok(())
}

pub fn background(connection: &mut Connection, db: &Db) -> rusqlite::Result<()> {
    if let Err(error) = backfill_cjk_index(connection, db) {
        log(format!("[CJK Migration Error] {error}"));
    }

    if let Err(error) = drop_label_columns(connection) {
        log(format!("[Migration Error] {error}"));
    }
    if std::env::var("FORCE_FTS_CHECK").as_deref() != Ok("1")
        && setting(connection, "fts_index_verified_v2")?.is_some()
    {
        return Ok(());
    }
    log("[Migration] Verifying FTS5 against library content...");
    let force = std::env::var("FORCE_FTS_CHECK").as_deref() == Ok("1");

    connection.execute(
        "DELETE FROM settings WHERE key = 'fts_index_verified_v2'",
        [],
    )?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut rebuild = force;
    if !rebuild {
        if let Err(error) = transaction.execute(
            "INSERT INTO torrents_fts(torrents_fts, rank) VALUES('integrity-check', 1)",
            [],
        ) {
            if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseCorrupt) {
                rebuild = true;
            } else {
                return Err(error);
            }
        }
    }
    if rebuild {
        transaction.execute(
            "INSERT INTO torrents_fts(torrents_fts) VALUES('rebuild')",
            [],
        )?;
        transaction.execute(
            "INSERT INTO torrents_fts(torrents_fts, rank) VALUES('integrity-check', 1)",
            [],
        )?;
    }
    transaction.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('fts_index_verified_v2', ?)",
        [chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)],
    )?;
    transaction.commit()?;
    log("[Migration] FTS5 index verified successfully.");
    Ok(())
}

#[cfg(test)]
mod retirement_tests {
    use super::*;
    #[test]
    fn remove_retired_only_results_and_keep_other_providers() -> rusqlite::Result<()> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(TABLES)?;
        c.execute_batch(
            r#"
        INSERT INTO settings(key,value) VALUES
         ('migration_retired_sources_20260920_bitsearch_web','1'),
         ('live_source_toggles','{"filmparser":true,"SeedHub":false}');
        INSERT INTO crawler_status(source) VALUES ('不太灵（filmparser.xyz)'),('SeedHub');
        INSERT INTO torrents(id,title,source,magnet_link) VALUES
         (1,'obsolete','不太灵（filmparser.xyz)','one'),
         (2,'shared','SeedHub,不太灵（filmparser.xyz)','two'),
         (3,'alternate','filmparser','three');
        INSERT INTO torrent_alt_magnets(torrent_id,source,magnet_link,info_hash) VALUES
         (3,'filmparser','bad','old'),(3,'Torrentela','good','new');
        "#,
        )?;
        retire_sources(&c)?;
        retire_sources(&c)?;
        assert_eq!(
            setting(&c, "live_source_toggles")?.as_deref(),
            Some(r#"{"SeedHub":false}"#)
        );
        let string = |sql| c.query_row(sql, [], |r| r.get::<_, String>(0));
        assert_eq!(
            string("SELECT group_concat(source) FROM crawler_status")?,
            "SeedHub"
        );
        assert_eq!(
            string("SELECT group_concat(source) FROM (SELECT source FROM torrents ORDER BY id)")?,
            "SeedHub,Torrentela"
        );
        assert_eq!(
            string("SELECT magnet_link || info_hash FROM torrents WHERE id=3")?,
            "goodnew"
        );
        assert_eq!(
            c.query_row("SELECT count(*) FROM torrent_alt_magnets", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }
}
