-- Доверяем только тому снимку, чей запрос целиком укладывается в окно.
CREATE TABLE IF NOT EXISTS room_samples (
    server_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    room_sid TEXT NOT NULL,
    connection_id TEXT NOT NULL,
    account_id TEXT NOT NULL REFERENCES accounts(id),
    requested_ms INTEGER NOT NULL,
    received_ms INTEGER NOT NULL CHECK(received_ms >= requested_ms),
    PRIMARY KEY(server_id,room_id,room_sid,connection_id,requested_ms,received_ms),
    FOREIGN KEY(server_id,room_id) REFERENCES rooms(server_id,id)
);
CREATE INDEX IF NOT EXISTS room_sample_time ON room_samples(server_id,room_id,room_sid,received_ms);
CREATE INDEX IF NOT EXISTS room_by_name ON rooms(server_id || '-' || id);
CREATE INDEX IF NOT EXISTS room_event_connection ON room_events(server_id,room_id,room_sid,connection_id,kind);
