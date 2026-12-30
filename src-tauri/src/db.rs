use rusqlite::{Connection, OptionalExtension, Result};
use std::sync::Mutex;

pub struct Database {
    pub conn: Mutex<Connection>,
}

impl Database {
    pub fn new(path: &str) -> Result<Self> {
        let conn = Connection::open(path)?;

        // WAL + foreign keys
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;
            ",
        )?;

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }
}

/// Применяет миграции.
///
/// 001 — всегда, при каждом старте. Она идемпотентна
/// (CREATE IF NOT EXISTS + INSERT ... ON CONFLICT DO UPDATE),
/// поэтому новые ачивки, дописанные в 001_initial.sql, подтягиваются
/// на всех устройствах при следующем запуске. Данные пользователя не трогаются.
///
/// 002 — только один раз, для устройств, где ещё не применялась.
/// 003 — кэш обложек, тоже один раз.
pub fn apply_migrations(conn: &Connection) -> std::result::Result<(), String> {
    // 001 — ВСЕГДА
    conn.execute_batch(include_str!("../migrations/001_initial.sql"))
        .map_err(|e| format!("001: {}", e))?;

    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;

    if version < 2 {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute_batch(include_str!("../migrations/002_sync.sql"))
            .map_err(|e| format!("002: {}", e))?;
        tx.commit().map_err(|e| e.to_string())?;
    }

    if version < 3 {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute_batch(include_str!("../migrations/003_cover_cache.sql"))
            .map_err(|e| format!("003: {}", e))?;
        tx.execute_batch("PRAGMA user_version = 3").map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
    }

    if version < 4 {
        conn.execute_batch(include_str!("../migrations/004_reliability.sql"))
            .map_err(|e| format!("004: {}", e))?;
        // До версии 1.4 один и тот же тайтл мог добавиться дважды после
        // смены языка (поиск шёл по tmdb_id + type + title). Сливаем такие
        // дубли, сохраняя прогресс/оценку/заметки/дневник, затем закрываем
        // возможность появления новых уникальным индексом.
        repair_duplicate_titles(conn).map_err(|e| format!("004 dedupe: {}", e))?;
        conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_titles_tmdb_type_unique
                 ON titles(tmdb_id, type) WHERE tmdb_id IS NOT NULL;
             PRAGMA user_version = 4;",
        )
        .map_err(|e| format!("004 index: {}", e))?;
    }

    if version < 5 {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        tx.execute_batch(include_str!("../migrations/005_sync_hardening.sql"))
            .map_err(|e| format!("005: {}", e))?;
        tx.execute_batch("PRAGMA user_version = 5").map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
    }

    Ok(())
}

#[derive(Debug)]
struct MergeUt {
    id: i64,
    status: String,
    rating: Option<f64>,
    notes: Option<String>,
    watched: i64,
    started: Option<String>,
    completed: Option<String>,
    added: String,
    updated: String,
}

fn read_ut(conn: &Connection, title_id: i64) -> std::result::Result<Option<MergeUt>, String> {
    conn.query_row(
        "SELECT id, status, rating, notes, anime_episodes_watched, started_at, completed_at, added_at, updated_at
         FROM user_titles WHERE title_id = ?1",
        [title_id],
        |r| {
            Ok(MergeUt {
                id: r.get(0)?,
                status: r.get(1)?,
                rating: r.get(2)?,
                notes: r.get(3)?,
                watched: r.get(4)?,
                started: r.get(5)?,
                completed: r.get(6)?,
                added: r.get(7)?,
                updated: r.get(8)?,
            })
        },
    )
    .optional()
    .map_err(|e| e.to_string())
}

