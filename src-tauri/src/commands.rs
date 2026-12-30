use crate::db::Database;
use crate::models::*;
use crate::achievements::{award_xp_once, add_watch_minutes, check_achievements_internal, calculate_level, xp_threshold_for_level, rank_name_for_level};
use crate::sync::log;
use tauri::State;
use std::sync::Arc;

#[tauri::command]
pub fn get_profile(db: State<'_, Arc<Database>>) -> Result<UserProfile, String> {
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    let (username, avatar_path, remote_id, xp, total_watch_minutes, created_at) = conn.query_row("SELECT username, avatar_path, remote_id, xp, total_watch_minutes, created_at FROM user_profile WHERE id = 1", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))).map_err(|e| e.to_string())?;
    let level = calculate_level(xp);
    // calculate_level возвращает уровень, для которого xp < threshold(level).
    // Значит текущий уровень начинается на threshold(level - 1), а следующий
    // порог — это threshold(level) (а не level + 1).
    let current_threshold = if level <= 1 { 0 } else { xp_threshold_for_level(level - 1) };
    let next_threshold = xp_threshold_for_level(level);
    let xp_in_current_level = (xp - current_threshold).max(0);
    let xp_to_next_level = (next_threshold - xp).max(0);
    Ok(UserProfile { username, avatar_path, remote_id, level, xp, total_watch_minutes, created_at, xp_to_next_level, xp_in_current_level, rank_name: rank_name_for_level(level).to_string() })
}

#[tauri::command]
pub fn update_profile(db: State<'_, Arc<Database>>, username: Option<String>, avatar_path: Option<String>) -> Result<(), String> {
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    if let Some(name) = username { conn.execute("UPDATE user_profile SET username = ?1, updated_at = datetime('now') WHERE id = 1", [name]).map_err(|e| e.to_string())?; }
    if let Some(path) = avatar_path { conn.execute("UPDATE user_profile SET avatar_path = ?1, updated_at = datetime('now') WHERE id = 1", [path]).map_err(|e| e.to_string())?; }
    let _ = log::record_profile(&conn);
    Ok(())
}

#[tauri::command]
pub fn reset_all_data(db: State<'_, Arc<Database>>) -> Result<(), String> {
    let mut guard = db.conn.lock().map_err(|e| e.to_string())?;
    let conn = guard.transaction().map_err(|e| e.to_string())?;

    // Пишем удаления в sync-log, иначе после очистки данные вернутся
    // с другого устройства при следующей синхронизации.
    record_all_user_data_deletions(&conn);

    conn.execute_batch("DELETE FROM user_episodes; DELETE FROM episodes; DELETE FROM seasons; DELETE FROM user_showcase; DELETE FROM user_achievements; DELETE FROM user_ribbons; DELETE FROM watch_entries; DELETE FROM collection_items; DELETE FROM collections; DELETE FROM user_titles; DELETE FROM titles; DELETE FROM xp_events; UPDATE user_profile SET xp = 0, level = 1, total_watch_minutes = 0, avatar_path = NULL, updated_at = datetime('now') WHERE id = 1;").map_err(|e| e.to_string())?;
    let _ = log::record_profile(&conn);
    conn.commit().map_err(|e| e.to_string())?;
    Ok(())
}

