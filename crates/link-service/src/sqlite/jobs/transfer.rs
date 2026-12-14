//! Подпись проверена в `signed_operation`. Права и обе пары ключей читаются
//! заново для каждого сигнала, включая чтение и продление.
use super::{Command, Connection, Failure, Session, Signed, params, time};
use crate::{
    ident::{random_id, random_key},
    jobs::Grant,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use kiotalk_publication::{
    registration::PublicKeys,
    transfer::{Binding, Operation, Party, Request, Side, TTL_MS},
};
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};

pub(super) fn party(db: &Connection, device: &str) -> Result<Party, Failure> {
    let p = db
        .query_row(
            "SELECT d.account_id,s.public_key,b.public_key FROM devices d JOIN device_keys s USING(device_id)
        JOIN device_keys b USING(device_id) WHERE d.device_id=?1 AND s.purpose='sign' AND b.purpose='box'
        AND d.confirmed_at_ms IS NOT NULL AND d.revoked_at_ms IS NULL AND s.confirmed_at_ms IS NOT NULL
        AND s.revoked_at_ms IS NULL AND b.confirmed_at_ms IS NOT NULL AND b.revoked_at_ms IS NULL",
            [device],
            |r| {
                Ok(Party {
                    account_id: r.get(0)?,
                    keys: PublicKeys {
                        signing_key: STANDARD.encode(r.get::<_, Vec<u8>>(1)?),
                        encryption_key: STANDARD.encode(r.get::<_, Vec<u8>>(2)?),
                    },
                })
            },
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    if p.keys.device_id() != device {
        return Err(Failure::NotFound);
    }
    Ok(p)
}

pub(super) fn authorize(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<Grant, Failure> {
    let Command::Transfer {
        request: pair,
        operation,
    } = &request.command
    else {
        return Err(Failure::Rejected);
    };
    if !pair.purpose.processing() {
        return super::downloads::authorize(db, session, &request.device_id, pair, operation);
    }
    let grant = grant(db, session, &request.device_id, pair)?;
    // Длинная отправка живёт до тех пор, пока сам источник подписывает
    // продления. Получатель не может объявить чужой компьютер доступным.
    if grant.side == Side::Source && matches!(operation, Operation::Open) {
        let now = time(session)?;
        let args = params![now + super::LEASE, request.device_id, grant.binding.recording_id, now];
        if db.execute("UPDATE original_sources SET until_ms=?1 WHERE permission_id IN
            (SELECT permission_id FROM saved_sources WHERE device_id=?2 AND recording_id=?3 AND until_ms>?4)",args)?==0
        && (db.execute("UPDATE direct_availability SET until_ms=?1 WHERE device_id=?2 AND recording_id=?3 AND until_ms>?4",args)?!=1
            || db.execute("UPDATE sources SET available_until_ms=?1 WHERE device_id=?2 AND recording_id=?3 AND is_primary=1 AND available_until_ms>?4",args)?!=1) {
            return Err(Failure::NotFound);
        }
    }
    Ok(grant)
}

fn grant(db: &Connection, session: &Session<'_>, device: &str, pair: &Request) -> Result<Grant, Failure> {
    let side = if device == pair.source_device_id {
        Side::Source
    } else if device == pair.target_device_id {
        Side::Target
    } else {
        return Err(Failure::NotFound);
    };
    if pair.source_device_id == pair.target_device_id || pair.revision == 0 || pair.fence == 0 {
        return Err(Failure::Rejected);
    }
    let fence = i64::try_from(pair.fence).map_err(|_| Failure::Rejected)?;
    let revision = i64::try_from(pair.revision).map_err(|_| Failure::Rejected)?;
    let now = time(session)?;
    let (server_id, end, recording_id, duration_ms, bytes, tracks) = db
        .query_row(
            "SELECT j.server_id,min(j.lease_until_ms,j.send_until),j.recording_id,m.duration_ms,j.bytes,i.tracks
            FROM active_routes j JOIN meetings m USING(meeting_id)
            JOIN meeting_inputs i USING(meeting_id,recording_id,input_hash)
            WHERE j.job_id=?1 AND j.meeting_id=?2 AND j.fence=?3 AND j.input_hash=?4 AND j.revision=?5
            AND j.sender_id=?6 AND j.device_id=?7 AND j.send_until>?8 AND j.lease_until_ms>?8",
            params![
                pair.job_id,
                pair.meeting_id,
                fence,
                pair.input_hash,
                revision,
                pair.source_device_id,
                pair.target_device_id,
                now
            ],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, i64>(1)?,
                    r.get(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    let source = party(db, &pair.source_device_id)?;
    let target = party(db, &pair.target_device_id)?;
    let local = if side == Side::Source { &source } else { &target };
    if local.account_id != session.account {
        return Err(Failure::NotFound);
    }
    let binding = Binding {
        purpose: kiotalk_publication::transfer::Purpose::Processing,
        service: session.service.into(),
        server_id,
        meeting_id: pair.meeting_id.clone(),
        transfer_id: random_id(),
        challenge: format!("{:x}", Sha256::digest(random_key())),
        job_id: pair.job_id.clone(),
        revision: pair.revision,
        fence: pair.fence,
        input_hash: pair.input_hash.clone(),
        recording_id,
        duration_ms: u64::try_from(duration_ms).map_err(|_| Failure::Rejected)?,
        bytes: u64::try_from(bytes).map_err(|_| Failure::Rejected)?,
        tracks,
        source,
        target,
    };
    binding.validate().map_err(|_| Failure::Rejected)?;
    let remaining_ms = u64::try_from(end - now).map_err(|_| Failure::NotFound)?.min(TTL_MS);
    Ok(Grant {
        binding,
        side,
        remaining_ms,
    })
}
