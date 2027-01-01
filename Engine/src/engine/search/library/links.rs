use super::{
    extract_info_hash_blocking, js_blocking, normalize_info_hash_blocking, sorted_titles_json,
};
use crate::engine::db::{execute, query_rows};
use crate::engine::search::util::{format_bytes, js_string, number, truthy, Row};
use crate::engine::Shared;
use serde_json::{json, Value};

pub(crate) fn attach_alternative_links_on(
    connection: &rusqlite::Connection,
    rows: &mut [Row],
) -> rusqlite::Result<()> {
    for batch in rows.chunks_mut(500) {
        let ids: Vec<Value> = batch
            .iter()
            .map(|r| r.get("id").cloned().unwrap_or(Value::Null))
            .collect();
        let alts = match query_rows(connection, &alternative_query(ids.len()), &ids) {
            Ok(alts) => alts,
            Err(error)
                if error
                    .to_string()
                    .contains("no such table: torrent_alt_magnets") =>
            {
                return Ok(())
            }
            Err(error) => return Err(error),
        };
        attach_alternatives(batch, alts);
    }
    Ok(())
}

fn alternative_query(count: usize) -> String {
    format!(
        "SELECT id AS _altId, torrent_id, magnet_link, info_hash, source FROM torrent_alt_magnets WHERE torrent_id IN ({}) ORDER BY added_at, id",
        vec!["?"; count].join(",")
    )
}

fn attach_alternatives(batch: &mut [Row], alts: Vec<Row>) {
    let mut positions: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(batch.len());
    for (index, row) in batch.iter().enumerate() {
        if let Some(id) = row.get("id") {
            positions.entry(id.to_string()).or_insert(index);
        }
    }
    for alt in alts {
        let target = alt.get("torrent_id").map(Value::to_string);
        if let Some(row) = target
            .and_then(|id| positions.get(&id).copied())
            .map(|index| &mut batch[index])
        {
            let entry = row.entry("_altMagnets").or_insert_with(|| json!([]));
            if let Some(list) = entry.as_array_mut() {
                list.push(Value::Object(alt));
            }
        }
    }
}

fn merge_sources(a: &str, b: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for s in a.split(',').chain(b.split(',')) {
        let name = s.trim();
        if !name.is_empty() && !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    }
    out.join(",")
}

fn text(row: &Row, key: &str) -> String {
    match row.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(v) => js_string(Some(v)),
    }
}

pub(super) fn reparent_references(
    connection: &rusqlite::Connection,
    survivor: i64,
    removed: i64,
) -> rusqlite::Result<()> {
    let alts = query_rows(
        connection,
        "SELECT * FROM torrent_alt_magnets WHERE torrent_id = ?",
        &[json!(removed)],
    )?;
    for alt in alts {
        let duplicate = query_rows(connection,
            "SELECT * FROM torrent_alt_magnets WHERE torrent_id = ? AND (magnet_link = ? OR (info_hash IS NOT NULL AND info_hash = ?)) LIMIT 1",
            &[json!(survivor), alt["magnet_link"].clone(), alt["info_hash"].clone()])?.into_iter().next();
        if let Some(existing) = duplicate {
            execute(
                connection,
                "UPDATE torrent_alt_magnets SET source = ? WHERE id = ?",
                &[
                    json!(merge_sources(
                        &text(&existing, "source"),
                        &text(&alt, "source")
                    )),
                    existing["id"].clone(),
                ],
            )?;
            execute(
                connection,
                "DELETE FROM torrent_alt_magnets WHERE id = ?",
                &[alt["id"].clone()],
            )?;
        } else {
            execute(
                connection,
                "UPDATE torrent_alt_magnets SET torrent_id = ? WHERE id = ?",
                &[json!(survivor), alt["id"].clone()],
            )?;
        }
    }
    // Older libraries have desktop metadata. Keep it attached without creating new tables.
    for table in ["mini4k_subject_torrents", "smart_stack_feedback"] {
        if !connection.table_exists(Some("main"), table)? {
            continue;
        }
        execute(
            connection,
            &format!("UPDATE {table} SET torrent_id = ? WHERE torrent_id = ?"),
            &[json!(survivor), json!(removed)],
        )?;
    }
    Ok(())
}

