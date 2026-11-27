//! Печатает токен LiveKit для ручной проверки клиента: `-- <комната> <имя>`.

// Отладочный инструмент: печатает в терминал и разворачивает ошибки.
#![expect(
    clippy::print_stdout,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "ручной инструмент разработчика: печать токена и проверка аргументов"
)]

use std::{env, time::Duration};

use livekit_api::access_token::{AccessToken, VideoGrants};

fn main() {
    let mut args = env::args().skip(1);
    let room = args.next().expect("укажите имя комнаты первым аргументом");
    let name = args.next().expect("укажите имя участника вторым аргументом");

    let key = env::var("KIOTALK_LIVEKIT_KEY").unwrap_or_else(|_| "devkey".to_string());
    let secret = env::var("KIOTALK_LIVEKIT_SECRET").unwrap_or_else(|_| "devsecret".to_string());

    let token = AccessToken::with_api_key(&key, &secret)
        .with_identity(&format!("dev_{}", name.to_lowercase()))
        .with_name(&name)
        .with_ttl(Duration::from_secs(6 * 3600))
        .with_grants(VideoGrants {
            room_join: true,
            room,
            can_publish: Some(true),
            can_subscribe: Some(true),
            can_publish_data: Some(true),
            ..Default::default()
        })
        .to_jwt()
        .expect("не удалось подписать токен");

    println!("{token}");
}