/// Записывает в sync-log удаление всех пользовательских сущностей.
/// Нужно перед reset/import, чтобы очистка/замена библиотеки доехала
/// до других устройств, а не только локально.
pub(crate) fn record_all_user_data_deletions(conn: &rusqlite::Connection) {
    let now: String = conn
        .query_row("SELECT datetime('now')", [], |r| r.get(0))
        .unwrap_or_default();

    let user_title_keys: Vec<String> = conn
        .prepare("SELECT t.type, t.tmdb_id FROM user_titles ut JOIN titles t ON t.id = ut.title_id WHERE t.tmdb_id IS NOT NULL")
        .and_then(|mut stmt| {
            let rows = stmt.query_map([], |r| Ok(format!("{}:{}", r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            rows.collect::<Result<Vec<_>, _>>()
        })
        .unwrap_or_default();
    for key in user_title_keys {
        let _ = log::record_change(conn, "user_title", &key, "delete", None, &now);
    }

    let episode_keys: Vec<String> = conn
        .prepare("SELECT t.type, t.tmdb_id, s.tmdb_season_number, e.tmdb_episode_number FROM user_episodes ue JOIN episodes e ON e.id = ue.episode_id JOIN seasons s ON s.id = e.season_id JOIN titles t ON t.id = s.title_id WHERE t.tmdb_id IS NOT NULL")
        .and_then(|mut stmt| {
            let rows = stmt.query_map([], |r| Ok(format!(
                "{}:{}|{}|{}",
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            )))?;
            rows.collect::<Result<Vec<_>, _>>()
        })
        .unwrap_or_default();
    for key in episode_keys {
        let _ = log::record_change(conn, "user_episode", &key, "delete", None, &now);
    }

    let collection_uuids: Vec<String> = conn
        .prepare("SELECT uuid FROM collections WHERE uuid IS NOT NULL")
        .and_then(|mut stmt| {
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()
        })
        .unwrap_or_default();
    for uuid in collection_uuids {
        let _ = log::record_change(conn, "collection", &format!("collection:{}", uuid), "delete", None, &now);
    }

    let achievement_codes: Vec<String> = conn
        .prepare("SELECT a.code FROM user_achievements ua JOIN achievements a ON a.id = ua.achievement_id")
        .and_then(|mut stmt| {
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()
        })
        .unwrap_or_default();
    for code in achievement_codes {
        let _ = log::record_change(conn, "user_achievement", &format!("achievement:{}", code), "delete", None, &now);
    }
}

#[tauri::command]
pub fn get_library(db: State<'_, Arc<Database>>, content_type: String) -> Result<Vec<Title>, String> {
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    let mut stmt = conn.prepare("SELECT t.id, t.tmdb_id, t.title, t.type, t.year, t.poster_path, ut.status, ut.rating, ut.added_at FROM titles t JOIN user_titles ut ON ut.title_id = t.id WHERE t.type = ?1 ORDER BY ut.added_at DESC").map_err(|e| e.to_string())?;
    let titles = stmt.query_map([content_type], |row| Ok(Title { id: row.get(0)?, tmdb_id: row.get(1)?, title: row.get(2)?, type_field: row.get(3)?, year: row.get(4)?, poster_path: row.get(5)?, status: row.get(6)?, rating: row.get(7)?, added_at: row.get(8)? })).map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    Ok(titles)
}

#[tauri::command]
pub fn search_local_library(db: State<'_, Arc<Database>>, query: String, content_type: Option<String>) -> Result<Vec<Title>, String> {
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    let pattern = format!("%{}%", query);
    let (sql, params_vec): (&str, Vec<Box<dyn rusqlite::ToSql>>) = match content_type {
        Some(ref ct) if !ct.is_empty() && ct != "multi" => ("SELECT t.id, t.tmdb_id, t.title, t.type, t.year, t.poster_path, ut.status, ut.rating, ut.added_at FROM titles t JOIN user_titles ut ON ut.title_id = t.id WHERE t.type = ?1 AND t.title LIKE ?2 COLLATE NOCASE ORDER BY ut.added_at DESC LIMIT 50", vec![Box::new(ct.clone()), Box::new(pattern)]),
        _ => ("SELECT t.id, t.tmdb_id, t.title, t.type, t.year, t.poster_path, ut.status, ut.rating, ut.added_at FROM titles t JOIN user_titles ut ON ut.title_id = t.id WHERE t.title LIKE ?1 COLLATE NOCASE ORDER BY ut.added_at DESC LIMIT 50", vec![Box::new(pattern)]),
    };
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let params_refs: Vec<&dyn rusqlite::ToSql> = params_vec.iter().map(|p| p.as_ref()).collect();
    let titles = stmt.query_map(params_refs.as_slice(), |row| Ok(Title { id: row.get(0)?, tmdb_id: row.get(1)?, title: row.get(2)?, type_field: row.get(3)?, year: row.get(4)?, poster_path: row.get(5)?, status: row.get(6)?, rating: row.get(7)?, added_at: row.get(8)? })).map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    Ok(titles)
}

#[tauri::command]
pub fn get_achievements(db: State<'_, Arc<Database>>) -> Result<Vec<Achievement>, String> {
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    let mut stmt = conn.prepare("SELECT a.id, a.code, a.category, a.icon, a.xp_reward, a.scope, a.tier, a.is_secret, a.title_key, a.description_key, ua.unlocked_at FROM achievements a LEFT JOIN user_achievements ua ON ua.achievement_id = a.id ORDER BY ua.unlocked_at DESC NULLS LAST, a.id ASC").map_err(|e| e.to_string())?;
    let achievements = stmt.query_map([], |row| {
        let unlocked_at: Option<String> = row.get(10)?;
        Ok(Achievement { id: row.get(0)?, code: row.get(1)?, category: row.get(2)?, icon: row.get(3)?, xp_reward: row.get(4)?, scope: row.get(5)?, tier: row.get(6)?, is_secret: row.get::<_, i64>(7)? != 0, title_key: row.get(8)?, description_key: row.get(9)?, unlocked: unlocked_at.is_some(), unlocked_at })
    }).map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    Ok(achievements)
}

#[tauri::command]
pub fn get_user_title_data(db: State<'_, Arc<Database>>, tmdb_id: i64, type_field: String) -> Result<UserTitleData, String> {
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    let result = conn.query_row(
        "SELECT ut.id, ut.status, ut.rating, ut.notes, ut.added_at FROM user_titles ut JOIN titles t ON t.id = ut.title_id WHERE t.tmdb_id = ?1 AND t.type = ?2 LIMIT 1",
        rusqlite::params![tmdb_id, type_field],
        |row| Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<f64>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, String>(4)?,
        ))
    ).ok();

    match result {
        Some((user_title_id, status, rating, notes, added_at)) => {
            let rewatch_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM watch_entries WHERE user_title_id = ?1 AND is_rewatch = 1",
                [user_title_id],
                |r| r.get(0),
            ).unwrap_or(0);
            Ok(UserTitleData {
                user_title_id: Some(user_title_id),
                status: Some(status),
                rating,
                notes,
                added_at: Some(added_at),
                rewatch_count,
            })
        }
        None => Ok(UserTitleData {
            user_title_id: None,
            status: None,
            rating: None,
            notes: None,
            added_at: None,
            rewatch_count: 0,
        }),
    }
}

#[tauri::command]
pub fn update_rating(db: State<'_, Arc<Database>>, user_title_id: i64, rating: Option<f64>) -> Result<Vec<Achievement>, String> {
    if let Some(r) = rating {
        if !(0.5..=10.0).contains(&r) {
            return Err("Rating must be between 0.5 and 10.0".to_string());
        }
    }
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    conn.execute("UPDATE user_titles SET rating = ?1, updated_at = datetime('now') WHERE id = ?2", rusqlite::params![rating, user_title_id]).map_err(|e| e.to_string())?;
    let _ = log::record_user_title(&conn, user_title_id);
    let _ = log::record_profile(&conn);
    check_achievements_internal(&conn)
}

