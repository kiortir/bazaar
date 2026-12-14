-- Хеш сессии используется только для сравнения. Выход удаляет и неиспользованные вызовы.
CREATE TABLE IF NOT EXISTS device_challenges (
    id TEXT PRIMARY KEY NOT NULL,
    account_id TEXT NOT NULL REFERENCES accounts(id),
    session_hash BLOB NOT NULL REFERENCES sessions(token_hash) ON DELETE CASCADE,
    issued_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS challenges_by_time ON device_challenges(issued_at_ms);
CREATE INDEX IF NOT EXISTS challenges_by_session ON device_challenges(session_hash, issued_at_ms);
