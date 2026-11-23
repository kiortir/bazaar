use kiotalk_core::invite::Invite;

use crate::config::Config;
use crate::ident::{random_key, random_room_name};

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|passed| passed.as_secs())
        .unwrap_or(0)
}

pub fn new_invite(cfg: &Config, now: u64) -> Invite {
    Invite::create(&random_room_name(), now + cfg.link_ttl_secs, random_key(), &cfg.link_secret)
}