#[tauri::command]
pub fn add_to_library(db: State<'_, Arc<Database>>, payload: AddToLibraryPayload) -> Result<Vec<Achievement>, String> {
    let mut guard = db.conn.lock().map_err(|e| e.to_string())?;
    let conn = guard.transaction().map_err(|e| e.to_string())?;

    // Ищем только по стабильному внешнему ID и типу. Название зависит от
    // локали, поэтому его нельзя включать в ключ поиска — иначе после смены
    // языка в библиотеке появляются дубли одного и того же тайтла.
    let existing: Option<i64> = conn.query_row(
        "SELECT id FROM titles WHERE tmdb_id = ?1 AND type = ?2 ORDER BY id LIMIT 1",
        rusqlite::params![payload.tmdb_id, payload.type_field],
        |row| row.get(0),
    ).ok();

    let cast_json = serde_json::to_string(&payload.cast_ids.clone().unwrap_or_default()).unwrap_or_else(|_| "[]".to_string());
    let dir_json = serde_json::to_string(&payload.director_ids.clone().unwrap_or_default()).unwrap_or_else(|_| "[]".to_string());
    let producer_json = serde_json::to_string(&payload.producer_ids.clone().unwrap_or_default()).unwrap_or_else(|_| "[]".to_string());
    let company_json = serde_json::to_string(&payload.production_company_ids.clone().unwrap_or_default()).unwrap_or_else(|_| "[]".to_string());
    let keyword_json = serde_json::to_string(&payload.keyword_ids.clone().unwrap_or_default()).unwrap_or_else(|_| "[]".to_string());

    // Не сохраняем data URL в poster_path — только нормальные пути/URL
    let poster_path_clean: Option<String> = payload.poster_path.as_ref().and_then(|p| {
        if p.starts_with("data:") { None }
        else if p.starts_with("//") { Some(format!("https:{}", p)) }
        else { Some(p.clone()) }
    });

    let title_id = match existing {
        Some(id) => {
            conn.execute(
                "UPDATE titles SET
                    title = ?1,
                    original_title = COALESCE(?2, original_title),
                    year = COALESCE(?3, year),
                    poster_path = COALESCE(?4, poster_path),
                    overview = COALESCE(?5, overview),
                    imdb_rating = COALESCE(?6, imdb_rating),
                    runtime = COALESCE(?7, runtime),
                    language = COALESCE(?8, language)
                 WHERE id = ?9",
                rusqlite::params![
                    payload.title,
                    payload.original_title,
                    payload.year,
                    poster_path_clean,
                    payload.overview,
                    payload.imdb_rating,
                    payload.runtime,
                    payload.locale,
                    id,
                ],
            ).map_err(|e| e.to_string())?;
            conn.execute("INSERT INTO title_metadata (title_id, cast_ids, director_ids, runtime, release_year, collection_id, producer_ids, production_company_ids, keyword_ids) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) ON CONFLICT(title_id) DO UPDATE SET cast_ids = excluded.cast_ids, director_ids = excluded.director_ids, runtime = excluded.runtime, release_year = excluded.release_year, collection_id = COALESCE(excluded.collection_id, title_metadata.collection_id), producer_ids = excluded.producer_ids, production_company_ids = excluded.production_company_ids, keyword_ids = excluded.keyword_ids", rusqlite::params![id, cast_json, dir_json, payload.runtime, payload.year, payload.collection_id, producer_json, company_json, keyword_json]).map_err(|e| e.to_string())?;
            id
        }
        None => {
            let locale = payload.locale.clone().unwrap_or_else(|| "ru".to_string());
            conn.execute("INSERT INTO titles (tmdb_id, type, title, original_title, year, poster_path, overview, imdb_rating, runtime, language) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)", rusqlite::params![payload.tmdb_id, payload.type_field, payload.title, payload.original_title, payload.year, poster_path_clean, payload.overview, payload.imdb_rating, payload.runtime, locale]).map_err(|e| e.to_string())?;
            let new_id = conn.last_insert_rowid();
            conn.execute("INSERT INTO title_metadata (title_id, cast_ids, director_ids, runtime, release_year, collection_id, producer_ids, production_company_ids, keyword_ids) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)", rusqlite::params![new_id, cast_json, dir_json, payload.runtime, payload.year, payload.collection_id, producer_json, company_json, keyword_json]).map_err(|e| e.to_string())?;
            new_id
        }
    };

    let already: Option<i64> = conn.query_row("SELECT id FROM user_titles WHERE title_id = ?1", [title_id], |row| row.get(0)).ok();
    let completion_xp = match payload.type_field.as_str() { "movie" => 15, "tv" => 40, "anime" => 25, _ => 15 };
    let minutes_delta = if payload.type_field == "movie" { payload.runtime.unwrap_or(0) } else { 0 };

    let user_title_id = if let Some(user_title_id) = already {
        let old_status: String = conn.query_row("SELECT status FROM user_titles WHERE id = ?1", [user_title_id], |row| row.get(0)).map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE user_titles SET
                status = ?1,
                started_at = CASE WHEN ?1 = 'watching' AND started_at IS NULL THEN datetime('now') ELSE started_at END,
                completed_at = CASE WHEN ?1 = 'completed' THEN COALESCE(completed_at, datetime('now')) ELSE NULL END,
                updated_at = datetime('now')
             WHERE id = ?2",
            rusqlite::params![payload.status, user_title_id],
        ).map_err(|e| e.to_string())?;
        if old_status != "completed" && payload.status == "completed" {
            // XP и запись дневника выдаются один раз на этот user_title:
            // цикл completed → watching → completed больше не накручивает очки.
            let first_completion = award_xp_once(&conn, &format!("title_completed:{}", user_title_id), completion_xp)?;
            if first_completion {
                add_watch_minutes(&conn, minutes_delta)?;
                conn.execute("INSERT INTO watch_entries (user_title_id, watched_at, is_rewatch) VALUES (?1, datetime('now'), 0)", [user_title_id]).map_err(|e| e.to_string())?;
            }
        }
        user_title_id
    } else {
        conn.execute(
            "INSERT INTO user_titles (title_id, status, started_at, completed_at)
             VALUES (?1, ?2,
                     CASE WHEN ?2 IN ('watching', 'completed') THEN datetime('now') ELSE NULL END,
                     CASE WHEN ?2 = 'completed' THEN datetime('now') ELSE NULL END)",
            rusqlite::params![title_id, payload.status],
        ).map_err(|e| e.to_string())?;
        let new_id = conn.last_insert_rowid();
        if payload.status == "completed" {
            award_xp_once(&conn, &format!("title_completed:{}", new_id), completion_xp)?;
            add_watch_minutes(&conn, minutes_delta)?;
            conn.execute("INSERT INTO watch_entries (user_title_id, watched_at, is_rewatch) VALUES (?1, datetime('now'), 0)", [new_id]).map_err(|e| e.to_string())?;
        } else {
            let add_xp = match payload.status.as_str() { "watching" => 5, "planned" => 1, _ => 0 };
            if add_xp > 0 {
                award_xp_once(&conn, &format!("title_added:{}", new_id), add_xp)?;
            }
        }
        new_id
    };

    let _ = log::record_title(&conn, title_id);
    let _ = log::record_title_metadata(&conn, title_id);
    let _ = log::record_user_title(&conn, user_title_id);
    let _ = log::record_profile(&conn);

    let unlocked = check_achievements_internal(&conn)?;
    conn.commit().map_err(|e| e.to_string())?;
    Ok(unlocked)
}

#[tauri::command]
pub async fn search_movies(query: String, media_type: String, api_key: Option<String>, locale: String) -> Result<Vec<crate::tmdb::MovieSearchItem>, String> {
    crate::tmdb::search_movies(&query, &media_type, api_key, &locale).await
}

#[tauri::command]
pub async fn get_title_details(tmdb_id: i64, media_type: String, api_key: Option<String>, locale: String) -> Result<crate::tmdb::TitleDetails, String> {
    crate::tmdb::get_title_details(tmdb_id, &media_type, api_key, &locale).await
}

#[tauri::command]
pub fn set_avatar(app: tauri::AppHandle, db: State<'_, Arc<Database>>, image_data: String) -> Result<String, String> {
    use base64::{Engine as _, engine::general_purpose};
    use std::fs;
    use tauri::Manager;

    let bytes = general_purpose::STANDARD.decode(&image_data)
        .map_err(|e| format!("Base64 decode error: {}", e))?;

    let app_dir = app.path().app_local_data_dir().map_err(|e| e.to_string())?;
    let avatars_dir = app_dir.join("avatars");
    fs::create_dir_all(&avatars_dir).map_err(|e| e.to_string())?;

    let dest = avatars_dir.join("avatar.png");
    fs::write(&dest, &bytes).map_err(|e| format!("Write error: {}", e))?;

    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE user_profile SET avatar_path = ?1, updated_at = datetime('now') WHERE id = 1",
        [dest.to_string_lossy().to_string()]
    ).map_err(|e| e.to_string())?;
    let _ = log::record_profile(&conn);

    Ok(dest.to_string_lossy().to_string())
}

