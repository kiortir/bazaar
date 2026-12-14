-- Дополнение схемы 4 для уже созданных баз пилота.
CREATE TABLE IF NOT EXISTS meeting_inputs (
    meeting_id TEXT PRIMARY KEY NOT NULL,
    recording_id TEXT NOT NULL,
    input_hash TEXT NOT NULL,
    format_version INTEGER NOT NULL CHECK(format_version = 1),
    bytes INTEGER NOT NULL CHECK(bytes > 0),
    tracks INTEGER NOT NULL CHECK(tracks > 0),
    roster_version INTEGER NOT NULL CHECK(roster_version > 0),
    registered_at_ms INTEGER NOT NULL,
    FOREIGN KEY(meeting_id,recording_id,input_hash)
        REFERENCES recordings(meeting_id,recording_id,input_hash)
);
