//! Только HTTP на адресе обратной связи. Сам запрос, заголовки и фрагменты
//! текста не журналируются. Сверка со службой выполняется вне UI и блокировок.
use super::{Arc, Duration, Error, Grant, Instant, Lookup, Mutex, PER_MINUTE, Server, Shared, io, query::Query};
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, TcpListener};

impl Server {
    pub(super) fn listen(lookup: Box<Lookup>, runtime: &tokio::runtime::Handle) -> io::Result<Self> {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        socket.set_nonblocking(true)?;
        let address = socket.local_addr()?;
        let shared = Arc::new(Shared {
            host: address.to_string(),
            grants: Mutex::default(),
            lookup,
            slots: Arc::new(tokio::sync::Semaphore::new(2)),
        });
        let router = Router::new().fallback(handle).with_state(shared.clone());
        let _entered = runtime.enter();
        let listener = tokio::net::TcpListener::from_std(socket)?;
        let task = runtime.spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(Self { shared, address, task })
    }
}

impl Error {
    fn response(self) -> (StatusCode, String) {
        let (code, name) = match self {
            Self::BadRequest => (StatusCode::BAD_REQUEST, "invalid_request"),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            Self::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Self::Unverified => (StatusCode::SERVICE_UNAVAILABLE, "access_unverified"),
            Self::Limited => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            Self::Expired => (StatusCode::GONE, "cursor_expired"),
            Self::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "response_too_large"),
            Self::Revision => (StatusCode::CONFLICT, "revision_changed"),
        };
        (code, serde_json::json!({"error":name}).to_string())
    }
}

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(first)
}

fn authenticate(request: &Request, host: &str) -> Result<[u8; 32], Error> {
    let headers = request.headers();
    if request.method() != Method::GET
        || request.uri().authority().is_some()
        || single(headers, "host") != Some(host)
        || headers.contains_key("origin")
        || headers.contains_key("cookie")
        || headers.contains_key("transfer-encoding")
        || headers.contains_key("content-length") && single(headers, "content-length") != Some("0")
    {
        return Err(Error::Forbidden);
    }
    let secret = single(headers, "authorization")
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|s| s.len() == 43)
        .ok_or(Error::Unauthorized)?;
    Ok(Sha256::digest(secret.as_bytes()).into())
}

fn find(grants: &mut [Grant], digest: [u8; 32]) -> Result<&mut Grant, Error> {
    grants
        .iter_mut()
        .find(|g| g.digest == digest && g.info.until > Instant::now())
        .ok_or(Error::Unauthorized)
}

impl Shared {
    fn request(&self, digest: [u8; 32], uri: &Uri) -> Result<Vec<u8>, Error> {
        let (query, servers) = {
            let mut grants = self.grants.lock().map_err(|_| Error::Unverified)?;
            let g = find(&mut grants, digest)?;
            let now = Instant::now();
            g.visits.retain(|v| now.duration_since(*v) < Duration::from_secs(60));
            if g.visits.len() >= PER_MINUTE {
                return Err(Error::Limited);
            }
            g.visits.push_back(now);
            g.info.last_call = Some(chrono::Utc::now().timestamp_millis());
            (Query::parse(uri, g)?, g.info.scope.servers.clone())
        };
        let mut data = (self.lookup)(&servers, query.open())?;
        data.rows.retain(|_, m| servers.contains(&m.server_id));
        let result = query.run(&data);
        // За время сетевого запроса возможны выход и отзыв разрешения.
        let mut grants = self.grants.lock().map_err(|_| Error::Unverified)?;
        let g = find(&mut grants, digest)?;
        g.pages.retain(|p| p.valid(&data));
        let result = result?;
        if let Some(page) = result.page {
            while g.pages.len() >= 8 {
                g.pages.pop_front();
            }
            g.pages.push_back(page);
        }
        Ok(result.bytes)
    }
}

async fn serve(shared: Arc<Shared>, request: Request) -> Result<Vec<u8>, Error> {
    let digest = authenticate(&request, &shared.host)?;
    let uri = request.uri().clone();
    if uri.to_string().len() > 4096 {
        return Err(Error::BadRequest);
    }
    let slot = shared.slots.clone().try_acquire_owned().map_err(|_| Error::Limited)?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        shared.request(digest, &uri)
    })
    .await
    .map_err(|_| Error::Unverified)?
}

pub(super) async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (status, body) = match serve(shared, request).await {
        Ok(body) => (StatusCode::OK, body),
        Err(error) => {
            let (code, message) = error.response();
            (code, message.into_bytes())
        }
    };
    (
        status,
        [
            ("content-type", "application/json; charset=utf-8"),
            ("cache-control", "no-store"),
            ("x-content-type-options", "nosniff"),
            ("connection", "close"),
        ],
        body,
    )
        .into_response()
}