#[tauri::command]
pub async fn refresh_metadata(
    db: State<'_, Arc<Database>>,
    api_key: Option<String>,
    locale: String,
) -> Result<usize, String> {
    let titles: Vec<(i64, i64, String)> = {
        let conn = db.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn.prepare("SELECT id, tmdb_id, type FROM titles WHERE tmdb_id IS NOT NULL AND type != 'anime'").map_err(|e| e.to_string())?;
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };

    let mut updated = 0;

    for (title_id, tmdb_id, type_field) in titles {
        if let Ok(details) = crate::tmdb::get_title_details(tmdb_id, &type_field, api_key.clone(), &locale).await {
            let cast_json = serde_json::to_string(&details.cast_ids).unwrap_or_else(|_| "[]".to_string());
            let dir_json = serde_json::to_string(&details.director_ids).unwrap_or_else(|_| "[]".to_string());
            let producer_json = serde_json::to_string(&details.producer_ids).unwrap_or_else(|_| "[]".to_string());
            let company_json = serde_json::to_string(&details.production_company_ids).unwrap_or_else(|_| "[]".to_string());
            let keyword_json = serde_json::to_string(&details.keyword_ids).unwrap_or_else(|_| "[]".to_string());

            let conn = db.conn.lock().map_err(|e| e.to_string())?;
            conn.execute(
                "INSERT INTO title_metadata (title_id, cast_ids, director_ids, runtime, release_year, collection_id, producer_ids, production_company_ids, keyword_ids)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(title_id) DO UPDATE SET
                    cast_ids = excluded.cast_ids,
                    director_ids = excluded.director_ids,
                    runtime = excluded.runtime,
                    release_year = excluded.release_year,
                    collection_id = COALESCE(excluded.collection_id, title_metadata.collection_id),
                    producer_ids = excluded.producer_ids,
                    production_company_ids = excluded.production_company_ids,
                    keyword_ids = excluded.keyword_ids",
                rusqlite::params![title_id, cast_json, dir_json, details.runtime, details.year, details.collection_id, producer_json, company_json, keyword_json]
            ).map_err(|e| e.to_string())?;
            updated += 1;
        }
    }

    Ok(updated)
}

#[tauri::command]
pub async fn refresh_titles_language(
    db: State<'_, Arc<Database>>,
    api_key: Option<String>,
    locale: String,
) -> Result<usize, String> {
    let titles: Vec<(i64, i64, String)> = {
        let conn = db.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn.prepare("SELECT id, tmdb_id, type FROM titles WHERE tmdb_id IS NOT NULL AND type != 'anime'").map_err(|e| e.to_string())?;
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };

    let mut updated = 0;

    for (title_id, tmdb_id, type_field) in titles {
        if let Ok(details) = crate::tmdb::get_title_details(tmdb_id, &type_field, api_key.clone(), &locale).await {
            let conn = db.conn.lock().map_err(|e| e.to_string())?;
            let poster_path = details.poster_url.map(|p| p.replace("https://image.tmdb.org/t/p/w500", ""));
            conn.execute(
                "UPDATE titles SET title = ?1, overview = ?2, poster_path = ?3, language = ?4 WHERE id = ?5",
                rusqlite::params![details.title, details.overview, poster_path, locale, title_id]
            ).map_err(|e| e.to_string())?;
            updated += 1;
        }
    }

    Ok(updated)
}

#[tauri::command]
pub async fn ensure_title_language(
    db: State<'_, Arc<Database>>,
    tmdb_id: i64,
    type_field: String,
    api_key: Option<String>,
    locale: String,
) -> Result<crate::tmdb::TitleDetails, String> {
    // Аниме хранит MAL ID в titles.tmdb_id и НЕ живёт в TMDB. Если сюда
    // случайно пришёл type=anime, запрос movie/{mal_id} перезаписал бы
    // карточку аниме случайным фильмом.
    if type_field == "anime" {
        return Err("Anime pages must use /anime/<mal_id>".to_string());
    }
    let details = crate::tmdb::get_title_details(tmdb_id, &type_field, api_key, &locale).await?;

    {
        let conn = db.conn.lock().map_err(|e| e.to_string())?;
        let poster_path = details.poster_url.clone().map(|p| p.replace("https://image.tmdb.org/t/p/w500", ""));
        conn.execute(
            "UPDATE titles SET title = ?1, overview = ?2, poster_path = ?3, language = ?4 WHERE tmdb_id = ?5 AND type = ?6",
            rusqlite::params![details.title, details.overview, poster_path, locale, tmdb_id, type_field]
        ).map_err(|e| e.to_string())?;
    }

    Ok(details)
}

// ==========================================
// SHIKIMORI / ANILIST / BANGUMI (АНИМЕ)
// ==========================================

#[tauri::command]
pub async fn search_anime(query: String, locale: String) -> Result<Vec<crate::shikimori::ShikiSearchItem>, String> {
    if locale == "zh-CN" {
        return search_anime_bangumi(query).await;
    }

    match crate::shikimori::search_anime(&query, 20, &locale).await {
        Ok(mut results) if !results.is_empty() => {
            if locale != "ru" {
                for item in results.iter_mut().take(10) {
                    if let Some(en_desc) = crate::anilist::get_description_by_mal_id(item.mal_id).await {
                        item.description = Some(en_desc);
                    }
                }
            }
            return Ok(results);
        }
        _ => {}
    }

    let anilist_results = crate::anilist::search_anime(&query, 1, 20).await.unwrap_or_default();
    Ok(anilist_results.into_iter().map(|a| {
        crate::shikimori::ShikiSearchItem {
            mal_id: a.id_mal.unwrap_or(a.anilist_id),
            title: a.title,
            title_original: a.title_romaji,
            description: a.description,
            cover_url: a.cover_url,
            episodes: a.episodes,
            average_score: a.average_score.map(|s| s as f64 / 10.0),
            format: a.format,
            year: a.year,
        }
    }).collect())
}

