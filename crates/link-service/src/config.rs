#[derive(Clone, Debug)]
pub struct Config {
    pub listen: String,
    pub public_url: String,
    pub livekit_url: String,
    pub livekit_api: String,
    pub livekit_key: String,
    pub livekit_secret: String,
    pub link_secret: Vec<u8>,
    pub organizer_secret: String,
    pub link_ttl_secs: u64,
    pub token_ttl_secs: u64,
}
