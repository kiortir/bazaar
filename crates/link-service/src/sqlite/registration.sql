-- Политика и основание проверки сохраняются даже после закрытия комнаты.
CREATE TABLE IF NOT EXISTS meeting_checks (
    meeting_id TEXT PRIMARY KEY NOT NULL REFERENCES meetings(meeting_id),
    policy_version INTEGER NOT NULL,
    registered_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    finish_hash TEXT,
    observed TEXT,
    reason TEXT
);
-- Отдельный экземпляр повторно открытой комнаты не занимает старый слот.
CREATE UNIQUE INDEX IF NOT EXISTS recording_instance ON meetings(server_id,room_id,room_sid) WHERE state='recording';
DROP INDEX IF EXISTS recording_room;