async fn search_anime_bangumi(query: String) -> Result<Vec<crate::shikimori::ShikiSearchItem>, String> {
    let items = crate::bangumi::search_anime(&query, 20).await?;

    if items.is_empty() {
        return Ok(vec![]);
    }

    let mut set = tokio::task::JoinSet::new();
    for (idx, item) in items.iter().enumerate() {
        let title = item.title_original.clone().unwrap_or_else(|| item.title.clone());
        let bangumi_id = item.bangumi_id;
        set.spawn(async move {
            let mal_id = crate::bangumi::find_mal_id(bangumi_id, &title).await;
            (idx, mal_id)
        });
    }

    let mut mal_ids: Vec<Option<i64>> = vec![None; items.len()];
    while let Some(joined) = set.join_next().await {
        if let Ok((idx, mal_id)) = joined {
            mal_ids[idx] = mal_id;
        }
    }

    let mut mapped = Vec::new();
let mut seen = std::collections::HashSet::new();

for (item, mal_id_opt) in items.into_iter().zip(mal_ids.into_iter()) {
    if let Some(mal_id) = mal_id_opt {
        // Пропускаем дубликаты по mal_id
        if !seen.insert(mal_id) {
            continue;
        }
        mapped.push(crate::shikimori::ShikiSearchItem {
            mal_id,
            title: item.title,
            title_original: item.title_original,
            description: item.description,
            cover_url: item.cover_url,
            episodes: item.episodes,
            // Bangumi rating.score уже в шкале 0–10 (как и у Shikimori/AniList),
            // делить его ещё раз на 10 нельзя.
            average_score: item.average_score,
            format: item.format,
            year: item.year,
        });
    }
}

Ok(mapped)
}

#[tauri::command]
pub async fn get_anime_details(
    db: State<'_, Arc<Database>>,
    mal_id: i64,
    locale: String,
) -> Result<crate::shikimori::ShikiAnimeDetails, String> {
    // Сначала читаем локальный кэш. Он нужен как fallback для оффлайна и
    // как источник локализованного (например, китайского) названия.
    let cached: Option<crate::shikimori::ShikiAnimeDetails> = {
        let conn = db.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT title, original_title, overview, poster_path, episodes_total,
                    anime_format, anime_status, studio, year, imdb_rating
             FROM titles WHERE tmdb_id = ?1 AND type = 'anime' LIMIT 1",
            [mal_id],
            |r| {
                let poster: Option<String> = r.get(3)?;
                let cover_url = poster.and_then(|p| {
                    if p.starts_with("data:") { None }
                    else if p.starts_with("//") { Some(format!("https:{}", p)) }
                    else if p.starts_with("http") { Some(p) }
                    else { Some(format!("https://image.tmdb.org/t/p/w500{}", p)) }
                });
                Ok(crate::shikimori::ShikiAnimeDetails {
                    mal_id,
                    title: r.get(0)?,
                    title_original: r.get(1)?,
                    description: r.get(2)?,
                    cover_url,
                    episodes: r.get(4)?,
                    duration: None,
                    average_score: r.get(9)?,
                    format: r.get(5)?,
                    status: r.get(6)?,
                    genres: vec![],
                    studio: r.get(7)?,
                    year: r.get(8)?,
                })
            },
        ).ok()
    };

    // Всегда пытаемся получить свежие данные: в БД нет жанров/длительности,
    // а кэш не знает о смене языка. При ошибке сети/API возвращаем кэш.
    let mut details = match crate::shikimori::get_anime_details(mal_id, &locale).await {
        Ok(mut fresh) => {
            if locale == "zh-CN" {
                if let Some(c) = &cached {
                    // Для китайской локали поиск идёт через Bangumi — сохраняем
                    // китайское название/описание, а оценку/жанры берём свежие.
                    fresh.title = c.title.clone();
                    if c.title_original.is_some() { fresh.title_original = c.title_original.clone(); }
                    if c.description.is_some() { fresh.description = c.description.clone(); }
                    if fresh.average_score.is_none() { fresh.average_score = c.average_score; }
                }
            }
            fresh
        }
        Err(e) => {
            if let Some(c) = cached {
                return Ok(c);
            }
            return Err(e);
        }
    };

    if let Some(c) = &details.cover_url {
        if c.starts_with("//") {
            details.cover_url = Some(format!("https:{}", c));
        }
    }

    if locale != "ru" {
        if let Some(en_desc) = crate::anilist::get_description_by_mal_id(mal_id).await {
            if locale != "zh-CN" {
                details.description = Some(en_desc);
            }
        }
    }

    Ok(details)
}

