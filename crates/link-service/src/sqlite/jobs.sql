-- Только запуск службы меняет режим. Открытие базы вторым читателем его сохраняет.
CREATE TABLE IF NOT EXISTS processing_policy (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    workers INTEGER NOT NULL CHECK(workers IN (0,1))
);
-- Дополнительные сведения о ходе попытки. Счётчики независимы для каждого этапа.
CREATE TABLE IF NOT EXISTS attempt_progress (
    job_id TEXT NOT NULL,
    fence INTEGER NOT NULL,
    done INTEGER NOT NULL DEFAULT 0,
    total INTEGER NOT NULL DEFAULT 0,
    paused_at_ms INTEGER,
    PRIMARY KEY(job_id, fence),
    FOREIGN KEY(job_id, fence) REFERENCES attempts(job_id, fence)
);
CREATE TABLE IF NOT EXISTS worker_failures (
    device_id TEXT PRIMARY KEY NOT NULL REFERENCES devices(device_id),
    reason TEXT NOT NULL,
    failed_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS source_expiry ON sources(available_until_ms);
CREATE INDEX IF NOT EXISTS attempt_expiry ON attempts(lease_until_ms) WHERE ended_at_ms IS NULL;
CREATE TABLE IF NOT EXISTS direct_availability (
    server_id TEXT NOT NULL REFERENCES servers(id),
    device_id TEXT NOT NULL REFERENCES devices(device_id),
    recording_id TEXT NOT NULL,
    until_ms INTEGER NOT NULL,
    PRIMARY KEY(server_id,device_id,recording_id)
);
CREATE TABLE IF NOT EXISTS direct_failures (
    source_id TEXT NOT NULL REFERENCES devices(device_id),
    target_id TEXT NOT NULL REFERENCES devices(device_id),
    retry_at_ms INTEGER NOT NULL,
    PRIMARY KEY(source_id,target_id)
);
CREATE TABLE IF NOT EXISTS automatic_roles (
    server_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    role TEXT NOT NULL CHECK(role IN ('author','participant','helper')),
    PRIMARY KEY(server_id,device_id,role),
    FOREIGN KEY(server_id,device_id) REFERENCES worker_presence(server_id,device_id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS skipped_offers (
    job_id TEXT NOT NULL REFERENCES jobs(job_id) ON DELETE CASCADE,
    device_id TEXT NOT NULL REFERENCES devices(device_id),
    until_ms INTEGER NOT NULL,
    PRIMARY KEY(job_id,device_id)
);
CREATE INDEX IF NOT EXISTS assignments_by_device ON attempts(device_id,started_at_ms);
DROP VIEW IF EXISTS available_jobs;
DROP VIEW IF EXISTS active_routes;
DROP VIEW IF EXISTS source_options;
DROP VIEW IF EXISTS job_candidates;
DROP VIEW IF EXISTS performer_access;
DROP VIEW IF EXISTS author_jobs;
CREATE VIEW author_jobs AS
SELECT j.*,m.author_id,m.server_id,m.started_at_ms,r.device_id AS source_id,k.key_id,i.bytes
FROM jobs j JOIN meetings m USING(meeting_id)
JOIN recordings r USING(meeting_id,recording_id,input_hash)
JOIN meeting_inputs i USING(meeting_id,recording_id,input_hash)
JOIN meeting_checks c USING(meeting_id)
JOIN attendees a ON a.meeting_id=m.meeting_id AND a.account_id=m.author_id
JOIN meeting_readers u ON u.meeting_id=m.meeting_id AND u.account_id=m.author_id
JOIN devices d ON d.device_id=r.device_id AND d.account_id=m.author_id
JOIN device_keys k ON k.device_id=d.device_id AND k.purpose='sign'
WHERE d.revoked_at_ms IS NULL AND d.confirmed_at_ms IS NOT NULL
    AND k.revoked_at_ms IS NULL AND k.confirmed_at_ms IS NOT NULL
    AND c.reason IS NULL
    AND r.state='sealed' AND m.state IN ('queued','waiting_source');

-- Чтение истории не зависит от разрешения на обработку.
-- Помощнику нужна та же версия согласия, что была при начале встречи.
CREATE VIEW performer_access AS
SELECT r.meeting_id,r.server_id,r.account_id,d.device_id
FROM meeting_readers r JOIN devices d USING(account_id)
WHERE d.confirmed_at_ms IS NOT NULL AND d.revoked_at_ms IS NULL
UNION
SELECT e.meeting_id,e.server_id,e.account_id,e.device_id
FROM eligible_workers e JOIN active_workers w USING(server_id,account_id,device_id,generation)
WHERE NOT EXISTS(SELECT 1 FROM processing_policy WHERE workers=0);

CREATE VIEW job_candidates AS
SELECT j.*,p.account_id AS performer_id,p.device_id AS worker_id,k.key_id AS worker_key
FROM author_jobs j JOIN performer_access p USING(meeting_id,server_id)
JOIN device_keys k ON k.device_id=p.device_id AND k.account_id=p.account_id AND k.purpose='sign'
WHERE k.revoked_at_ms IS NULL AND k.confirmed_at_ms IS NOT NULL
AND (p.device_id=j.source_id OR EXISTS (SELECT 1 FROM device_keys b WHERE b.device_id=p.device_id
    AND b.purpose='box' AND b.revoked_at_ms IS NULL AND b.confirmed_at_ms IS NOT NULL));

CREATE VIEW source_options AS
SELECT s.meeting_id,s.recording_id,s.input_hash,s.device_id,s.available_until_ms,
    d.until_ms AS direct_until,NULL AS permission_id
FROM sources s JOIN meetings m USING(meeting_id)
LEFT JOIN direct_availability d ON d.server_id=m.server_id AND d.device_id=s.device_id AND d.recording_id=s.recording_id
WHERE s.is_primary=1
UNION ALL
SELECT meeting_id,recording_id,input_hash,device_id,until_ms,until_ms,permission_id FROM saved_sources;

CREATE VIEW active_routes AS
SELECT j.*,s.device_id AS sender_id,s.permission_id,min(s.available_until_ms,s.direct_until) AS send_until
FROM job_candidates j JOIN attempts a USING(job_id,fence,device_id)
LEFT JOIN secondary_routes r USING(job_id,fence)
JOIN source_options s USING(meeting_id,recording_id,input_hash)
WHERE s.device_id=coalesce(r.device_id,j.source_id) AND s.permission_id IS r.permission_id
    AND j.worker_id=j.device_id AND j.worker_id<>s.device_id
    AND a.signing_key_id=j.worker_key AND a.ended_at_ms IS NULL
    AND a.stage IN ('assigned','transferring') AND j.state IN ('assigned','transferring')
    AND a.lease_until_ms=j.lease_until_ms;

-- Роль определяется заново при выдаче. Участие во встрече имеет приоритет
-- над ролью помощника, даже если устройство подходит по обоим основаниям.
CREATE VIEW available_jobs AS
SELECT j.*,
    CASE WHEN j.author_id=j.performer_id THEN 'author'
        WHEN EXISTS(SELECT 1 FROM meeting_readers x WHERE x.meeting_id=j.meeting_id AND x.account_id=j.performer_id)
        THEN 'participant' ELSE 'helper' END AS role,
    s.device_id AS sender_id,s.permission_id,
    CASE WHEN j.worker_id=s.device_id THEN s.available_until_ms
        ELSE min(s.available_until_ms,s.direct_until,dst.until_ms) END AS available_until,
    CASE WHEN j.worker_id=s.device_id THEN 0 ELSE coalesce(f.retry_at_ms,0) END AS direct_retry
FROM job_candidates j
JOIN source_options s USING(meeting_id,recording_id,input_hash)
LEFT JOIN direct_availability dst ON dst.server_id=j.server_id AND dst.device_id=j.worker_id AND dst.recording_id=''
LEFT JOIN direct_failures f ON f.source_id=s.device_id AND f.target_id=j.worker_id
WHERE j.state IN ('queued','offered')
    AND ((s.permission_id IS NULL AND s.device_id=j.source_id)
        OR (s.permission_id IS NOT NULL AND j.worker_id NOT IN (j.source_id,s.device_id)))
    AND NOT EXISTS(SELECT 1 FROM worker_failures w WHERE w.device_id=j.worker_id);
