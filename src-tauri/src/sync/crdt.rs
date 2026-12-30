use std::cmp::Ordering;

use rusqlite::{Connection, OptionalExtension};

use super::types::SyncRecord;

/// Результат применения входящей записи из sync_log пира.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// Изменение применено локально.
    Applied,
    /// Запись устарела / конфликт разрешён в пользу локальной версии /
    /// удаление уже покрыто tombstone. Курсор получателя можно двигать дальше.
    Skipped,
    /// Не хватает зависимости (тайтл/коллекция/user_title ещё не пришли или
    /// пришли в другом батче). Запись НЕ применена; курсор получателя не должен
    /// уходить дальше неё — отправитель повторит её позже.
    Deferred,
}

impl ApplyOutcome {
    pub fn is_applied(self) -> bool {
        matches!(self, ApplyOutcome::Applied)
    }
}

/// Совместимая обёртка: `true` только если изменение реально применилось.
/// Для протокола используйте [`apply_remote_change_outcome`] — она различает
/// «устарело, можно пропустить» (Skipped) и «не хватает зависимости» (Deferred).
pub fn apply_remote_change(conn: &Connection, record: &SyncRecord) -> Result<bool, String> {
    Ok(apply_remote_change_outcome(conn, record)?.is_applied())
}

/// Применяет входящую запись и сообщает, можно ли двигать курсор дальше.
pub fn apply_remote_change_outcome(
    conn: &Connection,
    record: &SyncRecord,
) -> Result<ApplyOutcome, String> {
    match record.action.as_str() {
        "delete" => {
            // Любое удаление оставляет tombstone — даже если локальной строки нет
            // или зависимость ещё не пришла. Иначе старый upsert воскресит запись.
            record_tombstone(conn, record)?;
            match record.entity_type.as_str() {
                // У этих сущностей нет локального удаления (и синк их delete
                // исторически не поддерживал) — остаётся только tombstone.
                "profile" | "title" | "title_metadata" => Ok(ApplyOutcome::Skipped),
                "user_title" => delete_user_title(conn, record),
                "watch_entry" => delete_watch_entry(conn, record),
                "user_episode" => delete_user_episode(conn, record),
                "user_achievement" => delete_user_achievement(conn, record),
                "collection" => delete_collection(conn, record),
                "collection_item" => delete_collection_item(conn, record),
                other => Err(format!("неизвестный entity_type: {}", other)),
            }
        }
        "upsert" => {
            // Tombstone проверяем ДО зависимостей: иначе запись, которую удаление
            // уже перекрыло, могла бы вечно висеть в Deferred из-за отсутствия тайтла.
            if tombstone_blocks(conn, record)? {
                return Ok(ApplyOutcome::Skipped);
            }
            match record.entity_type.as_str() {
                "profile" => apply_profile(conn, record),
                "title" => apply_title(conn, record),
                "title_metadata" => apply_title_metadata(conn, record),
                "user_title" => apply_user_title(conn, record),
                "watch_entry" => apply_watch_entry(conn, record),
                "user_episode" => apply_user_episode(conn, record),
                "user_achievement" => apply_user_achievement(conn, record),
                "collection" => apply_collection(conn, record),
                "collection_item" => apply_collection_item(conn, record),
                other => Err(format!("неизвестный entity_type: {}", other)),
            }
        }
        other => Err(format!("неизвестный action: {}", other)),
    }
}

// ============================================================
// Tombstones
// ============================================================

fn record_tombstone(conn: &Connection, record: &SyncRecord) -> Result<(), String> {
    upsert_tombstone(
        conn,
        &record.entity_type,
        &record.entity_key,
        &record.updated_at,
        &record.device_id,
        record.seq,
    )
}

/// Общий writer tombstone. Используется и `sync/log.rs` для локальных удалений.
///
/// Более новый `deleted_at` побеждает; при равенстве — более поздний seq у того
/// же автора, иначе больший `device_id` (детерминированный tie-break).
pub(crate) fn upsert_tombstone(
    conn: &Connection,
    entity_type: &str,
    entity_key: &str,
    deleted_at: &str,
    device_id: &str,
    seq: i64,
) -> Result<(), String> {
    conn.execute(
        "INSERT INTO sync_tombstones (entity_type, entity_key, deleted_at, device_id, seq)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(entity_type, entity_key) DO UPDATE SET
            deleted_at = excluded.deleted_at,
            device_id = excluded.device_id,
            seq = excluded.seq
         WHERE excluded.deleted_at > sync_tombstones.deleted_at
            OR (excluded.deleted_at = sync_tombstones.deleted_at
                AND excluded.device_id = sync_tombstones.device_id
                AND excluded.seq > sync_tombstones.seq)
            OR (excluded.deleted_at = sync_tombstones.deleted_at
                AND excluded.device_id > sync_tombstones.device_id)",
        rusqlite::params![entity_type, entity_key, deleted_at, device_id, seq],
    )
    .map_err(|e| format!("sync_tombstones: {}", e))?;
    Ok(())
}

/// Блокирует ли tombstone данный upsert.
fn tombstone_blocks(conn: &Connection, record: &SyncRecord) -> Result<bool, String> {
    let existing: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT deleted_at, device_id, seq FROM sync_tombstones
             WHERE entity_type = ?1 AND entity_key = ?2",
            rusqlite::params![record.entity_type, record.entity_key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| format!("sync_tombstones: {}", e))?;

    let Some((deleted_at, device_id, seq)) = existing else {
        return Ok(false);
    };
    Ok(tombstone_wins(
        &deleted_at,
        &device_id,
        seq,
        &record.updated_at,
        &record.device_id,
        record.seq,
    ))
}

