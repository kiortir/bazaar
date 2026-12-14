-- Схема 4. Время UTC в миллисекундах. Сессии прежней схемы остаются в секундах.
-- Только открытые ключи и зашифрованные публикации. Здесь нет путей и аудио.
CREATE TABLE devices (
    device_id TEXT PRIMARY KEY NOT NULL,
    account_id TEXT NOT NULL REFERENCES accounts(id),
    confirmed_at_ms INTEGER,
    revoked_at_ms INTEGER,
    version INTEGER NOT NULL CHECK(version > 0),
    UNIQUE(account_id, device_id)
);
CREATE TABLE device_keys (
    key_id TEXT PRIMARY KEY NOT NULL,
    account_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    purpose TEXT NOT NULL CHECK(purpose IN ('sign', 'box')),
    public_key BLOB NOT NULL UNIQUE CHECK(length(public_key) = 32),
    version INTEGER NOT NULL CHECK(version > 0),
    confirmed_at_ms INTEGER,
    revoked_at_ms INTEGER,
    FOREIGN KEY(account_id, device_id) REFERENCES devices(account_id, device_id),
    UNIQUE(device_id, purpose, version),
    UNIQUE(device_id, key_id)
);
CREATE UNIQUE INDEX current_device_key ON device_keys(device_id, purpose)
    WHERE confirmed_at_ms IS NOT NULL AND revoked_at_ms IS NULL;

CREATE TABLE team_workers (
    server_id TEXT NOT NULL REFERENCES servers(id),
    account_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation > 0),
    assigned_at_ms INTEGER NOT NULL,
    revoked_at_ms INTEGER,
    PRIMARY KEY(server_id, account_id, device_id, generation),
    FOREIGN KEY(account_id, device_id) REFERENCES devices(account_id, device_id)
);
CREATE UNIQUE INDEX current_worker ON team_workers(server_id, device_id) WHERE revoked_at_ms IS NULL;
CREATE TABLE worker_consent (
    server_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    accepted_at_ms INTEGER NOT NULL,
    revoked_at_ms INTEGER,
    PRIMARY KEY(server_id, account_id, device_id, generation),
    FOREIGN KEY(server_id, account_id, device_id, generation)
        REFERENCES team_workers(server_id, account_id, device_id, generation)
);

CREATE TABLE room_events (
    event_id TEXT PRIMARY KEY NOT NULL,
    server_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    room_sid TEXT NOT NULL,
    connection_id TEXT,
    account_id TEXT REFERENCES accounts(id),
    kind TEXT NOT NULL,
    evidence TEXT NOT NULL,
    happened_at_ms INTEGER NOT NULL,
    FOREIGN KEY(server_id, room_id) REFERENCES rooms(server_id, id)
);
CREATE INDEX room_event_time ON room_events(server_id, room_id, room_sid, happened_at_ms);
CREATE TABLE presence_intervals (
    server_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    room_sid TEXT NOT NULL,
    connection_id TEXT NOT NULL,
    account_id TEXT NOT NULL REFERENCES accounts(id),
    joined_at_ms INTEGER NOT NULL,
    left_at_ms INTEGER CHECK(left_at_ms >= joined_at_ms),
    evidence TEXT NOT NULL,
    PRIMARY KEY(server_id, room_id, room_sid, connection_id, joined_at_ms),
    FOREIGN KEY(server_id, room_id) REFERENCES rooms(server_id, id)
);
CREATE INDEX presence_by_room ON presence_intervals(server_id, room_id, room_sid, joined_at_ms, left_at_ms);

CREATE TABLE meetings (
    meeting_id TEXT PRIMARY KEY NOT NULL,
    server_id TEXT NOT NULL,
    room_id TEXT NOT NULL,
    room_sid TEXT NOT NULL,
    author_id TEXT NOT NULL REFERENCES accounts(id),
    started_at_ms INTEGER NOT NULL,
    duration_ms INTEGER CHECK(duration_ms > 0),
    state TEXT NOT NULL,
    roster_version INTEGER NOT NULL DEFAULT 1 CHECK(roster_version > 0),
    visible_revision INTEGER,
    FOREIGN KEY(server_id, room_id) REFERENCES rooms(server_id, id),
    FOREIGN KEY(meeting_id, visible_revision) REFERENCES transcript_versions(meeting_id, revision),
    UNIQUE(meeting_id, server_id)
);
CREATE INDEX meetings_by_time ON meetings(server_id, started_at_ms, meeting_id);
CREATE TABLE recordings (
    recording_id TEXT PRIMARY KEY NOT NULL,
    meeting_id TEXT NOT NULL REFERENCES meetings(meeting_id),
    device_id TEXT NOT NULL REFERENCES devices(device_id),
    started_at_ms INTEGER NOT NULL,
    duration_ms INTEGER CHECK(duration_ms > 0),
    state TEXT NOT NULL,
    input_hash TEXT CHECK(length(input_hash) = 64),
    UNIQUE(meeting_id, recording_id, input_hash)
);
CREATE TABLE attendees (
    meeting_id TEXT NOT NULL REFERENCES meetings(meeting_id),
    account_id TEXT NOT NULL REFERENCES accounts(id),
    evidence TEXT NOT NULL,
    confirmed_at_ms INTEGER NOT NULL,
    PRIMARY KEY(meeting_id, account_id)
);
CREATE INDEX meetings_by_attendee ON attendees(account_id, meeting_id);
CREATE TABLE eligible_workers (
    meeting_id TEXT NOT NULL,
    server_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    PRIMARY KEY(meeting_id, device_id),
    FOREIGN KEY(meeting_id, server_id) REFERENCES meetings(meeting_id, server_id),
    FOREIGN KEY(server_id, account_id, device_id, generation)
        REFERENCES worker_consent(server_id, account_id, device_id, generation)
);
CREATE TABLE audio_grants (
    meeting_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('flac','original')),
    granted_at_ms INTEGER NOT NULL,
    revoked_at_ms INTEGER,
    PRIMARY KEY(meeting_id, account_id, kind),
    FOREIGN KEY(meeting_id, account_id) REFERENCES attendees(meeting_id, account_id)
);