#[tauri::command]
pub async fn add_anime_to_library(
    db: State<'_, Arc<Database>>,
    payload: AddAnimePayload,
) -> Result<Vec<Achievement>, String> {
    let mal_id = payload.mal_id.ok_or_else(|| "mal_id обязателен".to_string())?;

    let mut guard = db.conn.lock().map_err(|e| e.to_string())?;
    let conn = guard.transaction().map_err(|e| e.to_string())?;

    let existing: Option<i64> = conn.query_row(
        "SELECT id FROM titles WHERE tmdb_id = ?1 AND type = 'anime'",
        [mal_id], |r| r.get(0)
    ).ok();

    // Не сохраняем data URL в poster_path
    let cover_clean: Option<String> = payload.cover_url.as_ref().and_then(|p| {
        if p.starts_with("data:") { None }
        else if p.starts_with("//") { Some(format!("https:{}", p)) }
        else { Some(p.clone()) }
    });

    let title_id = match existing {
        Some(id) => {
            conn.execute(
                "UPDATE titles SET
                    title = COALESCE(NULLIF(?1, ''), title),
                    original_title = COALESCE(?2, original_title),
                    overview = COALESCE(?3, overview),
                    poster_path = COALESCE(?4, poster_path),
                    episodes_total = COALESCE(?5, episodes_total),
                    anime_format = COALESCE(?6, anime_format),
                    studio = COALESCE(?7, studio),
                    year = COALESCE(?8, year),
                    imdb_rating = COALESCE(?9, imdb_rating)
                 WHERE id = ?10",
                rusqlite::params![
                    payload.title,
                    payload.title_original,
                    payload.description,
                    cover_clean,
                    payload.episodes,
                    payload.format,
                    payload.studio,
                    payload.year,
                    payload.average_score,
                    id,
                ],
            ).map_err(|e| e.to_string())?;
            id
        }
        None => {
            conn.execute(
                "INSERT INTO titles (tmdb_id, type, title, original_title, overview, poster_path, episodes_total, anime_format, studio, year, imdb_rating)
                 VALUES (?1, 'anime', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                rusqlite::params![
                    mal_id,
                    payload.title,
                    payload.title_original,
                    payload.description,
                    cover_clean,
                    payload.episodes,
                    payload.format,
                    payload.studio,
                    payload.year,
                    payload.average_score,
                ]
            ).map_err(|e| e.to_string())?;
            conn.last_insert_rowid()
        }
    };

    let already: Option<i64> = conn.query_row("SELECT id FROM user_titles WHERE title_id = ?1", [title_id], |r| r.get(0)).ok();

    let total_from_db: Option<i64> = conn.query_row(
        "SELECT episodes_total FROM titles WHERE id = ?1", [title_id], |r| r.get(0)
    ).ok().flatten();

    let watched = if payload.status == "completed" {
        total_from_db.or(payload.episodes).unwrap_or(0)
    } else {
        0
    };

    let anime_minutes = if payload.status == "completed" {
        watched * 24
    } else {
        0
    };

    if already.is_none() {
        conn.execute(
            "INSERT INTO user_titles (title_id, status, anime_episodes_watched, started_at, completed_at)
             VALUES (?1, ?2, ?3,
                     CASE WHEN ?2 IN ('watching', 'completed') THEN datetime('now') ELSE NULL END,
                     CASE WHEN ?2 = 'completed' THEN datetime('now') ELSE NULL END)",
            rusqlite::params![title_id, payload.status, watched]
        ).map_err(|e| e.to_string())?;
        let new_id = conn.last_insert_rowid();
        if payload.status == "completed" {
            award_xp_once(&conn, &format!("title_completed:{}", new_id), 25)?;
            add_watch_minutes(&conn, anime_minutes)?;
            conn.execute(
                "INSERT INTO watch_entries (user_title_id, watched_at, is_rewatch) VALUES (?1, datetime('now'), 0)",
                [new_id]
            ).map_err(|e| e.to_string())?;
        } else {
            let add_xp = match payload.status.as_str() { "watching" => 5, "planned" => 1, _ => 0 };
            if add_xp > 0 {
                award_xp_once(&conn, &format!("title_added:{}", new_id), add_xp)?;
            }
        }
    } else {
        let user_title_id = already.unwrap();
        let old_status: String = conn.query_row("SELECT status FROM user_titles WHERE id = ?1", [user_title_id], |r| r.get(0)).map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE user_titles
             SET status = ?1,
                 anime_episodes_watched = CASE WHEN ?2 > anime_episodes_watched THEN ?2 ELSE anime_episodes_watched END,
                 started_at = CASE WHEN ?1 = 'watching' AND started_at IS NULL THEN datetime('now') ELSE started_at END,
                 completed_at = CASE WHEN ?1 = 'completed' THEN COALESCE(completed_at, datetime('now')) ELSE NULL END,
                 updated_at = datetime('now')
             WHERE title_id = ?3",
            rusqlite::params![payload.status, watched, title_id]
        ).map_err(|e| e.to_string())?;
        if old_status != "completed" && payload.status == "completed" {
            let first_completion = award_xp_once(&conn, &format!("title_completed:{}", user_title_id), 25)?;
            if first_completion {
                add_watch_minutes(&conn, anime_minutes)?;
                conn.execute(
                    "INSERT INTO watch_entries (user_title_id, watched_at, is_rewatch) VALUES (?1, datetime('now'), 0)",
                    [user_title_id]
                ).map_err(|e| e.to_string())?;
            }
        }
    }

    let _ = log::record_title(&conn, title_id);
    if let Ok(ut_id) = conn.query_row(
        "SELECT id FROM user_titles WHERE title_id = ?1",
        [title_id],
        |r| r.get::<_, i64>(0),
    ) {
        let _ = log::record_user_title(&conn, ut_id);
    }
    let _ = log::record_profile(&conn);

    let unlocked = check_achievements_internal(&conn)?;
    conn.commit().map_err(|e| e.to_string())?;
    Ok(unlocked)
}

#[tauri::command]
pub fn get_anime_progress(db: State<'_, Arc<Database>>, mal_id: i64) -> Result<i64, String> {
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    let result: Option<i64> = conn.query_row(
        "SELECT ut.anime_episodes_watched
         FROM user_titles ut
         JOIN titles t ON t.id = ut.title_id
         WHERE t.tmdb_id = ?1 AND t.type = 'anime'
         LIMIT 1",
        [mal_id], |r| r.get(0)
    ).ok();
    Ok(result.unwrap_or(0))
}

#[tauri::command]
pub fn update_anime_progress(
    db: State<'_, Arc<Database>>,
    mal_id: i64,
    watched: i64,
) -> Result<Vec<Achievement>, String> {
    let mut guard = db.conn.lock().map_err(|e| e.to_string())?;
    let conn = guard.transaction().map_err(|e| e.to_string())?;

    let (title_id, episodes_total): (i64, Option<i64>) = conn.query_row(
        "SELECT id, episodes_total FROM titles WHERE tmdb_id = ?1 AND type = 'anime' LIMIT 1",
        [mal_id], |r| Ok((r.get(0)?, r.get(1)?))
    ).map_err(|_| "Аниме не найдено в базе".to_string())?;

    let old_watched: Option<i64> = conn.query_row(
        "SELECT anime_episodes_watched FROM user_titles WHERE title_id = ?1",
        [title_id], |r| r.get(0)
    ).ok();

    let old_watched = old_watched.unwrap_or(0);

    if old_watched == 0 {
        conn.execute(
            "INSERT OR IGNORE INTO user_titles (title_id, status, anime_episodes_watched) VALUES (?1, 'watching', 0)",
            [title_id]
        ).map_err(|e| e.to_string())?;
    }

    // Валидация на бэкенде: нельзя уйти в минус или за пределы известного
    // числа серий, даже если фронтенд прислал такое значение.
    let mut watched = watched.max(0);
    if let Some(total) = episodes_total {
        if total > 0 {
            watched = watched.min(total);
        }
    }

    let user_title_id: i64 = conn.query_row(
        "SELECT id FROM user_titles WHERE title_id = ?1",
        [title_id],
        |r| r.get(0),
    ).map_err(|e| e.to_string())?;
    let old_status: String = conn.query_row(
        "SELECT status FROM user_titles WHERE id = ?1",
        [user_title_id],
        |r| r.get(0),
    ).map_err(|e| e.to_string())?;

    let new_eps = (watched - old_watched).max(0);

    // XP начисляется один раз за каждую конкретную серию, а не за каждую
    // разницу old → new. Снял и снова поставил серию — награды не будет.
    if new_eps > 0 {
        for episode_no in (old_watched + 1)..=watched {
            let key = format!("anime_episode:{}:{}", mal_id, episode_no);
            if award_xp_once(&conn, &key, 2)? {
                add_watch_minutes(&conn, 24)?;
            }
        }
    }

    conn.execute(
        "UPDATE user_titles SET anime_episodes_watched = ?1,
            started_at = CASE WHEN started_at IS NULL AND ?1 > 0 THEN datetime('now') ELSE started_at END,
            updated_at = datetime('now')
         WHERE id = ?2",
        rusqlite::params![watched, user_title_id]
    ).map_err(|e| e.to_string())?;

    let mut completed_now = false;
    if let Some(total) = episodes_total {
        if total > 0 && watched >= total {
            if old_status != "completed" {
                completed_now = true;
            }
            conn.execute(
                "UPDATE user_titles SET status = 'completed',
                    completed_at = COALESCE(completed_at, datetime('now')),
                    updated_at = datetime('now')
                 WHERE id = ?1",
                [user_title_id]
            ).map_err(|e| e.to_string())?;
        } else {
            let status = if watched > 0 { "watching" } else { "planned" };
            conn.execute(
                "UPDATE user_titles SET status = ?1, completed_at = NULL, updated_at = datetime('now') WHERE id = ?2",
                rusqlite::params![status, user_title_id]
            ).map_err(|e| e.to_string())?;
        }
    }

    if completed_now {
        award_xp_once(&conn, &format!("title_completed:{}", user_title_id), 25)?;
    }

    let _ = log::record_user_title(&conn, user_title_id);
    let _ = log::record_profile(&conn);

    let unlocked = check_achievements_internal(&conn)?;
    conn.commit().map_err(|e| e.to_string())?;
    Ok(unlocked)
}