/// Правила разрешения конфликта tombstone ↔ upsert:
/// - более новый timestamp побеждает;
/// - при РАВЕНСТВЕ timestamp побеждает более поздняя запись в логе:
///   у того же автора сравниваем seq (upsert после delete => upsert побеждает,
///   upsert до delete => tombstone побеждает); у разных авторов — больший
///   device_id (детерминированно на всех устройствах).
///
/// Важно: tombstone блокирует только СТРОГО более старый upsert, иначе
/// reset/import, пишущий delete и upsert с одинаковым `datetime('now')`,
/// блокировал бы сам себя.
fn tombstone_wins(
    tomb_deleted_at: &str,
    tomb_device_id: &str,
    tomb_seq: i64,
    upsert_updated_at: &str,
    upsert_device_id: &str,
    upsert_seq: i64,
) -> bool {
    match tomb_deleted_at.cmp(upsert_updated_at) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => {
            if tomb_device_id == upsert_device_id {
                tomb_seq > upsert_seq
            } else {
                tomb_device_id > upsert_device_id
            }
        }
    }
}

/// LWW для сущностей, у которых есть локальная метка времени, но нет колонки
/// автора. Более новая метка побеждает; при равенстве — детерминированный
/// tie-break: больший device_id считается победителем (локальная запись неявно
/// принадлежит этому устройству). Это не идеально для 3+ устройств, но не
/// зависит от порядка доставки для пары устройств.
fn remote_wins_lww(conn: &Connection, local_ts: &str, record: &SyncRecord) -> Result<bool, String> {
    match record.updated_at.as_str().cmp(local_ts) {
        Ordering::Greater => Ok(true),
        Ordering::Less => Ok(false),
        Ordering::Equal => {
            let local_device_id: Option<String> = conn
                .query_row(
                    "SELECT device_id FROM device_identity WHERE id = 1",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            Ok(match local_device_id {
                Some(local) => record.device_id.as_str() > local.as_str(),
                None => false,
            })
        }
    }
}

// ============================================================
// profile
// ============================================================

fn apply_profile(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    let payload: serde_json::Value = serde_json::from_str(
        record.payload.as_deref().ok_or("profile: пустой payload")?,
    )
    .map_err(|e| e.to_string())?;

    let remote_xp = payload.get("xp").and_then(|v| v.as_i64()).unwrap_or(0);
    let remote_minutes = payload
        .get("total_watch_minutes")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let remote_username = payload.get("username").and_then(|v| v.as_str());
    let remote_avatar = payload.get("avatar_path").and_then(|v| v.as_str());

    let (local_xp, local_minutes, local_username, local_avatar, local_updated): (
        i64,
        i64,
        String,
        Option<String>,
        String,
    ) = conn
        .query_row(
            "SELECT xp, total_watch_minutes, username, avatar_path, updated_at FROM user_profile WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .map_err(|e| e.to_string())?;

    // XP и минуты — накопительные, берём MAX, а не LWW.
    let new_xp = local_xp.max(remote_xp);
    let new_minutes = local_minutes.max(remote_minutes);
    let new_level = crate::achievements::calculate_level(new_xp);

    // username/avatar — LWW по updated_at (+ tie-break по device_id).
    let use_remote_meta = remote_wins_lww(conn, &local_updated, record)?;
    let final_username = if use_remote_meta {
        remote_username.unwrap_or(&local_username)
    } else {
        &local_username
    };
    let final_avatar = if use_remote_meta {
        remote_avatar.or(local_avatar.as_deref())
    } else {
        local_avatar.as_deref()
    };

    // Если ничего не изменилось — выходим.
    if new_xp == local_xp && new_minutes == local_minutes && !use_remote_meta {
        return Ok(ApplyOutcome::Skipped);
    }

    conn.execute(
        "UPDATE user_profile
         SET username = ?1, avatar_path = ?2, xp = ?3, total_watch_minutes = ?4, level = ?5, updated_at = ?6
         WHERE id = 1",
        rusqlite::params![
            final_username,
            final_avatar,
            new_xp,
            new_minutes,
            new_level,
            if use_remote_meta {
                record.updated_at.clone()
            } else {
                local_updated
            }
        ],
    )
    .map_err(|e| e.to_string())?;

    Ok(ApplyOutcome::Applied)
}

// ============================================================
// title
// ============================================================

fn apply_title(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    let payload: serde_json::Value =
        serde_json::from_str(record.payload.as_deref().ok_or("title: пустой payload")?)
            .map_err(|e| e.to_string())?;

    let tmdb_id = payload
        .get("tmdb_id")
        .and_then(|v| v.as_i64())
        .ok_or("title: нет tmdb_id")?;
    let type_field = payload
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or("title: нет type")?;

    // Ищем существующий title по (tmdb_id, type). Берём MIN(id) на случай дубликатов.
    let existing: Option<i64> = conn
        .query_row(
            "SELECT MIN(id) FROM titles WHERE tmdb_id = ?1 AND type = ?2",
            rusqlite::params![tmdb_id, type_field],
            |r| r.get(0),
        )
        .ok()
        .flatten();

    let title = payload
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown");
    let original_title = payload.get("original_title").and_then(|v| v.as_str());
    let year = payload.get("year").and_then(|v| v.as_i64());
    let poster_path = payload.get("poster_path").and_then(|v| v.as_str());
    let overview = payload.get("overview").and_then(|v| v.as_str());
    let imdb_rating = payload.get("imdb_rating").and_then(|v| v.as_f64());
    let runtime = payload.get("runtime").and_then(|v| v.as_i64());
    let language = payload.get("language").and_then(|v| v.as_str());
    let episodes_total = payload.get("episodes_total").and_then(|v| v.as_i64());
    let anime_format = payload.get("anime_format").and_then(|v| v.as_str());
    let anime_status = payload.get("anime_status").and_then(|v| v.as_str());
    let studio = payload.get("studio").and_then(|v| v.as_str());

    match existing {
        Some(id) => {
            // LWW: если локальная запись новее (или равна и наш device_id больше) — скип.
            let local_created: String = conn
                .query_row("SELECT created_at FROM titles WHERE id = ?1", [id], |r| r.get(0))
                .unwrap_or_default();
            if !remote_wins_lww(conn, &local_created, record)? {
                return Ok(ApplyOutcome::Skipped);
            }

            conn.execute(
                "UPDATE titles SET
                    title = ?1,
                    original_title = ?2,
                    year = ?3,
                    poster_path = ?4,
                    overview = ?5,
                    imdb_rating = ?6,
                    runtime = ?7,
                    language = ?8,
                    episodes_total = ?9,
                    anime_format = ?10,
                    anime_status = ?11,
                    studio = ?12
                 WHERE id = ?13",
                rusqlite::params![
                    title,
                    original_title,
                    year,
                    poster_path,
                    overview,
                    imdb_rating,
                    runtime,
                    language,
                    episodes_total,
                    anime_format,
                    anime_status,
                    studio,
                    id
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        None => {
            conn.execute(
                "INSERT INTO titles (tmdb_id, type, title, original_title, year, poster_path,
                                    overview, imdb_rating, runtime, language, episodes_total,
                                    anime_format, anime_status, studio, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                rusqlite::params![
                    tmdb_id,
                    type_field,
                    title,
                    original_title,
                    year,
                    poster_path,
                    overview,
                    imdb_rating,
                    runtime,
                    language,
                    episodes_total,
                    anime_format,
                    anime_status,
                    studio,
                    record.updated_at
                ],
            )
            .map_err(|e| e.to_string())?;
        }
    }

    Ok(ApplyOutcome::Applied)
}

// ============================================================
// title_metadata
// ============================================================

fn apply_title_metadata(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    let payload: serde_json::Value = serde_json::from_str(
        record
            .payload
            .as_deref()
            .ok_or("title_metadata: пустой payload")?,
    )
    .map_err(|e| e.to_string())?;

    // entity_key = "movie:550"
    let (type_field, tmdb_id_str) = record
        .entity_key
        .split_once(':')
        .ok_or("title_metadata: плохой entity_key")?;
    let tmdb_id: i64 = tmdb_id_str
        .parse()
        .map_err(|_| "title_metadata: плохой tmdb_id")?;

    // title_metadata не хранит собственную метку времени/автора, поэтому LWW
    // здесь невозможен — применяем поверх (как и раньше).
    let title_id: Option<i64> = conn
        .query_row(
            "SELECT id FROM titles WHERE tmdb_id = ?1 AND type = ?2",
            rusqlite::params![tmdb_id, type_field],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    let title_id = match title_id {
        Some(id) => id,
        // тайтла ещё нет — запись нужно повторить позже, курсор не двигаем
        None => return Ok(ApplyOutcome::Deferred),
    };

    let cast_ids = payload.get("cast_ids").and_then(|v| v.as_str());
    let director_ids = payload.get("director_ids").and_then(|v| v.as_str());
    let producer_ids = payload.get("producer_ids").and_then(|v| v.as_str());
    let production_company_ids = payload.get("production_company_ids").and_then(|v| v.as_str());
    let keyword_ids = payload.get("keyword_ids").and_then(|v| v.as_str());
    let runtime = payload.get("runtime").and_then(|v| v.as_i64());
    let release_year = payload.get("release_year").and_then(|v| v.as_i64());
    let collection_id = payload.get("collection_id").and_then(|v| v.as_i64());

    conn.execute(
        "INSERT INTO title_metadata (title_id, cast_ids, director_ids, producer_ids,
                                    production_company_ids, keyword_ids, runtime,
                                    release_year, collection_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(title_id) DO UPDATE SET
            cast_ids = excluded.cast_ids,
            director_ids = excluded.director_ids,
            producer_ids = excluded.producer_ids,
            production_company_ids = excluded.production_company_ids,
            keyword_ids = excluded.keyword_ids,
            runtime = excluded.runtime,
            release_year = excluded.release_year,
            collection_id = COALESCE(excluded.collection_id, title_metadata.collection_id)",
        rusqlite::params![
            title_id,
            cast_ids,
            director_ids,
            producer_ids,
            production_company_ids,
            keyword_ids,
            runtime,
            release_year,
            collection_id
        ],
    )
    .map_err(|e| e.to_string())?;

    Ok(ApplyOutcome::Applied)
}

// ============================================================
// user_title
// ============================================================

fn user_title_key(entity_key: &str) -> Result<(&str, i64), String> {
    let (type_field, tmdb_id_str) = entity_key
        .split_once(':')
        .ok_or("user_title: плохой entity_key")?;
    let tmdb_id: i64 = tmdb_id_str
        .parse()
        .map_err(|_| "user_title: плохой tmdb_id")?;
    Ok((type_field, tmdb_id))
}

fn find_title_id(conn: &Connection, type_field: &str, tmdb_id: i64) -> Result<Option<i64>, String> {
    conn.query_row(
        "SELECT id FROM titles WHERE tmdb_id = ?1 AND type = ?2",
        rusqlite::params![tmdb_id, type_field],
        |r| r.get(0),
    )
    .optional()
    .map_err(|e| e.to_string())
}

fn delete_user_title(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    let (type_field, tmdb_id) = user_title_key(&record.entity_key)?;
    if let Some(title_id) = find_title_id(conn, type_field, tmdb_id)? {
        conn.execute("DELETE FROM user_titles WHERE title_id = ?1", [title_id])
            .map_err(|e| e.to_string())?;
    }
    // tombstone уже записан на верхнем уровне; даже если тайтла локально нет,
    // старый upsert user_title с меньшим updated_at теперь не применится.
    Ok(ApplyOutcome::Applied)
}

fn apply_user_title(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    // entity_key = "movie:550"
    let (type_field, tmdb_id) = user_title_key(&record.entity_key)?;

    let payload: serde_json::Value =
        serde_json::from_str(record.payload.as_deref().ok_or("user_title: пустой payload")?)
            .map_err(|e| e.to_string())?;

    // Локальный title_id — должен существовать (приходит раньше через title).
    let title_id = match find_title_id(conn, type_field, tmdb_id)? {
        Some(id) => id,
        None => return Ok(ApplyOutcome::Deferred),
    };

    // LWW (+ tie-break по device_id при равных метках)
    let local_updated: Option<String> = conn
        .query_row(
            "SELECT updated_at FROM user_titles WHERE title_id = ?1",
            [title_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    if let Some(local) = local_updated {
        if !remote_wins_lww(conn, &local, record)? {
            return Ok(ApplyOutcome::Skipped);
        }
    }

    let status = payload
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("planned");
    let rating = payload.get("rating").and_then(|v| v.as_f64());
    let notes = payload.get("notes").and_then(|v| v.as_str());
    let started_at = payload.get("started_at").and_then(|v| v.as_str());
    let completed_at = payload.get("completed_at").and_then(|v| v.as_str());
    let anime_episodes_watched = payload
        .get("anime_episodes_watched")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let added_at = payload
        .get("added_at")
        .and_then(|v| v.as_str())
        .unwrap_or("2026-01-01 00:00:00");

    conn.execute(
        "INSERT INTO user_titles (title_id, status, rating, notes, started_at, completed_at,
                                 anime_episodes_watched, added_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(title_id) DO UPDATE SET
            status = excluded.status,
            rating = excluded.rating,
            notes = excluded.notes,
            started_at = excluded.started_at,
            completed_at = excluded.completed_at,
            anime_episodes_watched = excluded.anime_episodes_watched,
            updated_at = excluded.updated_at",
        rusqlite::params![
            title_id,
            status,
            rating,
            notes,
            started_at,
            completed_at,
            anime_episodes_watched,
            added_at,
            record.updated_at
        ],
    )
    .map_err(|e| e.to_string())?;

    Ok(ApplyOutcome::Applied)
}

// ============================================================
// watch_entry
// ============================================================

fn apply_watch_entry(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    let payload: serde_json::Value =
        serde_json::from_str(record.payload.as_deref().ok_or("watch_entry: пустой payload")?)
            .map_err(|e| e.to_string())?;

    let type_field = payload
        .get("type")
        .and_then(|v| v.as_str())
        .ok_or("watch_entry: нет type")?;
    let tmdb_id = payload
        .get("tmdb_id")
        .and_then(|v| v.as_i64())
        .ok_or("watch_entry: нет tmdb_id")?;

    // Найти user_title_id
    let user_title_id: Option<i64> = conn
        .query_row(
            "SELECT ut.id FROM user_titles ut
             JOIN titles t ON t.id = ut.title_id
             WHERE t.tmdb_id = ?1 AND t.type = ?2",
            rusqlite::params![tmdb_id, type_field],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    let user_title_id = match user_title_id {
        Some(id) => id,
        None => return Ok(ApplyOutcome::Deferred),
    };

    // Натуральный ключ: (user_title_id, watched_at, is_rewatch)
    let watched_at = payload
        .get("watched_at")
        .and_then(|v| v.as_str())
        .ok_or("watch_entry: нет watched_at")?;
    let is_rewatch = payload
        .get("is_rewatch")
        .and_then(|v| v.as_bool())
        .unwrap_or(false) as i64;
    let rating = payload.get("rating").and_then(|v| v.as_f64());
    let notes = payload.get("notes").and_then(|v| v.as_str());

    // Ищем существующую запись по натуральному ключу
    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, watched_at FROM watch_entries
             WHERE user_title_id = ?1 AND watched_at = ?2 AND is_rewatch = ?3",
            rusqlite::params![user_title_id, watched_at, is_rewatch],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    match existing {
        Some((id, local_watched_at)) => {
            // В watch_entries нет updated_at: log::record_watch_entry пишет в
            // updated_at сам watched_at. Для того же натурального ключа метки
            // всегда равны, поэтому строгое `>` навсегда блокировало бы правки
            // рейтинга/заметок. При равенстве применяем входящую версию.
            if record.updated_at < local_watched_at {
                return Ok(ApplyOutcome::Skipped);
            }
            conn.execute(
                "UPDATE watch_entries SET rating = ?1, notes = ?2 WHERE id = ?3",
                rusqlite::params![rating, notes, id],
            )
            .map_err(|e| e.to_string())?;
        }
        None => {
            conn.execute(
                "INSERT INTO watch_entries (user_title_id, watched_at, rating, notes, is_rewatch)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![user_title_id, watched_at, rating, notes, is_rewatch],
            )
            .map_err(|e| e.to_string())?;
        }
    }

    Ok(ApplyOutcome::Applied)
}

fn delete_watch_entry(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    // entity_key = "<title_key>|<watched_at>|<is_rewatch>"
    let parts: Vec<&str> = record.entity_key.split('|').collect();
    if parts.len() != 3 {
        return Err("watch_entry: плохой entity_key".to_string());
    }
    let (type_field, tmdb_id_str) = parts[0]
        .split_once(':')
        .ok_or("watch_entry: плохой title_key")?;
    let tmdb_id: i64 = tmdb_id_str
        .parse()
        .map_err(|_| "watch_entry: плохой tmdb_id")?;
    let watched_at = parts[1];
    let is_rewatch: i64 = parts[2]
        .parse()
        .map_err(|_| "watch_entry: плохой is_rewatch")?;

    let user_title_id: Option<i64> = conn
        .query_row(
            "SELECT ut.id FROM user_titles ut
             JOIN titles t ON t.id = ut.title_id
             WHERE t.tmdb_id = ?1 AND t.type = ?2",
            rusqlite::params![tmdb_id, type_field],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    if let Some(ut_id) = user_title_id {
        conn.execute(
            "DELETE FROM watch_entries
             WHERE user_title_id = ?1 AND watched_at = ?2 AND is_rewatch = ?3",
            rusqlite::params![ut_id, watched_at, is_rewatch],
        )
        .map_err(|e| e.to_string())?;
    }
    // tombstone записан на верхнем уровне и не даст старому upsert воскресить запись.
    Ok(ApplyOutcome::Applied)
}

// ============================================================
// user_episode
// ============================================================

fn user_episode_key(entity_key: &str) -> Result<(&str, i64, i64, i64), String> {
    // entity_key = "tv:1399|1|5"
    let parts: Vec<&str> = entity_key.split('|').collect();
    if parts.len() != 3 {
        return Err("user_episode: плохой entity_key".to_string());
    }
    let (type_field, tmdb_id_str) = parts[0]
        .split_once(':')
        .ok_or("user_episode: плохой title_key")?;
    let tmdb_id: i64 = tmdb_id_str
        .parse()
        .map_err(|_| "user_episode: плохой tmdb_id")?;
    let season: i64 = parts[1]
        .parse()
        .map_err(|_| "user_episode: плохой season")?;
    let episode: i64 = parts[2]
        .parse()
        .map_err(|_| "user_episode: плохой episode")?;
    Ok((type_field, tmdb_id, season, episode))
}

fn find_episode_id(
    conn: &Connection,
    type_field: &str,
    tmdb_id: i64,
    season: i64,
    episode: i64,
) -> Result<Option<i64>, String> {
    conn.query_row(
        "SELECT e.id FROM episodes e
         JOIN seasons s ON s.id = e.season_id
         JOIN titles t ON t.id = s.title_id
         WHERE t.tmdb_id = ?1 AND t.type = ?2
           AND s.tmdb_season_number = ?3 AND e.tmdb_episode_number = ?4",
        rusqlite::params![tmdb_id, type_field, season, episode],
        |r| r.get(0),
    )
    .optional()
    .map_err(|e| e.to_string())
}

fn delete_user_episode(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    let (type_field, tmdb_id, season, episode) = user_episode_key(&record.entity_key)?;
    if let Some(episode_id) = find_episode_id(conn, type_field, tmdb_id, season, episode)? {
        conn.execute("DELETE FROM user_episodes WHERE episode_id = ?1", [episode_id])
            .map_err(|e| e.to_string())?;
    }
    Ok(ApplyOutcome::Applied)
}

fn apply_user_episode(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    let (type_field, tmdb_id, season, episode) = user_episode_key(&record.entity_key)?;

    // Найти episode_id локально
    let episode_id = match find_episode_id(conn, type_field, tmdb_id, season, episode)? {
        Some(id) => id,
        // Серии/сезоны через sync_log не передаются (их тянет TMDB локально).
        // Deferred здесь означал бы вечную дыру в курсоре для этого пира, поэтому
        // пропускаем — как и раньше. Если серия появится, следующий такой upsert
        // (новая отметка) применится.
        None => return Ok(ApplyOutcome::Skipped),
    };

    // LWW по watched_at (+ tie-break по device_id при равенстве)
    let local_watched: Option<String> = conn
        .query_row(
            "SELECT watched_at FROM user_episodes WHERE episode_id = ?1",
            [episode_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    if let Some(local) = local_watched {
        if !remote_wins_lww(conn, &local, record)? {
            return Ok(ApplyOutcome::Skipped);
        }
    }

    conn.execute(
        "INSERT INTO user_episodes (episode_id, watched_at) VALUES (?1, ?2)
         ON CONFLICT(episode_id) DO UPDATE SET watched_at = excluded.watched_at",
        rusqlite::params![episode_id, record.updated_at],
    )
    .map_err(|e| e.to_string())?;

    Ok(ApplyOutcome::Applied)
}

// ============================================================
// user_achievement
// ============================================================

fn delete_user_achievement(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    let code = record
        .entity_key
        .strip_prefix("achievement:")
        .ok_or("user_achievement: плохой entity_key")?;
    let achievement_id: Option<i64> = conn
        .query_row("SELECT id FROM achievements WHERE code = ?1", [code], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some(id) = achievement_id {
        conn.execute("DELETE FROM user_achievements WHERE achievement_id = ?1", [id])
            .map_err(|e| e.to_string())?;
    }
    Ok(ApplyOutcome::Applied)
}

fn apply_user_achievement(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    let payload: serde_json::Value = serde_json::from_str(
        record
            .payload
            .as_deref()
            .ok_or("user_achievement: пустой payload")?,
    )
    .map_err(|e| e.to_string())?;

    let code = payload
        .get("code")
        .and_then(|v| v.as_str())
        .ok_or("user_achievement: нет code")?;

    let achievement_id: Option<i64> = conn
        .query_row("SELECT id FROM achievements WHERE code = ?1", [code], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;

    let achievement_id = match achievement_id {
        Some(id) => id,
        // Ачивки — локальный справочник, через синк не приходят. Если такой
        // ачивки нет (старая/новая версия), запись не применится никогда —
        // пропускаем, чтобы не блокировать курсор навсегда.
        None => return Ok(ApplyOutcome::Skipped),
    };

    let unlocked_at = payload
        .get("unlocked_at")
        .and_then(|v| v.as_str())
        .unwrap_or(&record.updated_at);

    // Ачивка либо есть, либо нет — LWW по unlocked_at (+ tie-break по device_id)
    let local_unlocked: Option<String> = conn
        .query_row(
            "SELECT unlocked_at FROM user_achievements WHERE achievement_id = ?1",
            [achievement_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    if let Some(local) = local_unlocked {
        if !remote_wins_lww(conn, &local, record)? {
            return Ok(ApplyOutcome::Skipped);
        }
    }

    conn.execute(
        "INSERT INTO user_achievements (achievement_id, unlocked_at, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(achievement_id) DO UPDATE SET
            unlocked_at = excluded.unlocked_at,
            updated_at = excluded.updated_at",
        rusqlite::params![achievement_id, unlocked_at, record.updated_at],
    )
    .map_err(|e| e.to_string())?;

    Ok(ApplyOutcome::Applied)
}

// ============================================================
// collection
// ============================================================

fn delete_collection(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    let uuid = record
        .entity_key
        .strip_prefix("collection:")
        .ok_or("collection: плохой entity_key")?;
    conn.execute("DELETE FROM collections WHERE uuid = ?1", [uuid])
        .map_err(|e| e.to_string())?;
    Ok(ApplyOutcome::Applied)
}

fn apply_collection(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    // entity_key = "collection:<uuid>"
    let uuid = record
        .entity_key
        .strip_prefix("collection:")
        .ok_or("collection: плохой entity_key")?;

    let payload: serde_json::Value =
        serde_json::from_str(record.payload.as_deref().ok_or("collection: пустой payload")?)
            .map_err(|e| e.to_string())?;

    let name = payload
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or("collection: нет name")?;
    let description = payload.get("description").and_then(|v| v.as_str());
    let created_at = payload
        .get("created_at")
        .and_then(|v| v.as_str())
        .unwrap_or(&record.updated_at);

    // У collections нет updated_at; log::record_collection пишет в updated_at
    // created_at. Более старую запись (updated_at < created_at) не применяем.
    // Равные метки — это тот же/повторный upsert, его применить безопасно.
    let local_created: Option<String> = conn
        .query_row(
            "SELECT created_at FROM collections WHERE uuid = ?1",
            [uuid],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some(local) = local_created {
        if record.updated_at < local {
            return Ok(ApplyOutcome::Skipped);
        }
    }

    conn.execute(
        "INSERT INTO collections (uuid, name, description, created_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(uuid) DO UPDATE SET
            name = excluded.name,
            description = excluded.description",
        rusqlite::params![uuid, name, description, created_at],
    )
    .map_err(|e| e.to_string())?;

    Ok(ApplyOutcome::Applied)
}

// ============================================================
// collection_item
// ============================================================

fn delete_collection_item(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    // entity_key = "collection_item:<uuid>|<title_key>"
    let inner = record
        .entity_key
        .strip_prefix("collection_item:")
        .ok_or("collection_item: плохой entity_key")?;
    let (coll_uuid, title_key) = inner
        .split_once('|')
        .ok_or("collection_item: плохой entity_key")?;

    let title_parts: Vec<&str> = title_key.splitn(2, ':').collect();
    if title_parts.len() != 2 {
        return Err("collection_item: плохой entity_key".to_string());
    }
    let type_field = title_parts[0];
    let tmdb_id: i64 = title_parts[1]
        .parse()
        .map_err(|_| "collection_item: плохой tmdb_id")?;

    let collection_id: Option<i64> = conn
        .query_row("SELECT id FROM collections WHERE uuid = ?1", [coll_uuid], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    let user_title_id: Option<i64> = conn
        .query_row(
            "SELECT ut.id FROM user_titles ut
             JOIN titles t ON t.id = ut.title_id
             WHERE t.tmdb_id = ?1 AND t.type = ?2",
            rusqlite::params![tmdb_id, type_field],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    if let (Some(collection_id), Some(user_title_id)) = (collection_id, user_title_id) {
        conn.execute(
            "DELETE FROM collection_items WHERE collection_id = ?1 AND user_title_id = ?2",
            rusqlite::params![collection_id, user_title_id],
        )
        .map_err(|e| e.to_string())?;
    }
    // tombstone уже записан: старый upsert элемента не воскресит его.
    Ok(ApplyOutcome::Applied)
}

fn apply_collection_item(conn: &Connection, record: &SyncRecord) -> Result<ApplyOutcome, String> {
    // entity_key = "collection_item:<uuid>|<title_key>"
    let inner = record
        .entity_key
        .strip_prefix("collection_item:")
        .ok_or("collection_item: плохой entity_key")?;
    let (coll_uuid, title_key) = inner
        .split_once('|')
        .ok_or("collection_item: плохой entity_key")?;

    let collection_id: Option<i64> = conn
        .query_row("SELECT id FROM collections WHERE uuid = ?1", [coll_uuid], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    let collection_id = match collection_id {
        Some(id) => id,
        None => return Ok(ApplyOutcome::Deferred),
    };

    let title_parts: Vec<&str> = title_key.splitn(2, ':').collect();
    if title_parts.len() != 2 {
        // такой ключ не станет валидным никогда — не блокируем им курсор
        return Ok(ApplyOutcome::Skipped);
    }
    let type_field = title_parts[0];
    let tmdb_id: i64 = match title_parts[1].parse() {
        Ok(v) => v,
        Err(_) => return Ok(ApplyOutcome::Skipped),
    };

    let user_title_id: Option<i64> = conn
        .query_row(
            "SELECT ut.id FROM user_titles ut
             JOIN titles t ON t.id = ut.title_id
             WHERE t.tmdb_id = ?1 AND t.type = ?2",
            rusqlite::params![tmdb_id, type_field],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let user_title_id = match user_title_id {
        Some(id) => id,
        None => return Ok(ApplyOutcome::Deferred),
    };

    let added_at = payload_added_at(record).unwrap_or_else(|| record.updated_at.clone());

    conn.execute(
        "INSERT OR IGNORE INTO collection_items (collection_id, user_title_id, added_at)
         VALUES (?1, ?2, ?3)",
        rusqlite::params![collection_id, user_title_id, added_at],
    )
    .map_err(|e| e.to_string())?;

    Ok(ApplyOutcome::Applied)
}

fn payload_added_at(record: &SyncRecord) -> Option<String> {
    let p = record.payload.as_deref()?;
    let v: serde_json::Value = serde_json::from_str(p).ok()?;
    v.get("added_at").and_then(|x| x.as_str()).map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../migrations/001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/002_sync.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/005_sync_hardening.sql"))
            .unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO device_identity (id, device_id, device_name, public_key)
             VALUES (1, 'deviceA', 'Device A', 'deviceA-pub')",
            [],
        )
        .unwrap();
        conn
    }

    #[allow(clippy::too_many_arguments)]
    fn rec(
        entity_type: &str,
        entity_key: &str,
        action: &str,
        payload: Option<&str>,
        updated_at: &str,
        device_id: &str,
        seq: i64,
    ) -> SyncRecord {
        SyncRecord {
            seq,
            device_id: device_id.to_string(),
            entity_type: entity_type.to_string(),
            entity_key: entity_key.to_string(),
            action: action.to_string(),
            payload: payload.map(|s| s.to_string()),
            updated_at: updated_at.to_string(),
        }
    }

    fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {}", table), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn tombstone_wins_only_when_strictly_newer_or_later_in_same_log() {
        // позже удалено -> tombstone сильнее
        assert!(tombstone_wins(
            "2026-01-02 00:00:00", "deviceB", 10,
            "2026-01-01 00:00:00", "anything", 1
        ));
        // позже upsert -> upsert сильнее
        assert!(!tombstone_wins(
            "2026-01-01 00:00:00", "deviceB", 10,
            "2026-01-02 00:00:00", "anything", 1
        ));
        // равный timestamp, тот же автор: побеждает более поздняя запись лога
        assert!(tombstone_wins(
            "2026-01-02 00:00:00", "deviceA", 12,
            "2026-01-02 00:00:00", "deviceA", 11
        ));
        assert!(!tombstone_wins(
            "2026-01-02 00:00:00", "deviceA", 12,
            "2026-01-02 00:00:00", "deviceA", 13
        ));
        // равный timestamp, разные авторы: больший device_id —
        // детерминированный победитель на всех устройствах
        assert!(tombstone_wins(
            "2026-01-02 00:00:00", "deviceB", 1,
            "2026-01-02 00:00:00", "deviceA", 99
        ));
        assert!(!tombstone_wins(
            "2026-01-02 00:00:00", "deviceA", 1,
            "2026-01-02 00:00:00", "deviceB", 99
        ));
    }

    #[test]
    fn user_title_delete_blocks_stale_upsert_and_equal_time_reset_import_wins() {
        let conn = db();
        conn.execute(
            "INSERT INTO titles (tmdb_id, type, title, created_at)
             VALUES (550, 'movie', 'Test', '2026-01-01 00:00:00')",
            [],
        )
        .unwrap();
        let up = Some(r#"{"status":"watching"}"#);

        let delete = rec(
            "user_title", "movie:550", "delete", None,
            "2026-01-02 00:00:00", "deviceA", 10,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &delete).unwrap(),
            ApplyOutcome::Applied
        );
        assert_eq!(count(&conn, "user_titles"), 0);
        assert_eq!(count(&conn, "sync_tombstones"), 1);

        // строго более старый upsert заблокирован tombstone'ом
        let old = rec(
            "user_title", "movie:550", "upsert", up,
            "2026-01-01 23:59:59", "deviceA", 11,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &old).unwrap(),
            ApplyOutcome::Skipped
        );
        assert_eq!(count(&conn, "user_titles"), 0);

        // равный timestamp, но запись лога позже (seq 11 > seq 10) => upsert побеждает
        // (именно так reset/import пишет delete и upsert в одну секунду)
        let equal = rec(
            "user_title", "movie:550", "upsert", up,
            "2026-01-02 00:00:00", "deviceA", 11,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &equal).unwrap(),
            ApplyOutcome::Applied
        );
        assert_eq!(count(&conn, "user_titles"), 1);

        // ещё один delete в ту же секунду с seq 20 делает tombstone сильнее
        let delete2 = rec(
            "user_title", "movie:550", "delete", None,
            "2026-01-02 00:00:00", "deviceA", 20,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &delete2).unwrap(),
            ApplyOutcome::Applied
        );
        assert_eq!(count(&conn, "user_titles"), 0);

        // upsert seq 15 теперь «до» удаления с seq 20 -> блокируется
        let stale_equal = rec(
            "user_title", "movie:550", "upsert", up,
            "2026-01-02 00:00:00", "deviceA", 15,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &stale_equal).unwrap(),
            ApplyOutcome::Skipped
        );
        assert_eq!(count(&conn, "user_titles"), 0);

        // строго более новый upsert (другая секунда) применяется
        let newer = rec(
            "user_title", "movie:550", "upsert", up,
            "2026-01-03 00:00:00", "deviceA", 21,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &newer).unwrap(),
            ApplyOutcome::Applied
        );
        assert_eq!(count(&conn, "user_titles"), 1);
    }

    #[test]
    fn missing_title_is_deferred_then_applicable() {
        let conn = db();
        let up = rec(
            "user_title", "movie:550", "upsert", Some(r#"{"status":"planned"}"#),
            "2026-01-05 00:00:00", "deviceB", 1,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &up).unwrap(),
            ApplyOutcome::Deferred
        );
        assert_eq!(count(&conn, "user_titles"), 0);

        // заголовок пришёл позже — та же запись теперь применяется
        conn.execute(
            "INSERT INTO titles (tmdb_id, type, title, created_at)
             VALUES (550, 'movie', 'Test', '2026-01-01 00:00:00')",
            [],
        )
        .unwrap();
        assert_eq!(
            apply_remote_change_outcome(&conn, &up).unwrap(),
            ApplyOutcome::Applied
        );
        assert_eq!(count(&conn, "user_titles"), 1);

        // title_metadata без тайтла тоже Deferred
        let meta = rec(
            "title_metadata", "tv:1399", "upsert", Some(r#"{"runtime":50}"#),
            "2026-01-05 00:00:00", "deviceB", 2,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &meta).unwrap(),
            ApplyOutcome::Deferred
        );
    }

    #[test]
    fn local_delete_log_writes_tombstone_with_same_seq() {
        let conn = db();
        crate::sync::log::record_change(
            &conn, "user_title", "movie:999", "delete", None, "2026-01-02 00:00:00",
        )
        .unwrap();
        let (tomb_seq, log_seq): (i64, i64) = conn
            .query_row(
                "SELECT t.seq, (SELECT MAX(seq) FROM sync_log)
                 FROM sync_tombstones t
                 WHERE t.entity_type = 'user_title' AND t.entity_key = 'movie:999'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(tomb_seq, log_seq);

        // upsert, записанный в лог ПОЗЖЕ с тем же updated_at, на пире победит tombstone
        crate::sync::log::record_change(
            &conn, "user_title", "movie:999", "upsert", Some("{}"), "2026-01-02 00:00:00",
        )
        .unwrap();
        let upsert_seq: i64 = conn
            .query_row("SELECT MAX(seq) FROM sync_log", [], |r| r.get(0))
            .unwrap();
        assert!(upsert_seq > tomb_seq);
    }

    #[test]
    fn watch_entry_delete_prevents_rewatch_resurrection() {
        let conn = db();
        conn.execute(
            "INSERT INTO titles (tmdb_id, type, title, created_at)
             VALUES (550, 'movie', 'Test', '2026-01-01 00:00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO user_titles (title_id, status, updated_at)
             VALUES (1, 'completed', '2026-01-01 00:00:00')",
            [],
        )
        .unwrap();
        let payload = r#"{"type":"movie","tmdb_id":550,"watched_at":"2026-01-01 10:00:00","rating":9.0,"notes":"n","is_rewatch":true}"#;
        let key = "movie:550|2026-01-01 10:00:00|1";
        let old_upsert = rec(
            "watch_entry", key, "upsert", Some(payload),
            "2026-01-01 10:00:00", "deviceA", 1,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &old_upsert).unwrap(),
            ApplyOutcome::Applied
        );
        assert_eq!(count(&conn, "watch_entries"), 1);

        let delete = rec(
            "watch_entry", key, "delete", None,
            "2026-01-02 00:00:00", "deviceA", 5,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &delete).unwrap(),
            ApplyOutcome::Applied
        );
        assert_eq!(count(&conn, "watch_entries"), 0);

        // старый upsert (updated_at == watched_at < deleted_at) не воскрешает
        assert_eq!(
            apply_remote_change_outcome(&conn, &old_upsert).unwrap(),
            ApplyOutcome::Skipped
        );
        assert_eq!(count(&conn, "watch_entries"), 0);

        // повторное добавление в ту же секунду: тот же автор, больший seq => upsert побеждает
        let re_add = rec(
            "watch_entry", key, "upsert", Some(payload),
            "2026-01-02 00:00:00", "deviceA", 6,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &re_add).unwrap(),
            ApplyOutcome::Applied
        );
        assert_eq!(count(&conn, "watch_entries"), 1);
    }

    #[test]
    fn achievement_delete_removes_and_blocks_stale_unlock() {
        let conn = db();
        let aid: i64 = conn
            .query_row(
                "SELECT id FROM achievements WHERE code = 'first_step'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO user_achievements (achievement_id, unlocked_at, updated_at)
             VALUES (?1, '2026-01-01 00:00:00', '2026-01-01 00:00:00')",
            [aid],
        )
        .unwrap();

        let delete = rec(
            "user_achievement", "achievement:first_step", "delete", None,
            "2026-01-02 00:00:00", "deviceA", 3,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &delete).unwrap(),
            ApplyOutcome::Applied
        );
        assert_eq!(count(&conn, "user_achievements"), 0);

        let old_unlock = rec(
            "user_achievement", "achievement:first_step", "upsert",
            Some(r#"{"code":"first_step","unlocked_at":"2026-01-01 00:00:00"}"#),
            "2026-01-01 00:00:00", "deviceA", 4,
        );
        assert_eq!(
            apply_remote_change_outcome(&conn, &old_unlock).unwrap(),
            ApplyOutcome::Skipped
        );
        assert_eq!(count(&conn, "user_achievements"), 0);
    }
}
