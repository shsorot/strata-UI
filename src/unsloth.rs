#![allow(dead_code)]
use crate::editors::{openai_base_url, StrataModelInfo};
use chrono::{Local, Utc};
use rusqlite::{backup::Backup, params, Connection, OpenFlags};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const STRATA_PROVIDER_ID: &str = "57a7a00000000001";
pub const STRATA_DISPLAY_NAME: &str = "Strata (Local)";
const FOREIGN_BASALT_PROVIDER_ID: &str = "ba5a170000000001";

#[derive(Debug, Clone, Default)]
pub struct UnslothProviderInfo {
    pub id: String,
    pub provider_type: String,
    pub display_name: String,
    pub base_url: String,
    pub is_enabled: bool,
    pub models: Vec<String>,
}

pub fn normalize_compare_url(raw: &str) -> String {
    raw.trim()
        .trim_end_matches('/')
        .to_ascii_lowercase()
        .replace("://localhost:", "://127.0.0.1:")
        .replace("://localhost/", "://127.0.0.1/")
}

pub fn urls_match(a: Option<&str>, expected: &str) -> bool {
    let Some(s) = a else {
        return false;
    };
    normalize_compare_url(s) == normalize_compare_url(expected)
}

/// Resolves Unsloth Studio's active data root.
///
/// Unsloth Desktop persists the user-selected folder in `<home>/.unsloth/desktop_studio_home`
/// and overrides `UNSLOTH_STUDIO_HOME` when spawning its backend.
///
/// Precedence:
/// 1. Any candidate root with an active `studio-<port>-<pid>.pid` marker (live running backend)
/// 2. `<home>/.unsloth/desktop_studio_home` pointer file (if its directory or `studio.db` exists)
/// 3. `UNSLOTH_STUDIO_HOME` / `STUDIO_HOME` / `UNSLOTH_HOME/studio` env vars
/// 4. `<home>/.unsloth/studio` default
pub fn resolve_unsloth_studio_root(home: &Path) -> PathBuf {
    let pointer_path = read_studio_home_pointer(&home.join(".unsloth").join("desktop_studio_home"));
    let env_paths: Vec<PathBuf> = [
        std::env::var("UNSLOTH_STUDIO_HOME").ok().map(PathBuf::from),
        std::env::var("STUDIO_HOME").ok().map(PathBuf::from),
        std::env::var("UNSLOTH_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|s| PathBuf::from(s.trim()).join("studio")),
    ]
    .into_iter()
    .flatten()
    .filter(|p| !p.as_os_str().is_empty())
    .collect();

    resolve_unsloth_studio_root_from(home, pointer_path, &env_paths)
}

fn resolve_unsloth_studio_root_from(
    home: &Path,
    pointer: Option<PathBuf>,
    env_paths: &[PathBuf],
) -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !candidates.iter().any(|c| c == &p) {
            candidates.push(p);
        }
    };

    if let Some(p) = pointer.clone() {
        push_unique(p);
    }
    for p in env_paths {
        push_unique(p.clone());
    }
    push_unique(home.join(".unsloth").join("studio"));

    // 1. Live running Studio backend always wins.
    if let Some(live) = candidates
        .iter()
        .find(|c| detect_running_unsloth_url(c).is_some())
    {
        return live.clone();
    }

    // 2. Desktop pointer wins when its studio directory or DB exists.
    if let Some(p) = pointer {
        if p.join("studio.db").is_file()
            || p.join(".unsloth-studio-owned").is_file()
            || p.is_dir()
        {
            return p;
        }
    }

    // 3. First candidate with an existing studio.db or directory.
    if let Some(with_db) = candidates.iter().find(|c| c.join("studio.db").is_file()) {
        return with_db.clone();
    }
    if let Some(existing) = candidates.iter().find(|c| c.is_dir()) {
        return existing.clone();
    }

    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| home.join(".unsloth").join("studio"))
}

pub fn read_studio_home_pointer(pointer_file: &Path) -> Option<PathBuf> {
    let raw = fs::read_to_string(pointer_file).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = PathBuf::from(trimmed);
    if p.is_absolute() {
        Some(p)
    } else {
        None
    }
}