CREATE TABLE sources (
    meeting_id TEXT NOT NULL,
    recording_id TEXT NOT NULL,
    input_hash TEXT NOT NULL,
    device_id TEXT NOT NULL REFERENCES devices(device_id),
    is_primary INTEGER NOT NULL CHECK(is_primary IN (0,1)),
    available_until_ms INTEGER NOT NULL,
    PRIMARY KEY(recording_id, input_hash, device_id),
    FOREIGN KEY(meeting_id, recording_id, input_hash)
        REFERENCES recordings(meeting_id, recording_id, input_hash)
);
CREATE UNIQUE INDEX primary_source ON sources(meeting_id, input_hash) WHERE is_primary = 1;
CREATE TABLE worker_presence (
    server_id TEXT NOT NULL REFERENCES servers(id),
    device_id TEXT NOT NULL REFERENCES devices(device_id),
    state TEXT NOT NULL,
    available_until_ms INTEGER NOT NULL,
    PRIMARY KEY(server_id, device_id)
);
CREATE INDEX available_workers ON worker_presence(server_id, state, available_until_ms);

CREATE TABLE jobs (
    job_id TEXT PRIMARY KEY NOT NULL,
    meeting_id TEXT NOT NULL,
    recording_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision > 0),
    input_hash TEXT NOT NULL,
    state TEXT NOT NULL,
    fence INTEGER NOT NULL DEFAULT 0 CHECK(fence >= 0),
    device_id TEXT REFERENCES devices(device_id),
    lease_until_ms INTEGER,
    retry_at_ms INTEGER,
    reason TEXT,
    UNIQUE(meeting_id, revision),
    UNIQUE(job_id, meeting_id, revision, input_hash),
    FOREIGN KEY(meeting_id, recording_id, input_hash) REFERENCES recordings(meeting_id, recording_id, input_hash)
);
CREATE INDEX jobs_ready ON jobs(state, retry_at_ms);
CREATE INDEX jobs_expiring ON jobs(state, lease_until_ms);
CREATE TABLE attempts (
    job_id TEXT NOT NULL REFERENCES jobs(job_id),
    fence INTEGER NOT NULL CHECK(fence > 0),
    device_id TEXT NOT NULL,
    signing_key_id TEXT NOT NULL,
    stage TEXT NOT NULL,
    started_at_ms INTEGER NOT NULL,
    lease_until_ms INTEGER NOT NULL,
    ended_at_ms INTEGER,
    reason TEXT,
    PRIMARY KEY(job_id, fence),
    FOREIGN KEY(device_id, signing_key_id) REFERENCES device_keys(device_id, key_id)
);
CREATE UNIQUE INDEX active_attempt_device ON attempts(device_id) WHERE ended_at_ms IS NULL;
CREATE UNIQUE INDEX active_attempt_job ON attempts(job_id) WHERE ended_at_ms IS NULL;

CREATE TABLE transcript_versions (
    meeting_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    job_id TEXT NOT NULL,
    fence INTEGER NOT NULL,
    input_hash TEXT NOT NULL,
    performer_id TEXT NOT NULL REFERENCES accounts(id),
    roster_version INTEGER NOT NULL CHECK(roster_version > 0),
    published_at_ms INTEGER NOT NULL,
    nonce BLOB NOT NULL CHECK(length(nonce) = 24),
    ciphertext BLOB NOT NULL CHECK(length(ciphertext) > 16),
    digest TEXT NOT NULL CHECK(length(digest) = 64),
    signature BLOB NOT NULL CHECK(length(signature) = 64),
    PRIMARY KEY(meeting_id, revision),
    FOREIGN KEY(job_id, meeting_id, revision, input_hash) REFERENCES jobs(job_id, meeting_id, revision, input_hash),
    FOREIGN KEY(job_id, fence) REFERENCES attempts(job_id, fence)
);
CREATE TABLE key_boxes (
    meeting_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    account_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    key_id TEXT NOT NULL,
    sender_key_id TEXT NOT NULL REFERENCES device_keys(key_id),
    header_hash TEXT NOT NULL CHECK(length(header_hash) = 64),
    sealed_key BLOB NOT NULL CHECK(length(sealed_key) = 112),
    signature BLOB NOT NULL CHECK(length(signature) = 64),
    PRIMARY KEY(meeting_id, revision, key_id),
    FOREIGN KEY(meeting_id, revision) REFERENCES transcript_versions(meeting_id, revision),
    FOREIGN KEY(meeting_id, account_id) REFERENCES attendees(meeting_id, account_id),
    FOREIGN KEY(account_id, device_id) REFERENCES devices(account_id, device_id),
    FOREIGN KEY(device_id, key_id) REFERENCES device_keys(device_id, key_id)
);
CREATE TABLE changes (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    server_id TEXT NOT NULL REFERENCES servers(id),
    scope TEXT NOT NULL,
    kind TEXT NOT NULL,
    object_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    changed_at_ms INTEGER NOT NULL
);
CREATE INDEX changes_by_scope ON changes(server_id, scope, sequence);
CREATE TABLE idempotency (
    account_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    path TEXT NOT NULL,
    command_id TEXT NOT NULL,
    request_hash TEXT NOT NULL CHECK(length(request_hash) = 64),
    receipt_id TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY(account_id, device_id, path, command_id),
    FOREIGN KEY(account_id, device_id) REFERENCES devices(account_id, device_id)
);
