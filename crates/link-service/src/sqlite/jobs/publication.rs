//! Служба знает только зашифрованную версию и конверты. Состав и назначение
//! восстанавливаются из БД и повторно проверяются при фиксации результата.

use super::{Failure, Session, time};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use kiotalk_publication::{
    Assignment, Error, Header, PublicDevice, Publication, Receipt, Recipients, Roster,
    registration::{Command, Signed},
};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

fn roster(db: &Connection, h: &Header) -> Result<Roster, Failure> {
    let mut roster = Roster {
        server_id: h.server_id.clone(),
        meeting_id: h.meeting_id.clone(),
        version: h.roster_version,
        present: HashSet::new(),
        members: HashSet::new(),
        active: Vec::new(),
    };
    let mut stmt=db.prepare("SELECT a.account_id,d.device_id,s.public_key,b.public_key FROM attendees a
        JOIN members u ON u.account_id=a.account_id AND u.server_id=?2
        LEFT JOIN devices d ON d.account_id=a.account_id AND d.confirmed_at_ms IS NOT NULL AND d.revoked_at_ms IS NULL
        LEFT JOIN device_keys s ON s.device_id=d.device_id AND s.purpose='sign' AND s.confirmed_at_ms IS NOT NULL AND s.revoked_at_ms IS NULL
        LEFT JOIN device_keys b ON b.device_id=d.device_id AND b.purpose='box' AND b.confirmed_at_ms IS NOT NULL AND b.revoked_at_ms IS NULL
        WHERE a.meeting_id=?1 AND EXISTS(SELECT 1 FROM meeting_readers x WHERE x.meeting_id=?1 AND x.account_id=a.account_id)
        ORDER BY a.account_id,d.device_id")?;
    let mut rows = stmt.query(params![h.meeting_id, h.server_id])?;
    while let Some(row) = rows.next()? {
        let account_id: String = row.get(0)?;
        roster.members.insert(account_id.clone());
        roster.present.insert(account_id.clone());
        if let Some(device_id) = row.get::<_, Option<String>>(1)? {
            roster.active.push(PublicDevice {
                account_id,
                device_id,
                server_id: h.server_id.clone(),
                signing: row.get(2)?,
                encryption: row.get(3)?,
            });
        }
    }
    Ok(roster)
}

fn context(db: &Connection, session: &Session<'_>, device: &str, job: &str, fence: i64) -> Result<Recipients, Failure> {
    let (header, author_id, performer) = db
        .query_row(
            "SELECT j.meeting_id,j.revision,j.input_hash,j.server_id,j.recording_id,j.worker_key,m.roster_version,
        j.author_id,k.public_key,b.public_key FROM job_candidates j JOIN meetings m USING(meeting_id)
        JOIN attempts a USING(job_id,fence)
        JOIN device_keys k ON k.device_id=a.device_id AND k.key_id=a.signing_key_id
        JOIN device_keys b ON b.device_id=a.device_id AND b.purpose='box' AND b.version=k.version
        AND b.confirmed_at_ms IS NOT NULL AND b.revoked_at_ms IS NULL
        WHERE j.job_id=?1 AND j.device_id=?2 AND j.performer_id=?3 AND j.fence=?4 AND j.worker_id=?2
        AND a.device_id=?2 AND a.signing_key_id=j.worker_key AND a.ended_at_ms IS NULL
        AND j.state='publishing' AND a.stage='publishing' AND j.lease_until_ms>?5 AND a.lease_until_ms>?5",
            params![job, device, session.account, fence, time(session)?],
            |r| {
                let header = Header {
                    format_version: 1,
                    meeting_id: r.get(0)?,
                    revision: u64::from(r.get::<_, u32>(1)?),
                    input_hash: r.get(2)?,
                    job_id: job.into(),
                    fence: u64::try_from(fence).unwrap_or_default(),
                    device_id: device.into(),
                    server_id: r.get(3)?,
                    recording_id: r.get(4)?,
                    performer_id: session.account.into(),
                    signing_key_id: r.get(5)?,
                    roster_version: u64::from(r.get::<_, u32>(6)?),
                };
                let performer = PublicDevice {
                    device_id: device.into(),
                    account_id: session.account.into(),
                    server_id: header.server_id.clone(),
                    signing: r.get(8)?,
                    encryption: r.get(9)?,
                };
                Ok((header, r.get(7)?, performer))
            },
        )
        .optional()?
        .ok_or(Failure::StaleFence)?;
    let mut roster = roster(db, &header)?;
    if performer.signing_key_id() != header.signing_key_id {
        return Err(Failure::KeyPending);
    }
    // Помощник имеет действующий ключ подписи, но это не даёт ему
    // присутствия на встрече. Конверты получают только присутствовавшие.
    if !roster.present.contains(&performer.account_id) {
        roster.members.insert(performer.account_id.clone());
        roster.active.push(performer.clone());
    }
    Ok(Recipients {
        assignment: Assignment {
            header,
            performer,
            author_id,
        },
        roster,
    })
}

pub(super) fn recipients(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<Recipients, Failure> {
    let Command::Recipients { job_id, fence } = &request.command else {
        return Err(Failure::Rejected);
    };
    context(db, session, &request.device_id, job_id, *fence)
}

pub(super) fn parse(request: &Signed, body: &[u8]) -> Result<Publication, Failure> {
    let Command::Publish {
        job_id,
        command_id,
        body_sha256,
    } = &request.command
    else {
        return Err(Failure::Rejected);
    };
    if !crate::presence::valid(command_id)
        || !command_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || body.len() > 48 * 1024 * 1024
        || *body_sha256 != format!("{:x}", Sha256::digest(body))
    {
        return Err(Failure::Rejected);
    }
    let publication: Publication = serde_json::from_slice(body).map_err(|_| Failure::Rejected)?;
    if publication.header.job_id != *job_id || publication.header.device_id != request.device_id {
        return Err(Failure::Rejected);
    }
    Ok(publication)
}

fn bytes(encoded: &str) -> Result<Vec<u8>, Failure> {
    STANDARD.decode(encoded).map_err(|_| Failure::Rejected)
}

fn insert(db: &Connection, p: &Publication, revision: u32, fence: i64, now: i64) -> Result<(), Failure> {
    let h = &p.header;
    let roster = u32::try_from(h.roster_version).map_err(|_| Failure::Rejected)?;
    db.execute(
        "INSERT INTO transcript_versions(meeting_id,revision,job_id,fence,input_hash,performer_id,roster_version,
        published_at_ms,nonce,ciphertext,digest,signature) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            h.meeting_id,
            revision,
            h.job_id,
            fence,
            h.input_hash,
            h.performer_id,
            roster,
            now,
            bytes(&p.nonce)?,
            bytes(&p.ciphertext)?,
            p.digest,
            bytes(&p.signature)?
        ],
    )?;
    let mut stmt = db.prepare(
        "INSERT INTO key_boxes(meeting_id,revision,account_id,device_id,key_id,sender_key_id,
        header_hash,sealed_key,signature) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
    )?;
    for b in &p.boxes {
        stmt.execute(params![
            h.meeting_id,
            revision,
            b.account_id,
            b.device_id,
            b.key_id,
            b.sender_key_id,
            b.header_hash,
            bytes(&b.sealed_key)?,
            bytes(&b.signature)?
        ])?;
    }
    db.execute(
        "INSERT INTO changes(server_id,scope,kind,object_id,version,changed_at_ms)
        SELECT ?1,account_id,'published',?2,?3,?4 FROM meeting_readers WHERE server_id=?1 AND meeting_id=?2",
        params![h.server_id, h.meeting_id, revision, now],
    )?;
    Ok(())
}

