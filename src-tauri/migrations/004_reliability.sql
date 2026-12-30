-- ============================================================
-- 35mm Club — миграция 004: надёжность XP и данных
-- ============================================================
--
-- XP-журнал делает начисления идемпотентными: повторная отметка
-- серии, переключение статуса туда-обратно или повторное добавление
-- тайтла больше не дают XP заново. Удаление пересмотра умеет
-- откатывать начисление по ключу события.
--

CREATE TABLE IF NOT EXISTS xp_events (
    event_key       TEXT PRIMARY KEY,
    amount          INTEGER NOT NULL,
    created_at      TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE INDEX IF NOT EXISTS idx_xp_events_created ON xp_events(created_at);