/// Сливает дубликат тайтла `dup` в `canonical` и удаляет дубликат.
fn merge_duplicate_title(tx: &Connection, canonical: i64, dup: i64) -> std::result::Result<(), String> {
    let canon_ut = read_ut(tx, canonical)?;
    let dup_ut = read_ut(tx, dup)?;

    if let Some(d) = dup_ut {
        match canon_ut {
            None => {
                tx.execute("UPDATE user_titles SET title_id = ?1 WHERE id = ?2", (canonical, d.id))
                    .map_err(|e| e.to_string())?;
            }
            Some(c) => {
                // Берём более свежую запись, но watched — максимум, а added_at — минимум.
                let d_newer = d.updated >= c.updated;
                let (status, rating, notes, started, completed, updated) = if d_newer {
                    (d.status, d.rating, d.notes, d.started, d.completed, d.updated)
                } else {
                    (c.status, c.rating, c.notes, c.started, c.completed, c.updated)
                };
                let watched = c.watched.max(d.watched);
                let added = if c.added <= d.added { c.added } else { d.added };
                tx.execute(
                    "UPDATE user_titles SET status = ?1, rating = ?2, notes = ?3,
                        anime_episodes_watched = ?4, started_at = COALESCE(?5, started_at),
                        completed_at = COALESCE(?6, completed_at), added_at = ?7, updated_at = ?8
                     WHERE id = ?9",
                    rusqlite::params![status, rating, notes, watched, started, completed, added, updated, c.id],
                )
                .map_err(|e| e.to_string())?;
                tx.execute("UPDATE watch_entries SET user_title_id = ?1 WHERE user_title_id = ?2", (c.id, d.id))
                    .map_err(|e| e.to_string())?;
                tx.execute(
                    "INSERT OR IGNORE INTO collection_items (collection_id, user_title_id, added_at)
                     SELECT collection_id, ?1, added_at FROM collection_items WHERE user_title_id = ?2",
                    (c.id, d.id),
                )
                .map_err(|e| e.to_string())?;
                tx.execute("DELETE FROM user_titles WHERE id = ?1", [d.id])
                    .map_err(|e| e.to_string())?;
            }
        }
    }

    // Сезоны/эпизоды: переносим в канонический тайтл, разрешая конфликты
    // по номеру сезона/эпизода.
    let dup_seasons: Vec<(i64, i64)> = {
        let mut stmt = tx.prepare("SELECT id, tmdb_season_number FROM seasons WHERE title_id = ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map([dup], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows
    };
    for (dup_season_id, season_no) in dup_seasons {
        let canon_season: Option<i64> = tx
            .query_row(
                "SELECT id FROM seasons WHERE title_id = ?1 AND tmdb_season_number = ?2",
                (canonical, season_no),
                |r| r.get(0),
            )
            .ok();
        match canon_season {
            None => {
                tx.execute("UPDATE seasons SET title_id = ?1 WHERE id = ?2", (canonical, dup_season_id))
                    .map_err(|e| e.to_string())?;
            }
            Some(canon_season_id) => {
                let dup_eps: Vec<(i64, i64)> = {
                    let mut stmt = tx.prepare("SELECT id, tmdb_episode_number FROM episodes WHERE season_id = ?1")
                        .map_err(|e| e.to_string())?;
                    let rows = stmt.query_map([dup_season_id], |r| Ok((r.get(0)?, r.get(1)?)))
                        .map_err(|e| e.to_string())?
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .map_err(|e| e.to_string())?;
                    rows
                };
                for (dup_ep_id, ep_no) in dup_eps {
                    let canon_ep: Option<i64> = tx
                        .query_row(
                            "SELECT id FROM episodes WHERE season_id = ?1 AND tmdb_episode_number = ?2",
                            (canon_season_id, ep_no),
                            |r| r.get(0),
                        )
                        .ok();
                    match canon_ep {
                        None => {
                            tx.execute("UPDATE episodes SET season_id = ?1 WHERE id = ?2", (canon_season_id, dup_ep_id))
                                .map_err(|e| e.to_string())?;
                        }
                        Some(canon_ep_id) => {
                            tx.execute(
                                "INSERT OR IGNORE INTO user_episodes (episode_id, watched_at)
                                 SELECT ?1, watched_at FROM user_episodes WHERE episode_id = ?2",
                                (canon_ep_id, dup_ep_id),
                            )
                            .map_err(|e| e.to_string())?;
                        }
                    }
                }
            }
        }
    }

    // metadata / cast / directors
    let canon_meta: i64 = tx
        .query_row("SELECT COUNT(*) FROM title_metadata WHERE title_id = ?1", [canonical], |r| r.get(0))
        .unwrap_or(0);
    if canon_meta == 0 {
        let _ = tx.execute("UPDATE title_metadata SET title_id = ?1 WHERE title_id = ?2", (canonical, dup));
    }
    let _ = tx.execute(
        "INSERT OR IGNORE INTO title_cast (title_id, person_id) SELECT ?1, person_id FROM title_cast WHERE title_id = ?2",
        (canonical, dup),
    );
    let _ = tx.execute(
        "INSERT OR IGNORE INTO title_directors (title_id, person_id) SELECT ?1, person_id FROM title_directors WHERE title_id = ?2",
        (canonical, dup),
    );

    tx.execute("DELETE FROM titles WHERE id = ?1", [dup])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Находит группы дублей titles(tmdb_id, type) и сливает их.
pub fn repair_duplicate_titles(conn: &Connection) -> std::result::Result<(), String> {
    let groups: Vec<(i64, String)> = {
        let mut stmt = conn
            .prepare(
                "SELECT tmdb_id, type FROM titles WHERE tmdb_id IS NOT NULL
                 GROUP BY tmdb_id, type HAVING COUNT(*) > 1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows
    };
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    for (ext_id, type_field) in groups {
        let ids: Vec<i64> = {
            let mut stmt = tx
                .prepare("SELECT id FROM titles WHERE tmdb_id = ?1 AND type = ?2 ORDER BY id")
                .map_err(|e| e.to_string())?;
            let rows = stmt.query_map((ext_id, &type_field), |r| r.get(0))
                .map_err(|e| e.to_string())?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            rows
        };
        if ids.len() < 2 { continue; }
        let mut canonical = ids[0];
        for id in &ids {
            if read_ut(&tx, *id)?.is_some() {
                canonical = *id;
                break;
            }
        }
        for id in ids {
            if id != canonical {
                merge_duplicate_title(&tx, canonical, id)?;
            }
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}