pub(super) fn save(
    db: &Connection,
    session: &Session<'_>,
    request: &Signed,
    p: &Publication,
) -> Result<Receipt, Failure> {
    let Command::Publish {
        job_id,
        command_id,
        body_sha256,
    } = &request.command
    else {
        return Err(Failure::Rejected);
    };
    let path = request.command.route().1;
    let key = params![session.account, request.device_id, path, command_id];
    // Повторная подпись уже проверена. Выдаём квитанцию только прежнему
    // исполнителю с действующим доступом, без продления его назначения.
    let previous = db
        .query_row(
            "SELECT i.request_hash,v.meeting_id,v.revision,v.published_at_ms,v.digest
        FROM idempotency i JOIN transcript_versions v ON v.job_id=i.receipt_id
        JOIN meetings m USING(meeting_id) JOIN meeting_readers u ON u.meeting_id=m.meeting_id AND u.account_id=m.author_id
        JOIN attempts a ON a.job_id=v.job_id AND a.fence=v.fence
        WHERE i.account_id=?1 AND i.device_id=?2 AND i.path=?3 AND i.command_id=?4
        AND v.performer_id=?1 AND a.device_id=?2 AND EXISTS(SELECT 1 FROM performer_access p
            WHERE p.meeting_id=v.meeting_id AND p.device_id=?2 AND p.account_id=?1)",
            key,
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    Receipt {
                        meeting_id: r.get(1)?,
                        revision: u64::from(r.get::<_, u32>(2)?),
                        published_at_ms: r.get(3)?,
                        digest: r.get(4)?,
                    },
                ))
            },
        )
        .optional()?;
    if let Some((hash, receipt)) = previous {
        return if hash == *body_sha256 {
            Ok(receipt)
        } else {
            Err(Failure::Conflict)
        };
    }
    let h = &p.header;
    let fence = i64::try_from(h.fence).map_err(|_| Failure::Rejected)?;
    let revision = u32::try_from(h.revision).map_err(|_| Failure::Rejected)?;
    let expected = context(db, session, &request.device_id, job_id, fence)?;
    if h.roster_version != expected.roster.version {
        return Err(Failure::RecipientsChanged);
    }
    p.verify(&expected.assignment, &expected.roster).map_err(|e| match e {
        Error::RecipientsChanged => Failure::RecipientsChanged,
        Error::KeyPending => Failure::KeyPending,
        _ => Failure::Rejected,
    })?;
    let now = time(session)?;
    insert(db, p, revision, fence, now)?;
    db.execute(
        "INSERT INTO idempotency(account_id,device_id,path,command_id,request_hash,receipt_id,created_at_ms)
        VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            session.account,
            request.device_id,
            path,
            command_id,
            body_sha256,
            job_id,
            now
        ],
    )?;
    if db.execute(
        "UPDATE attempts SET ended_at_ms=?1,reason='published' WHERE job_id=?2 AND fence=?3
        AND ended_at_ms IS NULL AND lease_until_ms>?1",
        params![time(session)?, job_id, fence],
    )? != 1
    {
        return Err(Failure::StaleFence);
    }
    db.execute(
        "UPDATE jobs SET state='ready',lease_until_ms=NULL WHERE job_id=?1 AND fence=?2",
        params![job_id, fence],
    )?;
    if db.execute(
        "UPDATE meetings SET visible_revision=?2,state='ready' WHERE meeting_id=?1 AND coalesce(visible_revision,0)+1=?2",
        params![h.meeting_id, revision],
    )?!=1{return Err(Failure::Conflict);}
    Ok(Receipt {
        meeting_id: h.meeting_id.clone(),
        revision: h.revision,
        published_at_ms: now,
        digest: p.digest.clone(),
    })
}