/// Scans `<studio_root>` for an active `studio-<port>-<pid>.pid` marker written by Unsloth Studio
/// and returns its local web URL (e.g. `http://127.0.0.1:8888`).
pub fn detect_running_unsloth_url(studio_root: &Path) -> Option<String> {
    let entries = fs::read_dir(studio_root).ok()?;
    let mut best: Option<(std::time::SystemTime, String)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(rest) = name.strip_prefix("studio-").and_then(|s| s.strip_suffix(".pid")) {
            let mut parts = rest.split('-');
            if let Some(port_str) = parts.next() {
                if let Ok(port) = port_str.parse::<u16>() {
                    let host = fs::read_to_string(entry.path())
                        .ok()
                        .and_then(|s| s.lines().nth(2).map(|h| h.trim().to_string()))
                        .filter(|h| !h.is_empty() && h != "0.0.0.0")
                        .unwrap_or_else(|| "127.0.0.1".to_string());
                    let mtime = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                    let url = format!("http://{host}:{port}");
                    if best.as_ref().map(|(t, _)| mtime > *t).unwrap_or(true) {
                        best = Some((mtime, url));
                    }
                }
            }
        }
    }
    best.map(|(_, url)| url)
}

fn decode_models_json(raw: Option<String>) -> Vec<String> {
    let Some(s) = raw else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&s)
        .unwrap_or_default()
        .into_iter()
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .collect()
}

/// Strict Strata-only row guard: matches Strata's dedicated row ID or display name,
/// and never touches Basalt's row even if URLs temporarily overlap.
fn is_strata_provider_row(id: &str, display_name: &str, base_url: &str, expected_v1_url: &str) -> bool {
    if id == STRATA_PROVIDER_ID {
        return true;
    }
    let lower_name = display_name.to_ascii_lowercase();
    if id == FOREIGN_BASALT_PROVIDER_ID || lower_name.contains("basalt") {
        return false;
    }
    if lower_name.contains("strata") {
        return true;
    }
    urls_match(Some(base_url), expected_v1_url)
}

