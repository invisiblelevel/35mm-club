//! Backup and restore for 35mm Club.
//!
//! Version 2 exports the *whole* user state: profile, titles with notes and
//! metadata, TV seasons/episodes with watched marks, achievements, diary,
//! collections and XP-ledger keys. Import validates the shape first, then
//! runs in a single SQLite transaction, so a bad file cannot leave the library
//! half-erased. Backups produced by v1.3.0 (no `version` field) are still
//! accepted, although v1 never contained TV episode progress or title notes.

use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

use crate::achievements::calculate_level;
use crate::sync::log;

const BACKUP_VERSION: i64 = 2;

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

fn int_field(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(|x| x.as_i64())
}

fn float_field(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(|x| x.as_f64())
}

fn array_as_json(v: Option<&Value>) -> Option<String> {
    match v {
        Some(x) if x.is_array() => Some(x.to_string()),
        _ => None,
    }
}

pub fn export_data(conn: &Connection) -> Result<String, String> {
    let mut data = serde_json::Map::new();
    data.insert("version".to_string(), json!(BACKUP_VERSION));
    data.insert("app".to_string(), json!("35mm Club"));
    let exported_at: String = conn
        .query_row("SELECT datetime('now')", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    data.insert("exported_at".to_string(), json!(exported_at));

    let profile: Value = conn
        .query_row(
            "SELECT username, xp, total_watch_minutes, created_at FROM user_profile WHERE id = 1",
            [],
            |r| {
                Ok(json!({
                    "username": r.get::<_, String>(0)?,
                    "xp": r.get::<_, i64>(1)?,
                    "total_watch_minutes": r.get::<_, i64>(2)?,
                    "created_at": r.get::<_, String>(3)?,
                }))
            },
        )
        .map_err(|e| e.to_string())?;
    data.insert("profile".to_string(), profile);

    // ---- Titles + user_titles + metadata + seasons/episodes ----
    let base_titles: Vec<Value> = {
        let mut stmt = conn
            .prepare(
                "SELECT t.id, t.tmdb_id, t.anilist_id, t.type, t.title, t.original_title,
                        t.year, t.poster_path, t.overview, t.imdb_rating, t.runtime,
                        t.language, t.episodes_total, t.anime_format, t.anime_status,
                        t.studio, ut.status, ut.rating, ut.notes, ut.anime_episodes_watched,
                        ut.added_at, ut.started_at, ut.completed_at, ut.updated_at
                 FROM titles t JOIN user_titles ut ON ut.title_id = t.id
                 ORDER BY ut.id ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok(json!({
                    "_title_id": r.get::<_, i64>(0)?,
                    "tmdb_id": r.get::<_, Option<i64>>(1)?,
                    "anilist_id": r.get::<_, Option<i64>>(2)?,
                    "type": r.get::<_, String>(3)?,
                    "title": r.get::<_, String>(4)?,
                    "original_title": r.get::<_, Option<String>>(5)?,
                    "year": r.get::<_, Option<i64>>(6)?,
                    "poster_path": r.get::<_, Option<String>>(7)?,
                    "overview": r.get::<_, Option<String>>(8)?,
                    "imdb_rating": r.get::<_, Option<f64>>(9)?,
                    "runtime": r.get::<_, Option<i64>>(10)?,
                    "language": r.get::<_, Option<String>>(11)?,
                    "episodes_total": r.get::<_, Option<i64>>(12)?,
                    "anime_format": r.get::<_, Option<String>>(13)?,
                    "anime_status": r.get::<_, Option<String>>(14)?,
                    "studio": r.get::<_, Option<String>>(15)?,
                    "status": r.get::<_, String>(16)?,
                    "rating": r.get::<_, Option<f64>>(17)?,
                    "notes": r.get::<_, Option<String>>(18)?,
                    "anime_episodes_watched": r.get::<_, i64>(19)?,
                    "added_at": r.get::<_, String>(20)?,
                    "started_at": r.get::<_, Option<String>>(21)?,
                    "completed_at": r.get::<_, Option<String>>(22)?,
                    "updated_at": r.get::<_, String>(23)?,
                }))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows
    };

    let mut titles: Vec<Value> = Vec::with_capacity(base_titles.len());
    for mut item in base_titles {
        let title_id = item.get("_title_id").and_then(|x| x.as_i64()).unwrap_or(0);
        if let Some(obj) = item.as_object_mut() {
            obj.remove("_title_id");
        }
        let title_type = item.get("type").and_then(|x| x.as_str()).unwrap_or("").to_string();

        let metadata: Option<Value> = conn
            .query_row(
                "SELECT cast_ids, director_ids, producer_ids, production_company_ids,
                        keyword_ids, runtime, release_year, collection_id
                 FROM title_metadata WHERE title_id = ?1",
                [title_id],
                |r| {
                    let as_array = |idx: usize| -> rusqlite::Result<Value> {
                        let raw: Option<String> = r.get(idx)?;
                        Ok(raw
                            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                            .unwrap_or_else(|| json!([])))
                    };
                    Ok(json!({
                        "cast_ids": as_array(0)?,
                        "director_ids": as_array(1)?,
                        "producer_ids": as_array(2)?,
                        "production_company_ids": as_array(3)?,
                        "keyword_ids": as_array(4)?,
                        "runtime": r.get::<_, Option<i64>>(5)?,
                        "release_year": r.get::<_, Option<i64>>(6)?,
                        "collection_id": r.get::<_, Option<i64>>(7)?,
                    }))
                },
            )
            .ok();
        item["metadata"] = metadata.unwrap_or(Value::Null);

        let mut seasons_out: Vec<Value> = Vec::new();
        if title_type == "tv" {
            let season_rows: Vec<(i64, i64, Option<String>, Option<i64>, Option<String>)> = conn
                .prepare("SELECT id, tmdb_season_number, name, episode_count, poster_path FROM seasons WHERE title_id = ?1 ORDER BY tmdb_season_number")
                .map_err(|e| e.to_string())?
                .query_map([title_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            for (season_id, season_number, season_name, episode_count, poster_path) in season_rows {
                let episodes: Vec<Value> = conn
                    .prepare(
                        "SELECT e.tmdb_episode_number, e.name, e.overview, e.runtime, e.air_date,
                                e.still_path, ue.watched_at
                         FROM episodes e LEFT JOIN user_episodes ue ON ue.episode_id = e.id
                         WHERE e.season_id = ?1 ORDER BY e.tmdb_episode_number",
                    )
                    .map_err(|e| e.to_string())?
                    .query_map([season_id], |r| {
                        Ok(json!({
                            "episode_number": r.get::<_, i64>(0)?,
                            "name": r.get::<_, Option<String>>(1)?,
                            "overview": r.get::<_, Option<String>>(2)?,
                            "runtime": r.get::<_, Option<i64>>(3)?,
                            "air_date": r.get::<_, Option<String>>(4)?,
                            "still_path": r.get::<_, Option<String>>(5)?,
                            "watched_at": r.get::<_, Option<String>>(6)?,
                        }))
                    })
                    .map_err(|e| e.to_string())?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                seasons_out.push(json!({
                    "season_number": season_number,
                    "name": season_name,
                    "episode_count": episode_count,
                    "poster_path": poster_path,
                    "episodes": episodes,
                }));
            }
        }
        item["seasons"] = json!(seasons_out);
        titles.push(item);
    }
    data.insert("titles".to_string(), json!(titles));

    // ---- Achievements ----
    let achievements: Vec<Value> = conn
        .prepare("SELECT a.code, ua.unlocked_at FROM user_achievements ua JOIN achievements a ON a.id = ua.achievement_id")
        .map_err(|e| e.to_string())?
        .query_map([], |r| {
            Ok(json!({
                "code": r.get::<_, String>(0)?,
                "unlocked_at": r.get::<_, String>(1)?,
            }))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    data.insert("achievements".to_string(), json!(achievements));

    // ---- Diary (watch entries + rewatches) ----
    let diary: Vec<Value> = conn
        .prepare(
            "SELECT t.type, t.tmdb_id, we.watched_at, we.rating, we.notes, we.is_rewatch
             FROM watch_entries we
             JOIN user_titles ut ON ut.id = we.user_title_id
             JOIN titles t ON t.id = ut.title_id
             ORDER BY we.watched_at ASC, we.id ASC",
        )
        .map_err(|e| e.to_string())?
        .query_map([], |r| {
            Ok(json!({
                "type": r.get::<_, String>(0)?,
                "tmdb_id": r.get::<_, Option<i64>>(1)?,
                "watched_at": r.get::<_, String>(2)?,
                "rating": r.get::<_, Option<f64>>(3)?,
                "notes": r.get::<_, Option<String>>(4)?,
                "is_rewatch": r.get::<_, i64>(5)? != 0,
            }))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    data.insert("diary".to_string(), json!(diary));

    // ---- Collections with items ----
    let collection_rows: Vec<(i64, Option<String>, String, Option<String>, String)> = conn
        .prepare("SELECT id, uuid, name, description, created_at FROM collections ORDER BY id")
        .map_err(|e| e.to_string())?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut collections: Vec<Value> = Vec::new();
    for (id, uuid, name, description, created_at) in collection_rows {
        let items: Vec<Value> = conn
            .prepare(
                "SELECT t.type, t.tmdb_id FROM collection_items ci
                 JOIN user_titles ut ON ut.id = ci.user_title_id
                 JOIN titles t ON t.id = ut.title_id
                 WHERE ci.collection_id = ?1 AND t.tmdb_id IS NOT NULL",
            )
            .map_err(|e| e.to_string())?
            .query_map([id], |r| {
                Ok(json!({
                    "type": r.get::<_, String>(0)?,
                    "tmdb_id": r.get::<_, i64>(1)?,
                }))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        collections.push(json!({
            "uuid": uuid,
            "name": name,
            "description": description,
            "created_at": created_at,
            "items": items,
        }));
    }
    data.insert("collections".to_string(), json!(collections));

    // ---- XP ledger (so restoring does not re-open already-granted XP) ----
    let xp_events: Vec<Value> = conn
        .prepare("SELECT event_key, amount, created_at FROM xp_events ORDER BY created_at")
        .map_err(|e| e.to_string())?
        .query_map([], |r| {
            Ok(json!({
                "event_key": r.get::<_, String>(0)?,
                "amount": r.get::<_, i64>(1)?,
                "created_at": r.get::<_, String>(2)?,
            }))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    data.insert("xp_events".to_string(), json!(xp_events));

    serde_json::to_string_pretty(&Value::Object(data)).map_err(|e| e.to_string())
}

pub fn import_data(conn: &Connection, json_str: &str) -> Result<(), String> {
    let data: Value = serde_json::from_str(json_str).map_err(|e| format!("Invalid JSON: {}", e))?;
    if !data.is_object() {
        return Err("Invalid backup: expected a JSON object".to_string());
    }
    let version = data.get("version").and_then(|v| v.as_i64()).unwrap_or(1);
    if version > BACKUP_VERSION || version < 1 {
        return Err(format!("Unsupported backup version: {}", version));
    }
    for key in ["titles", "achievements", "diary", "collections", "xp_events"] {
        if let Some(v) = data.get(key) {
            if !v.is_array() {
                return Err(format!("Invalid backup: '{}' must be an array", key));
            }
        }
    }
    if let Some(profile) = data.get("profile") {
        if !profile.is_object() {
            return Err("Invalid backup: 'profile' must be an object".to_string());
        }
    }

    // ---- Parse everything first; no writes yet ----
    let titles = data.get("titles").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let achievements = data.get("achievements").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let diary = data.get("diary").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let collections = data.get("collections").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let xp_events = data.get("xp_events").and_then(|v| v.as_array()).cloned().unwrap_or_default();

    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;

    // Tell peers about removed entities before wiping.
    crate::commands::record_all_user_data_deletions(&tx);

    tx.execute_batch(
        "DELETE FROM user_episodes;
         DELETE FROM episodes;
         DELETE FROM seasons;
         DELETE FROM user_showcase;
         DELETE FROM user_achievements;
         DELETE FROM user_ribbons;
         DELETE FROM watch_entries;
         DELETE FROM collection_items;
         DELETE FROM collections;
         DELETE FROM user_titles;
         DELETE FROM titles;
         DELETE FROM xp_events;",
    )
    .map_err(|e| e.to_string())?;

    if let Some(profile) = data.get("profile") {
        let username = str_field(profile, "username");
        let xp = int_field(profile, "xp").unwrap_or(0);
        let level = calculate_level(xp);
        let minutes = int_field(profile, "total_watch_minutes").unwrap_or(0);
        tx.execute(
            "UPDATE user_profile SET
                username = COALESCE(?1, username),
                xp = ?2, level = ?3, total_watch_minutes = ?4,
                updated_at = datetime('now')
             WHERE id = 1",
            params![username, xp, level, minutes],
        )
        .map_err(|e| e.to_string())?;
    } else {
        tx.execute(
            "UPDATE user_profile SET xp = 0, level = 1, total_watch_minutes = 0, updated_at = datetime('now') WHERE id = 1",
            [],
        )
        .map_err(|e| e.to_string())?;
    }

    // Key -> title_id / user_title_id. Anime uses MAL id in tmdb_id, so the
    // stable key is (type, external_id) — never just a number.
    let mut title_ids: HashMap<(String, i64), i64> = HashMap::new();
    let mut user_title_ids: HashMap<(String, i64), i64> = HashMap::new();
    let mut fallback_user_titles: HashMap<i64, i64> = HashMap::new();
    let mut seen_titles: HashSet<(String, i64)> = HashSet::new();

    for t in &titles {
        let title_type = str_field(t, "type").unwrap_or_else(|| "movie".to_string());
        if !matches!(title_type.as_str(), "movie" | "tv" | "anime") {
            return Err(format!("Invalid backup: unknown title type '{}'", title_type));
        }
        let ext_id = int_field(t, "tmdb_id").or_else(|| {
            if title_type == "anime" { int_field(t, "mal_id") } else { None }
        });
        let Some(ext_id) = ext_id else { continue; };
        let key = (title_type.clone(), ext_id);
        if !seen_titles.insert(key.clone()) {
            continue; // duplicate in backup — keep the first one
        }

        tx.execute(
            "INSERT INTO titles (tmdb_id, anilist_id, type, title, original_title, year,
                poster_path, overview, imdb_rating, runtime, language, episodes_total,
                anime_format, anime_status, studio)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                ext_id,
                int_field(t, "anilist_id"),
                title_type,
                str_field(t, "title").unwrap_or_else(|| "Unknown".to_string()),
                str_field(t, "original_title"),
                int_field(t, "year"),
                str_field(t, "poster_path"),
                str_field(t, "overview"),
                float_field(t, "imdb_rating"),
                int_field(t, "runtime"),
                str_field(t, "language"),
                int_field(t, "episodes_total"),
                str_field(t, "anime_format"),
                str_field(t, "anime_status"),
                str_field(t, "studio"),
            ],
        )
        .map_err(|e| e.to_string())?;
        let title_id = tx.last_insert_rowid();
        title_ids.insert(key.clone(), title_id);

        if let Some(meta) = t.get("metadata").filter(|m| m.is_object()) {
            tx.execute(
                "INSERT OR REPLACE INTO title_metadata
                    (title_id, cast_ids, director_ids, producer_ids, production_company_ids, keyword_ids, runtime, release_year, collection_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    title_id,
                    array_as_json(meta.get("cast_ids")),
                    array_as_json(meta.get("director_ids")),
                    array_as_json(meta.get("producer_ids")),
                    array_as_json(meta.get("production_company_ids")),
                    array_as_json(meta.get("keyword_ids")),
                    int_field(meta, "runtime").or_else(|| int_field(t, "runtime")),
                    int_field(meta, "release_year").or_else(|| int_field(t, "year")),
                    int_field(meta, "collection_id"),
                ],
            )
            .map_err(|e| e.to_string())?;
        }

        let status = str_field(t, "status").unwrap_or_else(|| "planned".to_string());
        if !matches!(status.as_str(), "watching" | "completed" | "planned" | "dropped" | "on_hold") {
            return Err(format!("Invalid backup: unknown status '{}'", status));
        }
        let added_at = str_field(t, "added_at").unwrap_or_else(|| {
            tx.query_row("SELECT datetime('now')", [], |r| r.get::<_, String>(0)).unwrap_or_default()
        });
        tx.execute(
            "INSERT INTO user_titles (title_id, status, rating, notes, anime_episodes_watched,
                added_at, started_at, completed_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, datetime('now'))",
            params![
                title_id,
                status,
                float_field(t, "rating"),
                str_field(t, "notes"),
                int_field(t, "anime_episodes_watched").unwrap_or(0),
                added_at,
                str_field(t, "started_at"),
                str_field(t, "completed_at"),
            ],
        )
        .map_err(|e| e.to_string())?;
        let ut_id = tx.last_insert_rowid();
        user_title_ids.insert(key, ut_id);
        fallback_user_titles.entry(ext_id).or_insert(ut_id);

        // TV seasons + episodes + watched marks.
        if title_type == "tv" {
            if let Some(seasons) = t.get("seasons").and_then(|v| v.as_array()) {
                for s in seasons {
                    let season_number = int_field(s, "season_number").unwrap_or(0);
                    let episodes = s.get("episodes").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                    let ep_count = int_field(s, "episode_count").unwrap_or(episodes.len() as i64);
                    tx.execute(
                        "INSERT INTO seasons (title_id, tmdb_season_number, name, episode_count, poster_path)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![title_id, season_number, str_field(s, "name"), ep_count, str_field(s, "poster_path")],
                    )
                    .map_err(|e| e.to_string())?;
                    let season_id = tx.last_insert_rowid();
                    for e in &episodes {
                        let ep_number = int_field(e, "episode_number").unwrap_or(0);
                        tx.execute(
                            "INSERT INTO episodes (season_id, tmdb_episode_number, name, overview, runtime, air_date, still_path)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                            params![
                                season_id,
                                ep_number,
                                str_field(e, "name"),
                                str_field(e, "overview"),
                                int_field(e, "runtime"),
                                str_field(e, "air_date"),
                                str_field(e, "still_path"),
                            ],
                        )
                        .map_err(|e| e.to_string())?;
                        let episode_id = tx.last_insert_rowid();
                        if let Some(watched_at) = str_field(e, "watched_at") {
                            tx.execute(
                                "INSERT OR IGNORE INTO user_episodes (episode_id, watched_at) VALUES (?1, ?2)",
                                params![episode_id, watched_at],
                            )
                            .map_err(|e| e.to_string())?;
                        }
                    }
                }
            }
        }
    }

    // ---- Achievements ----
    for a in &achievements {
        if let Some(code) = str_field(a, "code") {
            if let Ok(ach_id) = tx.query_row("SELECT id FROM achievements WHERE code = ?1", [&code], |r| r.get::<_, i64>(0)) {
                let unlocked_at = str_field(a, "unlocked_at").unwrap_or_else(|| "2026-01-01 00:00:00".to_string());
                tx.execute(
                    "INSERT OR IGNORE INTO user_achievements (achievement_id, unlocked_at) VALUES (?1, ?2)",
                    params![ach_id, unlocked_at],
                )
                .map_err(|e| e.to_string())?;
            }
        }
    }

    // ---- Diary / watch entries ----
    for d in &diary {
        let Some(ext_id) = int_field(d, "tmdb_id") else { continue; };
        let ut_id = if let Some(ty) = str_field(d, "type") {
            user_title_ids.get(&(ty, ext_id)).copied()
        } else {
            fallback_user_titles.get(&ext_id).copied()
        };
        let Some(ut_id) = ut_id else { continue; };
        tx.execute(
            "INSERT INTO watch_entries (user_title_id, watched_at, rating, notes, is_rewatch)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                ut_id,
                str_field(d, "watched_at").unwrap_or_else(|| "2026-01-01 00:00:00".to_string()),
                float_field(d, "rating"),
                str_field(d, "notes"),
                if d.get("is_rewatch").and_then(|v| v.as_bool()).unwrap_or(false) { 1 } else { 0 },
            ],
        )
        .map_err(|e| e.to_string())?;
    }

    // ---- Collections ----
    for c in &collections {
        let Some(name) = str_field(c, "name") else { continue; };
        let uuid = str_field(c, "uuid").unwrap_or_else(|| {
            tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get::<_, String>(0)).unwrap_or_default()
        });
        let created_at = str_field(c, "created_at").unwrap_or_else(|| {
            tx.query_row("SELECT datetime('now')", [], |r| r.get::<_, String>(0)).unwrap_or_default()
        });
        tx.execute(
            "INSERT INTO collections (uuid, name, description, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![uuid, name, str_field(c, "description"), created_at],
        )
        .map_err(|e| e.to_string())?;
        let coll_id = tx.last_insert_rowid();

        // v2: items = [{type, tmdb_id}], v1: tmdb_ids = [number]. Without a
        // type in a v1 backup we resolve by id; this is ambiguous only for
        // ancient v1 backups where a movie and an anime share a numeric id.
        if let Some(items) = c.get("items").and_then(|v| v.as_array()) {
            for item in items {
                let Some(id) = int_field(item, "tmdb_id") else { continue; };
                let ut_id = if let Some(ty) = str_field(item, "type") {
                    user_title_ids.get(&(ty, id)).copied()
                } else {
                    fallback_user_titles.get(&id).copied()
                };
                if let Some(ut_id) = ut_id {
                    tx.execute(
                        "INSERT OR IGNORE INTO collection_items (collection_id, user_title_id) VALUES (?1, ?2)",
                        params![coll_id, ut_id],
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
        } else if let Some(tmdb_ids) = c.get("tmdb_ids").and_then(|v| v.as_array()) {
            for v in tmdb_ids {
                if let Some(id) = v.as_i64() {
                    if let Some(ut_id) = fallback_user_titles.get(&id) {
                        tx.execute(
                            "INSERT OR IGNORE INTO collection_items (collection_id, user_title_id) VALUES (?1, ?2)",
                            params![coll_id, ut_id],
                        )
                        .map_err(|e| e.to_string())?;
                    }
                }
            }
        }
    }

    // ---- XP ledger ----
    for e in &xp_events {
        if let Some(key) = str_field(e, "event_key") {
            tx.execute(
                "INSERT OR IGNORE INTO xp_events (event_key, amount, created_at) VALUES (?1, ?2, COALESCE(?3, datetime('now')))",
                params![key, int_field(e, "amount").unwrap_or(0), str_field(e, "created_at")],
            )
            .map_err(|e| e.to_string())?;
        }
    }

    record_all_user_data_upserts(&tx);
    let _ = log::record_profile(&tx);

    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

fn record_all_user_data_upserts(conn: &Connection) {
    // For entities that can have a fresh tombstone from the delete phase we
    // must log the upsert with "now" as its LWW timestamp. Otherwise the
    // original historical timestamp (watched_at / unlocked_at / created_at)
    // would make the restored row lose against its own fresh tombstone.
    let now: String = conn
        .query_row("SELECT datetime('now')", [], |r| r.get(0))
        .unwrap_or_default();

    let record_upsert_now = |entity_type: &str, key: &str, payload: Value| {
        let payload = payload.to_string();
        let _ = log::record_change(conn, entity_type, key, "upsert", Some(&payload), &now);
    };

    if let Ok(mut stmt) = conn.prepare("SELECT id FROM titles ORDER BY id") {
        if let Ok(ids) = stmt.query_map([], |r| r.get::<_, i64>(0)) {
            for id in ids.flatten() {
                let _ = log::record_title(conn, id);
                let _ = log::record_title_metadata(conn, id);
            }
        }
    }
    if let Ok(mut stmt) = conn.prepare("SELECT id FROM user_titles ORDER BY id") {
        if let Ok(ids) = stmt.query_map([], |r| r.get::<_, i64>(0)) {
            for id in ids.flatten() {
                let _ = log::record_user_title(conn, id);
            }
        }
    }
    if let Ok(mut stmt) = conn.prepare(
        "SELECT we.id, t.type, t.tmdb_id, we.watched_at, we.rating, we.notes, we.is_rewatch
         FROM watch_entries we
         JOIN user_titles ut ON ut.id = we.user_title_id
         JOIN titles t ON t.id = ut.title_id
         WHERE t.tmdb_id IS NOT NULL ORDER BY we.id",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<f64>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, i64>(6)?,
            ))
        }) {
            for (id, type_field, tmdb_id, watched_at, rating, notes, is_rewatch) in rows.flatten() {
                let Some(tmdb_id) = tmdb_id else { continue; };
                // Колонки: id, type, tmdb_id, watched_at, rating, notes, is_rewatch
                let _ = id;
                let key = format!("{}:{}|{}|{}", type_field, tmdb_id, watched_at, is_rewatch);
                record_upsert_now(
                    "watch_entry",
                    &key,
                    json!({
                        "type": type_field,
                        "tmdb_id": tmdb_id,
                        "watched_at": watched_at,
                        "rating": rating,
                        "notes": notes,
                        "is_rewatch": is_rewatch != 0,
                    }),
                );
            }
        }
    }
    if let Ok(mut stmt) = conn.prepare(
        "SELECT t.type, t.tmdb_id, s.tmdb_season_number, e.tmdb_episode_number, ue.watched_at
         FROM user_episodes ue
         JOIN episodes e ON e.id = ue.episode_id
         JOIN seasons s ON s.id = e.season_id
         JOIN titles t ON t.id = s.title_id
         WHERE t.tmdb_id IS NOT NULL",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
            ))
        }) {
            for (type_field, tmdb_id, season, episode, watched_at) in rows.flatten() {
                let key = format!("{}:{}|{}|{}", type_field, tmdb_id, season, episode);
                record_upsert_now(
                    "user_episode",
                    &key,
                    json!({
                        "type": type_field,
                        "tmdb_id": tmdb_id,
                        "season": season,
                        "episode": episode,
                        "watched_at": watched_at,
                    }),
                );
            }
        }
    }
    if let Ok(mut stmt) = conn.prepare(
        "SELECT a.code, ua.unlocked_at FROM user_achievements ua
         JOIN achievements a ON a.id = ua.achievement_id",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            for (code, unlocked_at) in rows.flatten() {
                record_upsert_now(
                    "user_achievement",
                    &format!("achievement:{}", code),
                    json!({ "code": code, "unlocked_at": unlocked_at }),
                );
            }
        }
    }
    if let Ok(mut stmt) = conn.prepare("SELECT id, uuid, name, description FROM collections ORDER BY id") {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        }) {
            for (id, uuid, name, description) in rows.flatten() {
                let Some(uuid) = uuid else { continue; };
                let _ = id;
                record_upsert_now(
                    "collection",
                    &format!("collection:{}", uuid),
                    json!({ "uuid": uuid, "name": name, "description": description }),
                );
            }
        }
    }
    if let Ok(mut stmt) = conn.prepare(
        "SELECT c.uuid, t.type, t.tmdb_id FROM collection_items ci
         JOIN collections c ON c.id = ci.collection_id
         JOIN user_titles ut ON ut.id = ci.user_title_id
         JOIN titles t ON t.id = ut.title_id
         WHERE c.uuid IS NOT NULL AND t.tmdb_id IS NOT NULL",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        }) {
            for (uuid, type_field, tmdb_id) in rows.flatten() {
                let title_key = format!("{}:{}", type_field, tmdb_id);
                record_upsert_now(
                    "collection_item",
                    &format!("collection_item:{}|{}", uuid, title_key),
                    json!({ "collection_uuid": uuid, "title_key": title_key }),
                );
            }
        }
    }
}
