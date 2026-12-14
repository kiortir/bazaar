//! При чтении заново пересекаем состав встречи с действующим членством.
//! Другие конверты не выгружаются из базы даже для автора.
use super::{Command, Connection, Failure, Session, Signed, params};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use kiotalk_publication::{Assignment, Delivery, Envelope, Header, PublicDevice, Publication, Recent};
use rusqlite::OptionalExtension;

pub(super) fn recent(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<Vec<Recent>, Failure> {
    if !matches!(request.command, Command::Recent) {
        return Err(Failure::Rejected);
    }
    let mut stmt = db.prepare(
        "SELECT m.meeting_id,m.server_id,s.name,r.name,
        strftime('%d.%m.%Y %H:%M',m.started_at_ms/1000,'unixepoch'),v.revision,v.digest,
        EXISTS(SELECT 1 FROM key_boxes b JOIN device_keys k USING(device_id,key_id)
            WHERE b.meeting_id=m.meeting_id AND b.revision=v.revision AND b.account_id=?1 AND b.device_id=?2
            AND k.confirmed_at_ms IS NOT NULL AND k.revoked_at_ms IS NULL)
        FROM meetings m JOIN transcript_versions v ON v.meeting_id=m.meeting_id AND v.revision=m.visible_revision
        JOIN attendees a ON a.meeting_id=m.meeting_id AND a.account_id=?1
        JOIN members u ON u.server_id=m.server_id AND u.account_id=a.account_id
        JOIN servers s ON s.id=m.server_id JOIN rooms r ON r.id=m.room_id AND r.server_id=m.server_id
        WHERE EXISTS(SELECT 1 FROM meeting_readers x WHERE x.meeting_id=m.meeting_id AND x.account_id=?1)
        ORDER BY m.started_at_ms DESC,m.meeting_id LIMIT 20",
    )?;
    Ok(stmt
        .query_map(params![session.account, request.device_id], |r| {
            Ok(Recent {
                meeting_id: r.get(0)?,
                server_id: r.get(1)?,
                server: r.get(2)?,
                room: r.get(3)?,
                started_utc: r.get(4)?,
                revision: r.get(5)?,
                digest: r.get(6)?,
                has_key: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn delivery(db: &Connection, session: &Session<'_>, request: &Signed) -> Result<Delivery, Failure> {
    let Command::ReadVersion { meeting_id, revision } = &request.command else {
        return Err(Failure::Rejected);
    };
    let args = params![meeting_id, revision, session.account, request.device_id];
    let (header,author_id,performer,has_key)=db.query_row(
        "SELECT m.server_id,m.author_id,j.recording_id,v.job_id,v.fence,v.input_hash,v.performer_id,v.roster_version,
         a.device_id,a.signing_key_id,k.public_key,b.public_key,
         EXISTS(SELECT 1 FROM key_boxes box JOIN device_keys dk USING(device_id,key_id)
            WHERE box.meeting_id=?1 AND box.revision=?2 AND box.account_id=?3 AND box.device_id=?4
            AND dk.confirmed_at_ms IS NOT NULL AND dk.revoked_at_ms IS NULL)
         FROM meetings m JOIN attendees t ON t.meeting_id=m.meeting_id AND t.account_id=?3
         JOIN members u ON u.server_id=m.server_id AND u.account_id=t.account_id
         JOIN transcript_versions v ON v.meeting_id=m.meeting_id AND v.revision=m.visible_revision
         JOIN jobs j ON j.job_id=v.job_id JOIN attempts a ON a.job_id=j.job_id AND a.fence=v.fence
         JOIN device_keys k ON k.key_id=a.signing_key_id AND k.device_id=a.device_id AND k.account_id=v.performer_id
         JOIN device_keys b ON b.device_id=k.device_id AND b.purpose='box' AND b.version=k.version
         WHERE m.meeting_id=?1 AND v.revision=?2
         AND EXISTS(SELECT 1 FROM meeting_readers x WHERE x.meeting_id=m.meeting_id AND x.account_id=?3)",args,
         |r|{
            let header=Header{format_version:1,meeting_id:meeting_id.clone(),revision:u64::from(*revision),
                server_id:r.get(0)?,recording_id:r.get(2)?,job_id:r.get(3)?,fence:u64::try_from(r.get::<_,i64>(4)?).unwrap_or_default(),
                input_hash:r.get(5)?,performer_id:r.get(6)?,roster_version:u64::from(r.get::<_,u32>(7)?),
                device_id:r.get(8)?,signing_key_id:r.get(9)?};
            let performer=PublicDevice{server_id:header.server_id.clone(),account_id:header.performer_id.clone(),
                device_id:header.device_id.clone(),signing:r.get(10)?,encryption:r.get(11)?};
            Ok((header,r.get(1)?,performer,r.get::<_,bool>(12)?))
         }).optional()?.ok_or(Failure::NotFound)?;
    if !has_key {
        return Err(Failure::KeyPending);
    }
    let publication = db.query_row(
        "SELECT v.nonce,v.ciphertext,v.digest,v.signature,b.key_id,b.sender_key_id,
        b.header_hash,b.sealed_key,b.signature FROM transcript_versions v JOIN key_boxes b USING(meeting_id,revision)
        WHERE v.meeting_id=?1 AND v.revision=?2 AND b.account_id=?3 AND b.device_id=?4",
        args,
        |r| {
            Ok(Publication {
                header: header.clone(),
                nonce: STANDARD.encode(r.get::<_, Vec<u8>>(0)?),
                ciphertext: STANDARD.encode(r.get::<_, Vec<u8>>(1)?),
                digest: r.get(2)?,
                signature: STANDARD.encode(r.get::<_, Vec<u8>>(3)?),
                boxes: vec![Envelope {
                    account_id: session.account.into(),
                    device_id: request.device_id.clone(),
                    key_id: r.get(4)?,
                    sender_key_id: r.get(5)?,
                    header_hash: r.get(6)?,
                    sealed_key: STANDARD.encode(r.get::<_, Vec<u8>>(7)?),
                    signature: STANDARD.encode(r.get::<_, Vec<u8>>(8)?),
                }],
            })
        },
    )?;
    Ok(Delivery {
        assignment: Assignment {
            header,
            author_id,
            performer,
        },
        publication,
    })
}
