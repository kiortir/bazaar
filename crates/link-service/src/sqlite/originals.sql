-- Отдельный идентификатор выдачи не связан с назначением распознавателя.
CREATE TABLE IF NOT EXISTS original_permits (
    grant_id TEXT PRIMARY KEY NOT NULL,
    meeting_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'original' CHECK(kind='original'),
    source_device_id TEXT NOT NULL REFERENCES devices(device_id),
    recording_id TEXT NOT NULL REFERENCES recordings(recording_id),
    wav_sha256 TEXT NOT NULL CHECK(length(wav_sha256)=64),
    bytes INTEGER NOT NULL CHECK(bytes>0),
    UNIQUE(meeting_id,account_id),
    FOREIGN KEY(meeting_id,account_id,kind) REFERENCES audio_grants(meeting_id,account_id,kind) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS original_downloads(
    grant_id TEXT PRIMARY KEY NOT NULL REFERENCES original_permits(grant_id) ON DELETE CASCADE,
    download_id TEXT UNIQUE NOT NULL,
    target_device_id TEXT NOT NULL REFERENCES devices(device_id),
    until_ms INTEGER NOT NULL,
    saved_at_ms INTEGER
);

CREATE VIEW IF NOT EXISTS active_originals AS
SELECT p.*,m.author_id,m.server_id FROM original_permits p
JOIN audio_grants g USING(meeting_id,account_id,kind)
JOIN meetings m USING(meeting_id)
JOIN meeting_checks c USING(meeting_id)
JOIN meeting_inputs i USING(meeting_id,recording_id)
JOIN recordings r USING(meeting_id,recording_id,input_hash)
JOIN meeting_readers a ON a.meeting_id=m.meeting_id AND a.account_id=m.author_id
JOIN meeting_readers b ON b.meeting_id=m.meeting_id AND b.account_id=p.account_id
JOIN devices d ON d.account_id=m.author_id AND d.device_id=p.source_device_id
WHERE g.revoked_at_ms IS NULL AND c.reason IS NULL AND r.state='sealed'
    AND r.device_id=d.device_id AND d.confirmed_at_ms IS NOT NULL AND d.revoked_at_ms IS NULL
    AND m.author_id<>p.account_id AND m.state NOT IN ('recording','verifying','incomplete');

CREATE VIEW IF NOT EXISTS live_downloads AS
SELECT p.*,d.download_id,d.target_device_id,d.until_ms,m.duration_ms,i.tracks
FROM active_originals p JOIN original_downloads d USING(grant_id)
JOIN meetings m USING(meeting_id) JOIN meeting_inputs i USING(meeting_id,recording_id)
JOIN devices t ON t.device_id=d.target_device_id AND t.account_id=p.account_id
WHERE d.saved_at_ms IS NULL AND t.revoked_at_ms IS NULL AND t.confirmed_at_ms IS NOT NULL;

-- Отдельное разрешение автора. До команды владельца копии срок равен нулю.
CREATE TABLE IF NOT EXISTS original_sources (
    grant_id TEXT PRIMARY KEY NOT NULL REFERENCES original_downloads(grant_id) ON DELETE CASCADE,
    permission_id TEXT UNIQUE NOT NULL,
    until_ms INTEGER NOT NULL DEFAULT 0
);

-- Отзыв не переключает уже назначенную попытку на другой компьютер.
CREATE TABLE IF NOT EXISTS secondary_routes (
    job_id TEXT NOT NULL,
    fence INTEGER NOT NULL,
    device_id TEXT NOT NULL REFERENCES devices(device_id),
    permission_id TEXT NOT NULL,
    PRIMARY KEY(job_id,fence),
    FOREIGN KEY(job_id,fence) REFERENCES attempts(job_id,fence) ON DELETE CASCADE
);

CREATE VIEW IF NOT EXISTS saved_sources AS
SELECT p.meeting_id,p.recording_id,p.account_id,p.server_id,p.grant_id,p.wav_sha256,
    i.input_hash,d.target_device_id AS device_id,x.permission_id,x.until_ms
FROM active_originals p JOIN original_downloads d USING(grant_id)
JOIN original_sources x USING(grant_id)
JOIN meeting_inputs i USING(meeting_id,recording_id)
JOIN devices t ON t.device_id=d.target_device_id AND t.account_id=p.account_id
WHERE d.saved_at_ms IS NOT NULL AND t.revoked_at_ms IS NULL AND t.confirmed_at_ms IS NOT NULL;