/// Read-only inspection of Unsloth Studio's `studio.db` for an existing Strata provider row.
/// Safe while Unsloth Desktop / Studio is actively running in SQLite WAL mode.
pub fn inspect_unsloth_db(
    db_path: &Path,
    expected_v1_url: &str,
) -> Result<Option<UnslothProviderInfo>, String> {
    if !db_path.is_file() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("Cannot open Unsloth studio.db: {e}"))?;
    let _ = conn.busy_timeout(Duration::from_millis(3000));

    let table_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='llm_providers')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("Failed checking llm_providers table: {e}"))?;
    if !table_exists {
        return Ok(None);
    }

    let mut has_models_json = false;
    {
        let mut stmt = conn
            .prepare("PRAGMA table_info(llm_providers)")
            .map_err(|e| format!("PRAGMA table_info failed: {e}"))?;
        let cols = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| format!("table_info query failed: {e}"))?;
        for col in cols.flatten() {
            if col == "models_json" {
                has_models_json = true;
            }
        }
    }

    let sql = if has_models_json {
        "SELECT id, provider_type, display_name, base_url, is_enabled, models_json FROM llm_providers ORDER BY updated_at DESC"
    } else {
        "SELECT id, provider_type, display_name, base_url, is_enabled, '[]' FROM llm_providers ORDER BY updated_at DESC"
    };

    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| format!("Query prepare failed: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(UnslothProviderInfo {
                id: row.get(0)?,
                provider_type: row.get(1)?,
                display_name: row.get(2)?,
                base_url: row.get(3)?,
                is_enabled: row.get::<_, i64>(4)? != 0,
                models: decode_models_json(row.get(5)?),
            })
        })
        .map_err(|e| format!("Query failed: {e}"))?;

    for row in rows.flatten() {
        if is_strata_provider_row(&row.id, &row.display_name, &row.base_url, expected_v1_url) {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

/// Ensures `llm_providers` matches Unsloth Studio's schema (`providers_db.py:_ensure_schema`).
fn ensure_providers_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS llm_providers (
             id TEXT NOT NULL PRIMARY KEY,
             provider_type TEXT NOT NULL,
             display_name TEXT NOT NULL,
             base_url TEXT NOT NULL,
             is_enabled INTEGER NOT NULL DEFAULT 1,
             created_at TEXT NOT NULL,
             updated_at TEXT NOT NULL
         );",
    )
    .map_err(|e| format!("Failed creating llm_providers schema: {e}"))?;

    let mut existing = HashSet::new();
    {
        let mut stmt = conn
            .prepare("PRAGMA table_info(llm_providers)")
            .map_err(|e| format!("PRAGMA table_info failed: {e}"))?;
        let cols = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| format!("PRAGMA table_info query failed: {e}"))?;
        for col in cols.flatten() {
            existing.insert(col);
        }
    }

    let migrations: &[(&str, &str)] = &[
        ("models_json", "TEXT NOT NULL DEFAULT '[]'"),
        ("available_models_json", "TEXT NOT NULL DEFAULT '[]'"),
        ("manual_models_json", "TEXT NOT NULL DEFAULT '[]'"),
        ("api_type", "TEXT NOT NULL DEFAULT 'chat_completions'"),
        ("max_output_tokens", "INTEGER"),
        ("auto_compact_tokens", "INTEGER"),
        ("auto_compact_percent", "INTEGER"),
        ("auto_compact_percent_by_model_json", "TEXT"),
        ("compaction_mode", "TEXT"),
        ("reasoning_config_json", "TEXT"),
        ("extra_headers_json", "TEXT"),
        ("shared", "INTEGER NOT NULL DEFAULT 0"),
        ("request_usage", "INTEGER NOT NULL DEFAULT 0"),
    ];
    for (col, ddl) in migrations {
        if !existing.contains(*col) {
            conn.execute(&format!("ALTER TABLE llm_providers ADD COLUMN {col} {ddl}"), [])
                .map_err(|e| format!("Schema migration failed adding {col}: {e}"))?;
        }
    }
    Ok(())
}

/// Creates a WAL-consistent SQLite backup snapshot before modifying `studio.db`.
pub fn backup_unsloth_db(
    strata_root: Option<&Path>,
    db_path: &Path,
) -> Result<Option<PathBuf>, String> {
    if !db_path.is_file() {
        return Ok(None);
    }
    let ts = Local::now().format("%Y%m%d-%H%M%S");
    let dest = if let Some(root) = strata_root {
        let dir = root.join("backups").join("editors");
        fs::create_dir_all(&dir).map_err(|e| format!("Cannot create backup folder: {e}"))?;
        dir.join(format!("unsloth-studio-{ts}.db.bak"))
    } else {
        db_path.with_file_name(format!("studio.db.strata-bak-{ts}"))
    };

    let src = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("Cannot open studio.db for backup: {e}"))?;
    let _ = src.busy_timeout(Duration::from_millis(5000));

    let mut dst =
        Connection::open(&dest).map_err(|e| format!("Cannot create SQLite backup file: {e}"))?;
    {
        let backup = Backup::new(&src, &mut dst)
            .map_err(|e| format!("Failed initializing SQLite backup: {e}"))?;
        backup
            .run_to_completion(100, Duration::from_millis(25), None)
            .map_err(|e| format!("SQLite backup failed: {e}"))?;
    }
    Ok(Some(dest))
}

