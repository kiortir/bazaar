//! Перед приёмом запросов отзываем старые назначения, запрещённые новым
//! режимом. Иначе короткий перезапуск мог бы вернуть в работу выданную аренду.
use super::{Failure, SqliteStore, TransactionBehavior, expire, params};
use crate::config::Rollout;

impl SqliteStore {
    pub(crate) fn configure_processing(&self, mode: Rollout, clock: u64) -> Result<(), Failure> {
        let now = i64::try_from(clock).map_err(|_| Failure::Storage)?;
        let mut db = self.lock();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO processing_policy(singleton,workers) VALUES(1,?1)
            ON CONFLICT(singleton) DO UPDATE SET workers=excluded.workers",
            [mode.workers],
        )?;
        if !mode.direct {
            tx.execute_batch(
                "DELETE FROM direct_availability;
                UPDATE original_downloads SET until_ms=0 WHERE saved_at_ms IS NULL;
                UPDATE original_sources SET until_ms=0;",
            )?;
        }
        if !mode.claims {
            tx.execute_batch(
                "DELETE FROM worker_presence;
                UPDATE sources SET available_until_ms=0;",
            )?;
        }
        // Участник, который также назначен помощником, сохраняет своё право
        // участника. При отключении только прямой передачи оставляем работу автора.
        tx.execute("UPDATE jobs AS j SET device_id=NULL,lease_until_ms=NULL,retry_at_ms=NULL,
                state='queued',reason='processing_stopped'
            WHERE j.state IN ('assigned','transferring','recognizing','publishing','paused','offered')
            AND (NOT ?1
                OR (NOT ?2 AND (NOT EXISTS(SELECT 1 FROM recordings r WHERE r.recording_id=j.recording_id AND r.device_id=j.device_id)
                    OR EXISTS(SELECT 1 FROM secondary_routes s WHERE s.job_id=j.job_id AND s.fence=j.fence)))
                OR (NOT ?3 AND NOT EXISTS(SELECT 1 FROM devices d JOIN meeting_readers u USING(account_id)
                    WHERE d.device_id=j.device_id AND u.meeting_id=j.meeting_id)))",
            params![mode.claims,mode.direct,mode.workers])?;
        tx.execute(
            "UPDATE attempts AS a SET ended_at_ms=?1,reason='processing_stopped'
            WHERE ended_at_ms IS NULL AND EXISTS(SELECT 1 FROM jobs j WHERE j.job_id=a.job_id
                AND j.fence=a.fence AND j.state='queued' AND j.reason='processing_stopped')",
            [now],
        )?;
        expire(&tx, now)?;
        tx.commit()?;
        Ok(())
    }
}