pub(super) fn absorb_pending(
    connection: &rusqlite::Connection,
    real: &Row,
    pending: &Row,
    alist_path: Value,
    extra: &[(&str, Value)],
) -> rusqlite::Result<()> {
    let sources = merge_sources(&text(real, "source"), &text(pending, "source"));
    let aliases = sorted_titles_json(&js_blocking(
        "release-identity.titlesOf",
        json!([real, pending]),
    )?);
    let meta = js_blocking(
        "result-activity.mergeMeta",
        json!([
            real.get("resource_meta").cloned().unwrap_or(Value::Null),
            pending.get("resource_meta").cloned().unwrap_or(Value::Null)
        ]),
    )?;
    let assignments: String = extra
        .iter()
        .map(|(column, _)| format!("{column} = ?, "))
        .collect();
    let mut params: Vec<Value> = extra.iter().map(|(_, value)| value.clone()).collect();
    let count = |key: &str| pending.get(key).cloned().filter(truthy).unwrap_or(json!(0));
    params.extend([
        json!(sources),
        json!(aliases),
        meta,
        count("seeders"),
        count("leechers"),
        alist_path,
        real["id"].clone(),
    ]);
    execute(connection,
        &format!("UPDATE torrents SET {assignments}source = ?, title_aliases = ?, resource_meta = ?, seeders = MAX(COALESCE(seeders,0),COALESCE(?,0)), leechers = MAX(COALESCE(leechers,0),COALESCE(?,0)), alist_path = COALESCE(alist_path, ?) WHERE id = ?"),
        &params)?;
    reparent_references(
        connection,
        real["id"].as_i64().unwrap(),
        pending["id"].as_i64().unwrap(),
    )?;
    // Flatten earlier merges before retiring this ID. Never infer a match
    // from a filename or size, which can be shared by different releases.
    let ids = [real["id"].clone(), pending["id"].clone()];
    execute(
        connection,
        "UPDATE temp.merged_torrent_ids SET current_id = ? WHERE current_id = ?",
        &ids,
    )?;
    execute(
        connection,
        "INSERT INTO temp.merged_torrent_ids(current_id, old_id) VALUES (?, ?)",
        &ids,
    )?;
    execute(
        connection,
        "DELETE FROM torrents WHERE id = ?",
        &[pending["id"].clone()],
    )?;
    Ok(())
}

pub(super) fn merge_cached_rows(
    connection: &rusqlite::Connection,
    real: &Row,
    pending: &Row,
) -> rusqlite::Result<Row> {
    absorb_pending(
        connection,
        real,
        pending,
        pending.get("alist_path").cloned().unwrap_or(Value::Null),
        &[],
    )?;
    query_rows(
        connection,
        "SELECT * FROM torrents WHERE id = ?",
        &[real["id"].clone()],
    )?
    .into_iter()
    .next()
    .ok_or(rusqlite::Error::QueryReturnedNoRows)
}

pub(crate) fn current_torrent(
    writer: &rusqlite::Connection,
    id: i64,
) -> rusqlite::Result<Option<Row>> {
    Ok(query_rows(
        writer,
        "SELECT * FROM torrents WHERE id = COALESCE(
            (SELECT current_id FROM temp.merged_torrent_ids WHERE old_id = ?1), ?1)",
        &[json!(id)],
    )?
    .into_iter()
    .next())
}

