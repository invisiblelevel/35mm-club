-- ============================================================
-- 35mm Club — Миграция 005: sync hardening
-- ============================================================
-- Tombstones для удалений, которые приходят/уходят через Wi-Fi синк.
-- Без них старый upsert с другого устройства «воскрешал» удалённую запись.
--
-- deleted_at — время удаления (SQLite datetime, сравнивается лексикографически),
-- device_id  — автор удаления,
-- seq        — seq delete-события в sync_log автора (для детерминированного
--              разрешения равенства timestamp: более поздняя запись в логе
--              побеждает; см. sync/crdt.rs::tombstone_wins).
--
-- Таблица идемпотентна (IF NOT EXISTS), применяется один раз через
-- apply_migrations() (lead добавляет блок version < 5).
-- ============================================================

CREATE TABLE IF NOT EXISTS sync_tombstones (
    entity_type TEXT NOT NULL,
    entity_key  TEXT NOT NULL,
    deleted_at  TEXT NOT NULL,
    device_id   TEXT NOT NULL,
    seq         INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (entity_type, entity_key)
);

CREATE INDEX IF NOT EXISTS idx_sync_tombstones_deleted_at
    ON sync_tombstones(deleted_at);