/// Inserts or updates ONLY the `Strata (Local)` row in Unsloth Studio's `studio.db` (`llm_providers`)
/// using `provider_type = "llama_cpp"` (matching Strata's `/v1/chat/completions`, `/v1/models`,
/// `/props`, `chat_template_kwargs`, and `stream_options.include_usage`).
pub fn upsert_unsloth_strata_provider(
    strata_root: Option<&Path>,
    db_path: &Path,
    models: &[StrataModelInfo],
    server_url: &str,
) -> Result<String, String> {
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    }
    let _bak = backup_unsloth_db(strata_root, db_path)?;

    let mut conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("Cannot open Unsloth studio.db: {e}"))?;
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(|e| format!("Failed setting SQLite busy_timeout: {e}"))?;

    ensure_providers_schema(&conn)?;

    let v1_url = openai_base_url(server_url);
    let model_ids: Vec<String> = models.iter().map(|m| m.id.clone()).collect();
    let models_json = serde_json::to_string(&model_ids).map_err(|e| e.to_string())?;
    let max_out = models
        .iter()
        .map(|m| m.max_output)
        .max()
        .unwrap_or(32_768) as i64;
    let now = Utc::now().to_rfc3339();

    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("Failed starting SQLite transaction: {e}"))?;

    let existing_id: Option<String> = {
        let mut stmt = tx
            .prepare("SELECT id, display_name, base_url FROM llm_providers ORDER BY updated_at DESC")
            .map_err(|e| format!("Query failed: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| format!("Query failed: {e}"))?;
        let found = rows
            .flatten()
            .find(|(id, name, url)| is_strata_provider_row(id, name, url, &v1_url))
            .map(|(id, _, _)| id);
        found
    };

    if let Some(id) = existing_id {
        tx.execute(
            "UPDATE llm_providers
             SET provider_type = ?1,
                 display_name = ?2,
                 base_url = ?3,
                 is_enabled = 1,
                 models_json = ?4,
                 available_models_json = ?4,
                 manual_models_json = '[]',
                 api_type = 'chat_completions',
                 max_output_tokens = ?5,
                 reasoning_config_json = NULL,
                 request_usage = 1,
                 updated_at = ?6
             WHERE id = ?7",
            params![
                "llama_cpp",
                STRATA_DISPLAY_NAME,
                v1_url,
                models_json,
                max_out,
                now,
                id
            ],
        )
        .map_err(|e| format!("Failed updating Strata provider in studio.db: {e}"))?;
    } else {
        tx.execute(
            "INSERT INTO llm_providers (
                 id, provider_type, display_name, base_url, is_enabled,
                 models_json, available_models_json, manual_models_json,
                 api_type, max_output_tokens, reasoning_config_json,
                 extra_headers_json, shared, request_usage, created_at, updated_at
             ) VALUES (
                 ?1, ?2, ?3, ?4, 1,
                 ?5, ?5, '[]',
                 'chat_completions', ?6, NULL,
                 NULL, 0, 1, ?7, ?7
             )",
            params![
                STRATA_PROVIDER_ID,
                "llama_cpp",
                STRATA_DISPLAY_NAME,
                v1_url,
                models_json,
                max_out,
                now
            ],
        )
        .map_err(|e| format!("Failed inserting Strata provider into studio.db: {e}"))?;
    }

    tx.commit()
        .map_err(|e| format!("Failed committing studio.db update: {e}"))?;

    Ok(format!(
        "Synced Unsloth Studio with {} Strata model(s) (WAL-safe SQLite backup saved). Reload Unsloth (Ctrl+R) and click the Cloud ('Connected models') icon.",
        models.len()
    ))
}

/// Removes ONLY Strata's provider row(s) from Unsloth Studio's `studio.db` while leaving Basalt,
/// cloud providers, and all training runs completely untouched.
pub fn remove_unsloth_strata_provider(
    strata_root: Option<&Path>,
    db_path: &Path,
    server_url: &str,
) -> Result<String, String> {
    if !db_path.is_file() {
        return Ok("Unsloth studio.db does not exist.".into());
    }
    let _bak = backup_unsloth_db(strata_root, db_path)?;

    let mut conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("Cannot open Unsloth studio.db: {e}"))?;
    conn.busy_timeout(Duration::from_millis(5000))
        .map_err(|e| format!("Failed setting SQLite busy_timeout: {e}"))?;

    let table_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='llm_providers')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("Failed checking llm_providers table: {e}"))?;
    if !table_exists {
        return Ok("Unsloth studio.db had no llm_providers table.".into());
    }

    let v1_url = openai_base_url(server_url);
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| format!("Failed starting SQLite transaction: {e}"))?;

    let matching_ids: Vec<String> = {
        let mut stmt = tx
            .prepare("SELECT id, display_name, base_url FROM llm_providers")
            .map_err(|e| format!("Query failed: {e}"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| format!("Query failed: {e}"))?;
        let found: Vec<String> = rows
            .flatten()
            .filter(|(id, name, url)| is_strata_provider_row(id, name, url, &v1_url))
            .map(|(id, _, _)| id)
            .collect();
        found
    };

    if matching_ids.is_empty() {
        return Ok("No Strata provider row found in Unsloth Studio.".into());
    }

    for id in &matching_ids {
        tx.execute("DELETE FROM llm_providers WHERE id = ?1", params![id])
            .map_err(|e| format!("Delete failed: {e}"))?;
    }
    tx.commit()
        .map_err(|e| format!("Failed committing studio.db delete: {e}"))?;

    Ok(format!(
        "Removed Strata provider from Unsloth Studio ({} row(s), SQLite backup saved).",
        matching_ids.len()
    ))
}