pub async fn promote_pending_torrent(
    engine: &Shared,
    id: i64,
    resolved_magnet: String,
    resolved_hash: String,
    resolved_size: f64,
) -> Result<Value, String> {
    let resolved_size = super::sanitize_size_bytes(resolved_size) as f64;
    engine
        .db
        .write(move |connection| {
            let transaction = rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)?;
            let get = |sql: &str, params: &[Value]| -> rusqlite::Result<Option<Row>> { Ok(query_rows(&transaction, sql, params)?.into_iter().next()) };
            // A different lookup can complete while this one is fetching the link.
            let Some(pending) = current_torrent(&transaction, id)? else {
                return Err(rusqlite::Error::ToSqlConversionFailure("Pending torrent row not found".into()));
            };
            let original = id;
            let id = pending["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?;
            // Private links never use promotion. Recheck a replacement that
            // appeared after the route checked the original row's visibility.
            if id != original && !super::super::sources::alist::visible(&pending, "") {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            let pending_link = text(&pending, "magnet_link");
            if !pending_link.is_empty() && !super::is_pending_link(&pending_link) {
                transaction.commit()?;
                return Ok(json!({ "success": true, "merged": id != original, "resolvedId": id, "torrent": pending }));
            }
            let is_cloud = crate::engine::native_shared::resources::kind::describe(&json!(&resolved_magnet))["kind"] == "cloud";
            let clean_hash = if is_cloud {
                None
            } else {
                match extract_info_hash_blocking(&resolved_magnet)? {
                    Some(hash) => Some(hash),
                    None => normalize_info_hash_blocking(Some(&json!(resolved_hash)))?,
                }
            };
            let size_or = |values: &[Option<&Value>]| -> f64 {
                for v in values {
                    let size = super::sanitize_size_bytes(number(*v));
                    if size > 0 {
                        return size as f64;
                    }
                }
                0.0
            };
            if let Some(ref hash) = clean_hash {
                if let Some(real) = get("SELECT * FROM torrents WHERE info_hash = ? AND id != ?", &[json!(hash), json!(id)])? {
                    let path_for_real = real.get("alist_path").cloned().filter(truthy).or_else(|| pending.get("alist_path").cloned().filter(truthy)).unwrap_or_else(|| {
                        if pending_link.starts_with('/') { json!(pending_link) } else { Value::Null }
                    });
                    let size = if resolved_size > 0.0 { resolved_size } else { size_or(&[real.get("size_bytes"), pending.get("size_bytes")]) };
                    let size_text = if size > 0.0 {
                        format_bytes(size)
                    } else {
                        let a = text(&real, "size_text");
                        let b = text(&pending, "size_text");
                        if !a.is_empty() { a } else if !b.is_empty() { b } else { "0 MB".into() }
                    };
                    absorb_pending(
                        &transaction,
                        &real,
                        &pending,
                        path_for_real,
                        &[("magnet_link", json!(resolved_magnet)), ("info_hash", json!(hash)), ("size_bytes", crate::engine::search::util::json_num(size)), ("size_text", json!(size_text))],
                    )?;
                    transaction.commit()?;
                    let updated = query_rows(connection, "SELECT * FROM torrents WHERE id = ?", &[real["id"].clone()])?.into_iter().next();
                    return Ok(json!({ "success": true, "merged": true, "resolvedId": real["id"], "torrent": updated }));
                }
            }
            let size = if resolved_size > 0.0 { resolved_size } else { size_or(&[pending.get("size_bytes")]) };
            let size_text = if size > 0.0 {
                format_bytes(size)
            } else {
                let a = text(&pending, "size_text");
                if a.is_empty() { "0 MB".into() } else { a }
            };
            execute(
                &transaction,
                "
          UPDATE torrents
          SET magnet_link = ?, info_hash = ?, size_bytes = ?, size_text = ?
          WHERE id = ?
        ",
                &[json!(resolved_magnet), json!(clean_hash), crate::engine::search::util::json_num(size), json!(size_text), json!(id)],
            )?;
            transaction.commit()?;
            let updated = query_rows(connection, "SELECT * FROM torrents WHERE id = ?", &[json!(id)])?.into_iter().next();
            Ok(json!({ "success": true, "merged": id != original, "resolvedId": id, "torrent": updated }))
        })
        .await
        .map_err(|message| message.trim_start_matches("Cannot convert to SQL: ").to_string())
}

#[cfg(test)]
#[test]
fn merge_supports_fresh_and_legacy_libraries() -> rusqlite::Result<()> {
    let c = rusqlite::Connection::open_in_memory()?;
    c.execute_batch("CREATE TABLE torrent_alt_magnets (torrent_id INTEGER)")?;
    reparent_references(&c, 7, 8)?;
    for table in ["mini4k_subject_torrents", "smart_stack_feedback"] {
        assert!(!c.table_exists(None, table)?);
        c.execute_batch(&format!(
            "CREATE TABLE {table} (torrent_id INTEGER); INSERT INTO {table} VALUES (8);"
        ))?;
    }
    reparent_references(&c, 7, 8)?;
    for table in ["mini4k_subject_torrents", "smart_stack_feedback"] {
        let id: i64 = c.query_row(&format!("SELECT torrent_id FROM {table}"), [], |r| r.get(0))?;
        assert_eq!(id, 7);
    }
    Ok(())
}
