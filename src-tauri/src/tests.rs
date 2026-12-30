use rusqlite::Connection;

fn fresh_db() -> Connection {
    let conn = Connection::open_in_memory().expect("open in-memory db");
    conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
    crate::db::apply_migrations(&conn).expect("apply migrations");
    conn
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn migrations_apply_and_are_idempotent() {
    let conn = fresh_db();
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(version, 5);
    assert!(count(&conn, "SELECT COUNT(*) FROM achievements") >= 300);
    let achievements_before = count(&conn, "SELECT COUNT(*) FROM achievements");
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM xp_events"), 0);
    // A second run must not fail on existing tables/indexes or duplicate seed rows.
    crate::db::apply_migrations(&conn).expect("re-apply migrations");
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM achievements"), achievements_before);
}

#[test]
fn xp_events_are_idempotent_and_revocable() {
    let conn = fresh_db();
    assert!(crate::achievements::award_xp_once(&conn, "test:event", 10).unwrap());
    assert!(!crate::achievements::award_xp_once(&conn, "test:event", 10).unwrap());
    let xp: i64 = conn.query_row("SELECT xp FROM user_profile WHERE id = 1", [], |r| r.get(0)).unwrap();
    assert_eq!(xp, 10);
    crate::achievements::revoke_xp_event(&conn, "test:event").unwrap();
    let xp: i64 = conn.query_row("SELECT xp FROM user_profile WHERE id = 1", [], |r| r.get(0)).unwrap();
    assert_eq!(xp, 0);
    // Revoking again is a harmless no-op.
    crate::achievements::revoke_xp_event(&conn, "test:event").unwrap();
}

#[test]
fn duplicate_titles_are_merged_without_losing_progress() {
    let conn = fresh_db();
    conn.execute_batch("DROP INDEX IF EXISTS idx_titles_tmdb_type_unique;").unwrap();
    conn.execute("INSERT INTO titles (tmdb_id, type, title) VALUES (777, 'movie', 'Dune')", []).unwrap();
    let first_title = conn.last_insert_rowid();
    conn.execute("INSERT INTO user_titles (title_id, status, rating, notes, updated_at) VALUES (?1, 'watching', 7.5, 'old note', '2026-01-01 00:00:00')", [first_title]).unwrap();
    let first_ut = conn.last_insert_rowid();

    conn.execute("INSERT INTO titles (tmdb_id, type, title) VALUES (777, 'movie', 'Дюна')", []).unwrap();
    let second_title = conn.last_insert_rowid();
    conn.execute("INSERT INTO user_titles (title_id, status, rating, notes, updated_at) VALUES (?1, 'completed', 9.0, 'new note', '2026-02-01 00:00:00')", [second_title]).unwrap();
    let second_ut = conn.last_insert_rowid();
    conn.execute("INSERT INTO watch_entries (user_title_id, watched_at, notes, is_rewatch) VALUES (?1, '2026-02-01 00:00:00', 'watch', 0)", [second_ut]).unwrap();
    conn.execute("INSERT INTO collections (uuid, name) VALUES ('coll-1', 'Favourites')", []).unwrap();
    let coll = conn.last_insert_rowid();
    conn.execute("INSERT INTO collection_items (collection_id, user_title_id) VALUES (?1, ?2)", rusqlite::params![coll, second_ut]).unwrap();

    crate::db::repair_duplicate_titles(&conn).unwrap();

    assert_eq!(count(&conn, "SELECT COUNT(*) FROM titles WHERE tmdb_id = 777 AND type = 'movie'"), 1);
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM user_titles"), 1);
    let (status, rating, notes): (String, f64, String) = conn
        .query_row("SELECT status, rating, notes FROM user_titles", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    // The newer record's status/rating/notes win.
    assert_eq!(status, "completed");
    assert_eq!(rating, 9.0);
    assert_eq!(notes, "new note");
    // Watch history and collection membership survive the merge.
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM watch_entries"), 1);
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM collection_items"), 1);
    let _ = (first_ut, second_ut);
}

fn seed_full_library(conn: &Connection) {
    conn.execute("INSERT INTO titles (tmdb_id, type, title, original_title, year, overview, runtime) VALUES (550, 'movie', 'Fight Club', 'Fight Club', 1999, 'desc', 139)", []).unwrap();
    let movie_title = conn.last_insert_rowid();
    conn.execute("INSERT INTO title_metadata (title_id, cast_ids, director_ids, runtime, release_year) VALUES (?1, '[1,2]', '[3]', 139, 1999)", [movie_title]).unwrap();
    conn.execute("INSERT INTO user_titles (title_id, status, rating, notes, added_at, updated_at) VALUES (?1, 'completed', 9.5, 'must not be lost', '2026-01-02 03:04:05', '2026-01-02 03:04:05')", [movie_title]).unwrap();
    let movie_ut = conn.last_insert_rowid();
    conn.execute("INSERT INTO watch_entries (user_title_id, watched_at, notes, is_rewatch) VALUES (?1, '2026-01-02 03:04:05', 'first watch', 0)", [movie_ut]).unwrap();
    conn.execute("INSERT INTO watch_entries (user_title_id, watched_at, notes, is_rewatch) VALUES (?1, '2026-01-03 03:04:05', 'rewatch', 1)", [movie_ut]).unwrap();

    conn.execute("INSERT INTO titles (tmdb_id, type, title, episodes_total) VALUES (1399, 'tv', 'Game of Thrones', 2)", []).unwrap();
    let tv_title = conn.last_insert_rowid();
    conn.execute("INSERT INTO user_titles (title_id, status) VALUES (?1, 'watching')", [tv_title]).unwrap();
    let _tv_ut = conn.last_insert_rowid();
    conn.execute("INSERT INTO seasons (title_id, tmdb_season_number, name, episode_count) VALUES (?1, 1, 'Season 1', 2)", [tv_title]).unwrap();
    let season = conn.last_insert_rowid();
    conn.execute("INSERT INTO episodes (season_id, tmdb_episode_number, name) VALUES (?1, 1, 'Winter Is Coming')", [season]).unwrap();
    let ep1 = conn.last_insert_rowid();
    conn.execute("INSERT INTO episodes (season_id, tmdb_episode_number, name) VALUES (?1, 2, 'The Kingsroad')", [season]).unwrap();
    conn.execute("INSERT INTO user_episodes (episode_id, watched_at) VALUES (?1, '2026-01-04 10:00:00')", [ep1]).unwrap();

    conn.execute("INSERT INTO collections (uuid, name, description) VALUES ('uuid-collection-1', 'Favourites', 'Best films')", []).unwrap();
    let coll = conn.last_insert_rowid();
    conn.execute("INSERT INTO collection_items (collection_id, user_title_id) VALUES (?1, ?2)", rusqlite::params![coll, movie_ut]).unwrap();
    conn.execute("INSERT INTO user_achievements (achievement_id, unlocked_at) SELECT id, '2026-01-05 12:00:00' FROM achievements WHERE code = 'first_step'", []).unwrap();
    conn.execute("INSERT INTO xp_events (event_key, amount) VALUES ('title_completed:1', 15)", []).unwrap();
    conn.execute("UPDATE user_profile SET xp = 123, total_watch_minutes = 139, username = 'Tester' WHERE id = 1", []).unwrap();
}

#[test]
fn backup_v2_roundtrip_preserves_progress_notes_and_episodes() {
    let source = fresh_db();
    seed_full_library(&source);
    let json = crate::backup::export_data(&source).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["version"], 2);

    let target = fresh_db();
    crate::backup::import_data(&target, &json).unwrap();

    assert_eq!(count(&target, "SELECT COUNT(*) FROM titles"), 2);
    assert_eq!(count(&target, "SELECT COUNT(*) FROM user_titles"), 2);
    assert_eq!(count(&target, "SELECT COUNT(*) FROM watch_entries"), 2);
    assert_eq!(count(&target, "SELECT COUNT(*) FROM user_episodes"), 1);
    assert_eq!(count(&target, "SELECT COUNT(*) FROM collection_items"), 1);
    assert_eq!(count(&target, "SELECT COUNT(*) FROM user_achievements"), 1);
    assert_eq!(count(&target, "SELECT COUNT(*) FROM xp_events"), 1);
    let notes: String = target.query_row("SELECT notes FROM user_titles WHERE notes IS NOT NULL LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(notes, "must not be lost");
    let watched_at: String = target.query_row("SELECT watched_at FROM user_episodes LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(watched_at, "2026-01-04 10:00:00");
    let username: String = target.query_row("SELECT username FROM user_profile WHERE id = 1", [], |r| r.get(0)).unwrap();
    assert_eq!(username, "Tester");
}

#[test]
fn invalid_backup_does_not_wipe_existing_library() {
    let conn = fresh_db();
    seed_full_library(&conn);
    let before = count(&conn, "SELECT COUNT(*) FROM titles");
    let err = crate::backup::import_data(&conn, r#"{"version":2,"titles":"oops"}"#);
    assert!(err.is_err());
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM titles"), before);
    let err = crate::backup::import_data(&conn, "not json");
    assert!(err.is_err());
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM titles"), before);
}

#[test]
fn old_v1_backup_still_imports_titles_and_diary() {
    let conn = fresh_db();
    let v1 = r#"{
      "profile":{"username":"Old","xp":10,"total_watch_minutes":0},
      "titles":[{"tmdb_id":550,"type":"movie","title":"Fight Club","status":"completed","rating":9.0,"added_at":"2025-01-01 00:00:00"}],
      "achievements":[],
      "diary":[{"watched_at":"2025-01-01 00:00:00","rating":9.0,"notes":null,"is_rewatch":false,"tmdb_id":550}],
      "collections":[{"name":"Old list","description":null,"tmdb_ids":[550]}]
    }"#;
    crate::backup::import_data(&conn, v1).unwrap();
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM titles"), 1);
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM watch_entries"), 1);
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM collection_items"), 1);
}