#[tauri::command]
pub fn export_data(db: State<'_, Arc<Database>>) -> Result<String, String> {
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    crate::backup::export_data(&conn)
}

#[tauri::command]
pub fn import_data(db: State<'_, Arc<Database>>, json_str: String) -> Result<(), String> {
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    crate::backup::import_data(&conn, &json_str)
}

#[tauri::command]
pub fn update_title_notes(db: State<'_, Arc<Database>>, user_title_id: i64, notes: Option<String>) -> Result<(), String> {
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    conn.execute(
        "UPDATE user_titles SET notes = ?1, updated_at = datetime('now') WHERE id = ?2",
        rusqlite::params![notes, user_title_id]
    ).map_err(|e| e.to_string())?;
    let _ = log::record_user_title(&conn, user_title_id);
    Ok(())
}

// ==========================================
// СТАТИСТИКА
// ==========================================

#[tauri::command]
pub fn get_stats(db: State<'_, Arc<Database>>) -> Result<crate::models::StatsFull, String> {
    use crate::models::*;
    let conn = db.conn.lock().map_err(|e| e.to_string())?;

    let total_titles: i64 = conn.query_row("SELECT COUNT(*) FROM user_titles", [], |r| r.get(0)).unwrap_or(0);
    let total_movies: i64 = conn.query_row("SELECT COUNT(*) FROM user_titles ut JOIN titles t ON t.id = ut.title_id WHERE t.type = 'movie'", [], |r| r.get(0)).unwrap_or(0);
    let total_tv: i64 = conn.query_row("SELECT COUNT(*) FROM user_titles ut JOIN titles t ON t.id = ut.title_id WHERE t.type = 'tv'", [], |r| r.get(0)).unwrap_or(0);
    let total_anime: i64 = conn.query_row("SELECT COUNT(*) FROM user_titles ut JOIN titles t ON t.id = ut.title_id WHERE t.type = 'anime'", [], |r| r.get(0)).unwrap_or(0);
    let total_completed: i64 = conn.query_row("SELECT COUNT(*) FROM user_titles WHERE status = 'completed'", [], |r| r.get(0)).unwrap_or(0);
    let total_watching: i64 = conn.query_row("SELECT COUNT(*) FROM user_titles WHERE status = 'watching'", [], |r| r.get(0)).unwrap_or(0);
    let total_planned: i64 = conn.query_row("SELECT COUNT(*) FROM user_titles WHERE status = 'planned'", [], |r| r.get(0)).unwrap_or(0);
    let total_on_hold: i64 = conn.query_row("SELECT COUNT(*) FROM user_titles WHERE status = 'on_hold'", [], |r| r.get(0)).unwrap_or(0);
    let total_dropped: i64 = conn.query_row("SELECT COUNT(*) FROM user_titles WHERE status = 'dropped'", [], |r| r.get(0)).unwrap_or(0);
    let total_minutes: i64 = conn.query_row("SELECT total_watch_minutes FROM user_profile WHERE id = 1", [], |r| r.get(0)).unwrap_or(0);

    let tv_episodes: i64 = conn.query_row(
        "SELECT COUNT(*) FROM user_episodes ue
         JOIN episodes e ON e.id = ue.episode_id
         JOIN seasons s ON s.id = e.season_id
         JOIN titles t ON t.id = s.title_id
         WHERE t.type = 'tv'", [], |r| r.get(0)
    ).unwrap_or(0);
    let anime_episodes: i64 = conn.query_row(
        "SELECT COALESCE(SUM(anime_episodes_watched), 0) FROM user_titles ut
         JOIN titles t ON t.id = ut.title_id
         WHERE t.type = 'anime'", [], |r| r.get(0)
    ).unwrap_or(0);
    let total_episodes = tv_episodes + anime_episodes;

    let total_rewatches: i64 = conn.query_row("SELECT COUNT(*) FROM watch_entries WHERE is_rewatch = 1", [], |r| r.get(0)).unwrap_or(0);

    let (average_rating, rated_count): (Option<f64>, i64) = conn.query_row(
        "SELECT AVG(rating), COUNT(*) FROM user_titles WHERE rating IS NOT NULL",
        [], |r| Ok((r.get(0)?, r.get(1)?))
    ).unwrap_or((None, 0));

    let overview = StatsOverview {
        total_titles, total_movies, total_tv, total_anime,
        total_completed, total_watching, total_planned, total_on_hold, total_dropped,
        total_minutes, total_episodes, total_rewatches, average_rating, rated_count,
    };

    let genres: Vec<StatsGenre> = vec![];

    let mut stmt = conn.prepare(
        "SELECT t.year, COUNT(*) FROM titles t
         JOIN user_titles ut ON ut.title_id = t.id
         WHERE t.year IS NOT NULL
         GROUP BY t.year
         ORDER BY t.year ASC"
    ).map_err(|e| e.to_string())?;
    let years: Vec<StatsYear> = stmt.query_map([], |r| Ok(StatsYear { year: r.get(0)?, count: r.get(1)? }))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut stmt = conn.prepare(
        "SELECT (t.year / 10) * 10 AS decade, COUNT(*) FROM titles t
         JOIN user_titles ut ON ut.title_id = t.id
         WHERE t.year IS NOT NULL
         GROUP BY decade
         ORDER BY decade ASC"
    ).map_err(|e| e.to_string())?;
    let decades: Vec<StatsDecade> = stmt.query_map([], |r| {
        let d: i64 = r.get(0)?;
        Ok(StatsDecade { decade: format!("{}s", d), count: r.get(1)? })
    }).map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;

    let mut stmt = conn.prepare(
        "SELECT CASE WHEN rating >= 10.0 THEN 9 ELSE CAST(rating AS INTEGER) END AS r, COUNT(*)
         FROM user_titles WHERE rating IS NOT NULL
         GROUP BY r ORDER BY r ASC"
    ).map_err(|e| e.to_string())?;
    let mut rating_map: std::collections::HashMap<i64, i64> = std::collections::HashMap::new();
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).map_err(|e| e.to_string())? {
        let (k, v) = row.map_err(|e| e.to_string())?;
        rating_map.insert(k, v);
    }
    let ratings: Vec<StatsRatingBucket> = (0..10).map(|i| StatsRatingBucket {
        bucket: format!("{}-{}", i, i + 1),
        count: *rating_map.get(&i).unwrap_or(&0),
    }).collect();

    let mut stmt = conn.prepare(
        "SELECT strftime('%Y-%m', watched_at, 'localtime') AS m, COUNT(*) FROM watch_entries
         WHERE watched_at IS NOT NULL
         GROUP BY m ORDER BY m ASC"
    ).map_err(|e| e.to_string())?;
    let monthly: Vec<StatsMonthly> = stmt.query_map([], |r| Ok(StatsMonthly { month: r.get(0)?, count: r.get(1)? }))
        .map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;

    let mut stmt = conn.prepare(
        "SELECT t.title, t.poster_path, t.type, t.tmdb_id, ut.rating,
                (SELECT COUNT(*) FROM watch_entries we WHERE we.user_title_id = ut.id AND we.is_rewatch = 1) AS rw
         FROM user_titles ut JOIN titles t ON t.id = ut.title_id
         WHERE ut.rating IS NOT NULL
         ORDER BY ut.rating DESC, rw DESC
         LIMIT 10"
    ).map_err(|e| e.to_string())?;
    let top_rated: Vec<StatsTopTitle> = stmt.query_map([], |r| {
        let poster_path: Option<String> = r.get(1)?;
        Ok(StatsTopTitle {
            title: r.get(0)?,
            poster_url: poster_path.and_then(|p| {
                if p.starts_with("data:") { None }
                else if p.starts_with("http") { Some(p) }
                else { Some(format!("https://image.tmdb.org/t/p/w200{}", p)) }
            }),
            type_field: r.get(2)?,
            tmdb_id: r.get(3)?,
            rating: r.get(4)?,
            rewatch_count: r.get(5)?,
        })
    }).map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;

    let mut stmt = conn.prepare(
        "SELECT t.title, t.poster_path, t.type, t.tmdb_id, ut.rating,
                COUNT(*) AS rw
         FROM watch_entries we
         JOIN user_titles ut ON ut.id = we.user_title_id
         JOIN titles t ON t.id = ut.title_id
         WHERE we.is_rewatch = 1
         GROUP BY ut.id
         ORDER BY rw DESC
         LIMIT 10"
    ).map_err(|e| e.to_string())?;
    let most_rewatched: Vec<StatsTopTitle> = stmt.query_map([], |r| {
        let poster_path: Option<String> = r.get(1)?;
        Ok(StatsTopTitle {
            title: r.get(0)?,
            poster_url: poster_path.and_then(|p| {
                if p.starts_with("data:") { None }
                else if p.starts_with("http") { Some(p) }
                else { Some(format!("https://image.tmdb.org/t/p/w200{}", p)) }
            }),
            type_field: r.get(2)?,
            tmdb_id: r.get(3)?,
            rating: r.get(4)?,
            rewatch_count: r.get(5)?,
        })
    }).map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;

    let mut stmt = conn.prepare(
        "SELECT strftime('%w', watched_at, 'localtime') AS w, COUNT(*) FROM watch_entries
         WHERE watched_at IS NOT NULL
         GROUP BY w ORDER BY w ASC"
    ).map_err(|e| e.to_string())?;
    let weekdays: Vec<StatsWeekday> = stmt.query_map([], |r| {
        Ok(StatsWeekday { weekday: r.get(0)?, count: r.get(1)? })
    }).map_err(|e| e.to_string())?.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;

    Ok(StatsFull { overview, genres, years, decades, ratings, monthly, weekdays, top_rated, most_rewatched })
}

