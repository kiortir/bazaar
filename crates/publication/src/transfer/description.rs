//! Допускаем одно описание SCTP и отдельные прямые кандидаты.
//! Настройки и адреса здесь не протоколируем. После разбора libwebrtc
//! клиент повторяет проверку нормализованного описания.
use super::{CANDIDATES, Description, Error, Side};
use std::{collections::HashSet, net::IpAddr};

fn fingerprint(s: &str) -> bool {
    s.len() == 95
        && s.split(':')
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn token(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b))
}

fn candidate(s: &str) -> bool {
    if s.len() > 2048 || !s.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
        return false;
    }
    let fields = s.split_ascii_whitespace().collect::<Vec<_>>();
    let [
        first,
        "1",
        "udp" | "tcp",
        priority,
        addr,
        port,
        "typ",
        "host" | "srflx" | "prflx",
        tail @ ..,
    ] = fields.as_slice()
    else {
        return false;
    };
    if !first.strip_prefix("candidate:").is_some_and(|v| token(v, 1, 32))
        || priority.parse::<u32>().is_err()
        || addr.parse::<IpAddr>().is_err()
        || !port.parse::<u16>().is_ok_and(|n| n > 0)
        || tail.len() % 2 != 0
    {
        return false;
    }
    let mut keys = HashSet::new();
    tail.chunks_exact(2).all(|pair| {
        keys.insert(pair[0])
            && match pair {
                ["raddr", value] => value.parse::<IpAddr>().is_ok(),
                ["rport", value] => value.parse::<u16>().is_ok(),
                ["generation" | "network-id" | "network-cost", value] => value.parse::<u32>().is_ok(),
                ["tcptype", "active" | "passive" | "so"] => true,
                ["ufrag", value] => token(value, 4, 256),
                _ => false,
            }
    })
}

fn line_ok(line: &str, side: Side) -> bool {
    match line {
        "v=0"
        | "s=-"
        | "t=0 0"
        | "a=group:BUNDLE 0"
        | "a=extmap-allow-mixed"
        | "a=msid-semantic: WMS"
        | "a=msid-semantic: WMS *"
        | "a=ice-options:trickle"
        | "a=mid:0"
        | "a=sctp-port:5000"
        | "m=application 9 UDP/DTLS/SCTP webrtc-datachannel"
        | "c=IN IP4 0.0.0.0"
        | "c=IN IP6 ::" => true,
        "a=setup:actpass" => side == Side::Source,
        "a=setup:active" | "a=setup:passive" => side == Side::Target,
        _ => match line.split_once(':') {
            Some(("a=fingerprint", s)) => s.strip_prefix("sha-256 ").is_some_and(fingerprint),
            Some(("a=ice-ufrag", s)) => token(s, 4, 256),
            Some(("a=ice-pwd", s)) => token(s, 22, 256),
            Some(("a=max-message-size", s)) => s.parse::<u32>().is_ok_and(|n| n >= 16_384 || n == 0),
            _ => matches!(line.split_ascii_whitespace().collect::<Vec<_>>().as_slice(),
                ["o=-",id,version,"IN","IP4","127.0.0.1"] if id.parse::<u64>().is_ok()&&version.parse::<u64>().is_ok()),
        },
    }
}

impl Description {
    /// # Errors
    /// Неизвестный канал, ретранслятор, недопустимое поле или превышение лимитов.
    pub fn validate(&self, side: Side) -> Result<(), Error> {
        if self.sdp.len() > 65536 || self.candidates.len() > CANDIDATES || !self.candidates.iter().all(|c| candidate(c))
        {
            return Err(Error::Invalid);
        }
        let mut keys = HashSet::new();
        for line in self.sdp.lines() {
            let key = line
                .split_once(':')
                .map_or_else(|| line.get(..2).unwrap_or_default(), |(k, _)| k);
            if !line.bytes().all(|c| c.is_ascii_graphic() || c == b' ') || !keys.insert(key) || !line_ok(line, side) {
                return Err(Error::Invalid);
            }
        }
        if ![
            "v=",
            "o=",
            "s=",
            "t=",
            "m=",
            "c=",
            "a=mid",
            "a=fingerprint",
            "a=setup",
            "a=ice-ufrag",
            "a=ice-pwd",
            "a=sctp-port",
        ]
        .iter()
        .all(|key| keys.contains(*key))
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}
