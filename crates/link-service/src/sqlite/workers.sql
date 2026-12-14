-- Версия изменяется при каждой паузе и возобновлении внутри одного назначения.
CREATE TABLE IF NOT EXISTS worker_controls (
    server_id TEXT NOT NULL,
    account_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK(revision > 0),
    paused INTEGER NOT NULL CHECK(paused IN (0,1)),
    changed_at_ms INTEGER NOT NULL,
    PRIMARY KEY(server_id,account_id,device_id,generation),
    FOREIGN KEY(server_id,account_id,device_id,generation) REFERENCES worker_consent(server_id,account_id,device_id,generation)
);

CREATE VIEW IF NOT EXISTS active_workers AS
SELECT w.server_id,w.account_id,w.device_id,w.generation,x.revision,a.display_name,
       max(w.assigned_at_ms,c.accepted_at_ms,x.changed_at_ms,d.confirmed_at_ms) AS active_since
FROM team_workers w
JOIN worker_consent c USING(server_id,account_id,device_id,generation)
JOIN worker_controls x USING(server_id,account_id,device_id,generation)
JOIN members m USING(server_id,account_id)
JOIN devices d USING(account_id,device_id)
JOIN accounts a ON a.id=w.account_id
WHERE w.revoked_at_ms IS NULL AND c.revoked_at_ms IS NULL AND x.paused=0
  AND d.confirmed_at_ms IS NOT NULL AND d.revoked_at_ms IS NULL;

CREATE VIEW IF NOT EXISTS worker_candidates AS
SELECT m.server_id,a.id AS account_id,a.username,a.display_name,d.device_id,
       COALESCE(w.generation,0) AS generation,COALESCE(x.revision,0) AS revision,
       CASE WHEN w.generation IS NULL OR w.revoked_at_ms IS NOT NULL OR c.revoked_at_ms IS NOT NULL THEN 'unassigned'
            WHEN c.generation IS NULL OR x.revision IS NULL THEN 'pending'
            WHEN x.paused=1 THEN 'paused' ELSE 'active' END AS status
FROM members m JOIN devices d USING(account_id) JOIN accounts a ON a.id=m.account_id
LEFT JOIN team_workers w ON w.server_id=m.server_id AND w.account_id=m.account_id AND w.device_id=d.device_id
 AND w.generation=(SELECT max(t.generation) FROM team_workers t WHERE t.server_id=m.server_id AND t.device_id=d.device_id AND t.account_id=m.account_id)
LEFT JOIN worker_consent c ON (c.server_id,c.account_id,c.device_id,c.generation)=(w.server_id,w.account_id,w.device_id,w.generation)
LEFT JOIN worker_controls x ON (x.server_id,x.account_id,x.device_id,x.generation)=(w.server_id,w.account_id,w.device_id,w.generation)
WHERE d.confirmed_at_ms IS NOT NULL AND d.revoked_at_ms IS NULL;