// ==========================================
// КЭШ ОБЛОЖЕК
// ==========================================

#[tauri::command]
pub async fn cache_cover(
    app: tauri::AppHandle,
    db: State<'_, Arc<Database>>,
    url: String,
) -> Result<String, String> {
    use tauri::Manager;
    use base64::{Engine as _, engine::general_purpose};

    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;

    // Protocol-relative URL
    let url = if url.starts_with("//") {
        format!("https:{}", url)
    } else {
        url
    };

    let referer = if url.contains("lain.bgm.tv") || url.contains("bgm.tv") {
        "https://bgm.tv/"
    } else if url.contains("shikimori") {
        "https://shikimori.one/"
    } else if url.contains("anilist") {
        "https://anilist.co/"
    } else if url.contains("tmdb.org") {
        "https://www.themoviedb.org/"
    } else {
        ""
    };

    // 1. Проверяем кэш
    let cached_path = {
        let conn = db.conn.lock().map_err(|e| e.to_string())?;
        crate::cover_cache::get_cached(&conn, &url)
    };

    let file_path = if let Some(path) = cached_path {
        path
    } else {
        // 2. Качаем, если нет в кэше
        let bytes = crate::cover_cache::download_bytes(&url, referer).await?;
        let conn = db.conn.lock().map_err(|e| e.to_string())?;
        crate::cover_cache::save_to_cache(&app_dir, &conn, &url, bytes)?
    };

    // 3. Читаем файл, определяем MIME по реальному содержимому
    let bytes = std::fs::read(&file_path).map_err(|e| e.to_string())?;
    let b64 = general_purpose::STANDARD.encode(&bytes);

    let mime = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        "image/png"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(&[0x47, 0x49, 0x46, 0x38]) {
        "image/gif"
    } else {
        // не должны сюда попасть — save_to_cache уже провалидировал
        return Err(format!("Unknown image format in cache: {}", file_path));
    };

    Ok(format!("data:{};base64,{}", mime, b64))
}

#[tauri::command]
pub fn cleanup_cover_cache(
    app: tauri::AppHandle,
    db: State<'_, Arc<Database>>,
    force: bool,
) -> Result<usize, String> {
    use tauri::Manager;
    let app_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let conn = db.conn.lock().map_err(|e| e.to_string())?;
    crate::cover_cache::cleanup(&conn, &app_dir, force)
}
