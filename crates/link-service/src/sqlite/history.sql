-- Один ключ на базу. Отметка удаления не позволяет принять курсор с пропуском.
CREATE TABLE IF NOT EXISTS history_clock(
    id INTEGER PRIMARY KEY CHECK(id=1),
    secret BLOB NOT NULL CHECK(length(secret)=32),
    floor INTEGER NOT NULL
);
INSERT OR IGNORE INTO history_clock VALUES(1,randomblob(32),0);
CREATE TRIGGER IF NOT EXISTS deleted_change AFTER DELETE ON changes BEGIN
    UPDATE history_clock SET floor=max(floor,OLD.sequence) WHERE id=1;
END;
CREATE INDEX IF NOT EXISTS changes_by_account ON changes(scope,sequence);
CREATE TABLE IF NOT EXISTS history_exits(
    server_id TEXT NOT NULL, account_id TEXT NOT NULL, at_ms INTEGER NOT NULL,
    PRIMARY KEY(server_id,account_id)
);
-- Выход и повторное вступление могут попасть в одну секунду.
CREATE VIEW IF NOT EXISTS meeting_readers AS
SELECT m.meeting_id,m.server_id,u.account_id FROM meetings m
JOIN members u ON u.server_id=m.server_id
LEFT JOIN history_exits x ON x.server_id=m.server_id AND x.account_id=u.account_id
WHERE u.created_at<=m.started_at_ms/1000 AND (x.at_ms IS NULL OR x.at_ms<m.started_at_ms)
AND (m.author_id=u.account_id OR (m.state NOT IN ('recording','verifying','incomplete')
    AND EXISTS(SELECT 1 FROM attendees a WHERE a.meeting_id=m.meeting_id AND a.account_id=u.account_id)));

CREATE TRIGGER IF NOT EXISTS history_exit BEFORE DELETE ON members BEGIN
    INSERT INTO changes(server_id,scope,kind,object_id,version,changed_at_ms)
        SELECT OLD.server_id,OLD.account_id,'revoked',meeting_id,0,CAST(unixepoch('subsec')*1000 AS INTEGER)
        FROM meeting_readers WHERE server_id=OLD.server_id AND account_id=OLD.account_id;
    INSERT INTO history_exits VALUES(OLD.server_id,OLD.account_id,CAST(unixepoch('subsec')*1000 AS INTEGER))
        ON CONFLICT(server_id,account_id) DO UPDATE SET at_ms=MAX(at_ms,excluded.at_ms);
END;
CREATE TRIGGER IF NOT EXISTS history_start AFTER INSERT ON meetings BEGIN
    INSERT INTO changes(server_id,scope,kind,object_id,version,changed_at_ms)
        VALUES(NEW.server_id,NEW.author_id,'meeting',NEW.meeting_id,0,NEW.started_at_ms);
END;
CREATE TRIGGER IF NOT EXISTS history_meeting AFTER UPDATE OF state,roster_version,duration_ms ON meetings
WHEN OLD.state<>NEW.state OR OLD.roster_version<>NEW.roster_version OR OLD.duration_ms IS NOT NEW.duration_ms BEGIN
    INSERT INTO changes(server_id,scope,kind,object_id,version,changed_at_ms)
        SELECT NEW.server_id,account_id,'meeting',NEW.meeting_id,COALESCE(NEW.visible_revision,0),CAST(unixepoch('subsec')*1000 AS INTEGER)
        FROM meeting_readers WHERE meeting_id=NEW.meeting_id;
END;
CREATE TRIGGER IF NOT EXISTS history_hidden BEFORE UPDATE OF state ON meetings
WHEN OLD.state NOT IN ('recording','verifying','incomplete') AND NEW.state IN ('recording','verifying','incomplete') BEGIN
    INSERT INTO changes(server_id,scope,kind,object_id,version,changed_at_ms)
        SELECT OLD.server_id,account_id,'revoked',OLD.meeting_id,0,CAST(unixepoch('subsec')*1000 AS INTEGER)
        FROM meeting_readers WHERE meeting_id=OLD.meeting_id AND account_id<>OLD.author_id;
END;
CREATE TRIGGER IF NOT EXISTS history_job AFTER UPDATE OF state,device_id ON jobs
WHEN OLD.state<>NEW.state OR OLD.device_id IS NOT NEW.device_id BEGIN
    INSERT INTO changes(server_id,scope,kind,object_id,version,changed_at_ms)
        SELECT server_id,account_id,'job',NEW.meeting_id,NEW.revision,CAST(unixepoch('subsec')*1000 AS INTEGER)
        FROM meeting_readers WHERE meeting_id=NEW.meeting_id;
END;
CREATE TRIGGER IF NOT EXISTS history_box AFTER INSERT ON key_boxes BEGIN
    INSERT INTO changes(server_id,scope,kind,object_id,version,changed_at_ms)
        SELECT server_id,NEW.account_id,'key',NEW.meeting_id,NEW.revision,CAST(unixepoch('subsec')*1000 AS INTEGER)
        FROM meeting_readers WHERE meeting_id=NEW.meeting_id AND account_id=NEW.account_id;
END;
CREATE TRIGGER IF NOT EXISTS history_box_removed AFTER DELETE ON key_boxes BEGIN
    INSERT INTO changes(server_id,scope,kind,object_id,version,changed_at_ms)
        SELECT server_id,OLD.account_id,'key',OLD.meeting_id,OLD.revision,CAST(unixepoch('subsec')*1000 AS INTEGER)
        FROM meeting_readers WHERE meeting_id=OLD.meeting_id AND account_id=OLD.account_id;
END;