pub fn preview_unsloth_row(models: &[StrataModelInfo], server_url: &str) -> String {
    let v1_url = openai_base_url(server_url);
    let model_ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    let max_out = models.iter().map(|m| m.max_output).max().unwrap_or(32_768);
    let obj = serde_json::json!({
        "table": "llm_providers (SQLite studio.db)",
        "id": STRATA_PROVIDER_ID,
        "provider_type": "llama_cpp",
        "display_name": STRATA_DISPLAY_NAME,
        "base_url": v1_url,
        "api_type": "chat_completions",
        "is_enabled": 1,
        "max_output_tokens": max_out,
        "request_usage": 1,
        "models_json": model_ids
    });
    serde_json::to_string_pretty(&obj).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("strata_unsloth_test_{tag}_{nanos}"));
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn sample_models(ids: &[&str]) -> Vec<StrataModelInfo> {
        ids.iter()
            .map(|id| StrataModelInfo {
                id: (*id).into(),
                display_name: (*id).into(),
                max_ctx: 262_144,
                max_output: 32_768,
                vision: true,
                thinking: true,
                effort: "high".into(),
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn unsloth_sqlite_wal_upsert_backup_remove_preserves_basalt_and_cloud_rows() {
        let root = temp_dir("sqlite_roundtrip");
        let db_path = root.join("studio.db");

        // Seed WAL-mode DB with BOTH Basalt (Local) and an OpenAI Cloud row
        {
            let conn = Connection::open(&db_path).unwrap();
            ensure_providers_schema(&conn).unwrap();
            conn.execute(
                "INSERT INTO llm_providers (
                    id, provider_type, display_name, base_url, is_enabled,
                    models_json, available_models_json, manual_models_json,
                    api_type, created_at, updated_at
                 ) VALUES (
                    'ba5a170000000001', 'llama_cpp', 'Basalt (Local)', 'http://127.0.0.1:8080/v1', 1,
                    '[\"Qwen4-35B-A3B-Heretic\"]', '[\"Qwen4-35B-A3B-Heretic\"]', '[]',
                    'chat_completions', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
                 )",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO llm_providers (
                    id, provider_type, display_name, base_url, is_enabled,
                    models_json, available_models_json, manual_models_json,
                    api_type, created_at, updated_at
                 ) VALUES (
                    '1111222233334444', 'openai', 'OpenAI Cloud', 'https://api.openai.com/v1', 1,
                    '[\"gpt-5\"]', '[\"gpt-5\"]', '[]',
                    'chat_completions', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
                 )",
                [],
            )
            .unwrap();
        }

        // Even if queried with 8080, Basalt row is never misidentified as Strata
        assert!(inspect_unsloth_db(&db_path, "http://127.0.0.1:8080/v1")
            .unwrap()
            .is_none());
        assert!(inspect_unsloth_db(&db_path, "http://127.0.0.1:8081/v1")
            .unwrap()
            .is_none());

        // Insert Strata (Local)
        let m1 = sample_models(&["qwen4-35b-a3b-compact-uncensored", "qwen4-35b-a3b-compact"]);
        upsert_unsloth_strata_provider(Some(&root), &db_path, &m1, "http://127.0.0.1:8081")
            .expect("insert strata");
        let info1 = inspect_unsloth_db(&db_path, "http://127.0.0.1:8081/v1")
            .unwrap()
            .expect("strata row present");
        assert_eq!(info1.id, STRATA_PROVIDER_ID);
        assert_eq!(info1.provider_type, "llama_cpp");
        assert_eq!(info1.display_name, STRATA_DISPLAY_NAME);
        assert_eq!(info1.base_url, "http://127.0.0.1:8081/v1");
        assert!(info1.is_enabled);
        assert_eq!(
            info1.models,
            vec!["qwen4-35b-a3b-compact-uncensored", "qwen4-35b-a3b-compact"]
        );

        // Update Strata (Local) with changed model list
        let m2 = sample_models(&["qwen4-35b-a3b-compact"]);
        upsert_unsloth_strata_provider(Some(&root), &db_path, &m2, "http://127.0.0.1:8081")
            .expect("update strata");
        let info2 = inspect_unsloth_db(&db_path, "http://127.0.0.1:8081/v1")
            .unwrap()
            .expect("updated strata row present");
        assert_eq!(info2.models, vec!["qwen4-35b-a3b-compact"]);

        // All 3 rows coexist cleanly
        let conn = Connection::open(&db_path).unwrap();
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM llm_providers", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 3);
        drop(conn);

        // Remove Strata (Local) and confirm Basalt + OpenAI remain untouched
        remove_unsloth_strata_provider(Some(&root), &db_path, "http://127.0.0.1:8081")
            .expect("remove strata");
        assert!(inspect_unsloth_db(&db_path, "http://127.0.0.1:8081/v1")
            .unwrap()
            .is_none());

        let conn = Connection::open(&db_path).unwrap();
        let mut stmt = conn
            .prepare("SELECT display_name FROM llm_providers ORDER BY display_name")
            .unwrap();
        let remaining: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(remaining, vec!["Basalt (Local)", "OpenAI Cloud"]);
        drop(stmt);
        drop(conn);

        // Verify valid SQLite backup file was created under backups/editors
        let bak_dir = root.join("backups").join("editors");
        let baks: Vec<PathBuf> = fs::read_dir(&bak_dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert!(!baks.is_empty());
        let bak_conn = Connection::open(&baks[0]).unwrap();
        let bak_count: i64 = bak_conn
            .query_row("SELECT COUNT(*) FROM llm_providers", [], |r| r.get(0))
            .unwrap();
        assert!(bak_count >= 2);
        drop(bak_conn);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolves_pointer_file_and_live_pid_precedence() {
        let root = temp_dir("pointer_pid");
        let target = root.join("custom_studio");
        fs::create_dir_all(&target).unwrap();
        let ptr = root.join("desktop_studio_home");
        fs::write(&ptr, format!("{}\n", target.display())).unwrap();
        assert_eq!(read_studio_home_pointer(&ptr).as_deref(), Some(target.as_path()));

        // Relative pointer must be ignored
        fs::write(&ptr, "relative/path").unwrap();
        assert!(read_studio_home_pointer(&ptr).is_none());

        // PID marker parsing
        fs::write(target.join("studio-8888-12345.pid"), "12345\n1700000000\n127.0.0.1\n").unwrap();
        assert_eq!(
            detect_running_unsloth_url(&target).as_deref(),
            Some("http://127.0.0.1:8888")
        );

        let stale_env_dir = root.join("stale_parent");
        fs::create_dir_all(&stale_env_dir).unwrap();
        fs::write(stale_env_dir.join("studio.db"), b"").unwrap();
        assert_eq!(
            resolve_unsloth_studio_root_from(&root, Some(target.clone()), &[stale_env_dir.clone()]),
            target
        );
        assert_eq!(
            resolve_unsloth_studio_root_from(&root, None, &[stale_env_dir, target.clone()]),
            target
        );

        let _ = fs::remove_dir_all(&root);
    }
}
