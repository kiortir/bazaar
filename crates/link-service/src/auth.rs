//! Способ входа: проверка учётных данных за типажом `Identity`. Остальной код
//! способа входа не видит: рядом с «паролем» позже встанет «внешний провайдер»
//! (зонтик, раздел 4).

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use argon2::{
    Argon2, PasswordHash, PasswordVerifier,
    password_hash::{PasswordHasher, SaltString, rand_core::OsRng},
};

use crate::store::{Store, StoreError, StoredAccount};

/// Хеширует пароль аргон2id; строка PHC несёт параметры вместе с хешем, поэтому
/// поднятие параметров позже не требует перезаливки базы. Параметры — умолчания
/// крейта (19 `МиБ` памяти, время 2, параллельность 1 — OWASP): проверка занимает
/// десятки миллисекунд и сама тормозит перебор.
///
/// # Errors
///
/// Возвращает текст ошибки, если пароль не хешируется (для строковых паролей
/// не встречается).
pub fn hash_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|error| error.to_string())
}

/// Проверяет пароль против строки PHC. Испорченная строка — «неверный пароль».
#[must_use]
pub fn verify_password(phc: &str, password: &str) -> bool {
    PasswordHash::new(phc).is_ok_and(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
}

/// Хеш заведомо не подходящего пароля: проверка на несуществующем логине тратит
/// то же время, что и на существующем.
fn dummy_hash() -> &'static str {
    #[expect(
        clippy::expect_used,
        reason = "хеш фиксированного пароля при фиксированных параметрах не может не построиться"
    )]
    static DUMMY: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| hash_password("kiotalk-dummy-password-0").expect("фиксированный пароль"));
    &DUMMY
}

/// Способ входа: «проверь учётные данные, назови учётную запись».
pub trait Identity: Send + Sync {
    /// Учётка верных данных; `None` — не узнал.
    ///
    /// # Errors
    ///
    /// Возвращает ошибку хранилища, если база недоступна.
    fn verify(&self, username: &str, password: &str) -> Result<Option<StoredAccount>, StoreError>;
}

/// Проверка пароля против PHC-строки: (хеш, пароль) — подошёл ли пароль.
type Verifier = Box<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// Реализация «пароль»: найти учётку по логину, проверить пароль аргон2id.
pub struct PasswordIdentity {
    store: Arc<dyn Store>,
    /// Подменяется в тестах — чтобы считать проверки на несуществующем логине.
    verifier: Verifier,
}

impl PasswordIdentity {
    #[must_use]
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self::with_verifier(store, verify_password)
    }

    #[must_use]
    pub fn with_verifier(store: Arc<dyn Store>, verifier: impl Fn(&str, &str) -> bool + Send + Sync + 'static) -> Self {
        Self {
            store,
            verifier: Box::new(verifier),
        }
    }
}

impl Identity for PasswordIdentity {
    fn verify(&self, username: &str, password: &str) -> Result<Option<StoredAccount>, StoreError> {
        let account = self.store.account_by_username(username)?;
        // Ровное время: пароль проверяется всегда, даже на несуществующем логине.
        let matched = match &account {
            Some(stored) => (self.verifier)(&stored.password_hash, password),
            None => (self.verifier)(dummy_hash(), password),
        };
        Ok(matched.then_some(account).flatten())
    }
}

/// Пауза перед попыткой входа: `failures` неудач подряд — ждать с попытки
/// `threshold + 1`, пауза удваивается от `base` до `cap`.
#[must_use]
pub fn delay_for(failures: u32, threshold: u32, base: Duration, cap: Duration) -> Duration {
    if failures < threshold {
        return Duration::ZERO;
    }
    let doublings = failures - threshold;
    base.saturating_mul(2u32.saturating_pow(doublings.min(30))).min(cap)
}

/// Счётчик неудачных входов по логину — в памяти сервиса. Перезапуск сбрасывает:
/// главный тормоз, медленный хеш, остаётся (спека У1, раздел 4). Карта ограничена
/// потолком: перебор с разными логинами память публичного сервиса не растит.
pub struct LoginLimiter {
    threshold: u32,
    base: Duration,
    cap: Duration,
    /// Потолок числа запомненных логинов; новые сверх него не запоминаются.
    max_entries: usize,
    failures: Mutex<HashMap<String, u32>>,
}

impl LoginLimiter {
    #[must_use]
    pub fn new(threshold: u32, base: Duration, cap: Duration, max_entries: usize) -> Self {
        Self {
            threshold,
            base,
            cap,
            max_entries,
            failures: Mutex::new(HashMap::new()),
        }
    }

    /// Пауза перед следующей попыткой логина: ноль — ждать не нужно.
    #[must_use]
    pub fn delay(&self, username: &str) -> Duration {
        let failures = self
            .failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(username)
            .copied()
            .unwrap_or(0);
        delay_for(failures, self.threshold, self.base, self.cap)
    }

    pub fn record_failure(&self, username: &str) {
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        // Логины сверх потолка не запоминаются: пауза у них не растёт, отказ входа
        // тот же. Уже запомненные счётчики пишутся как прежде.
        if !failures.contains_key(username) && failures.len() >= self.max_entries {
            return;
        }
        *failures.entry(username.to_string()).or_insert(0) += 1;
    }

    pub fn reset(&self, username: &str) {
        self.failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(username);
    }
}

/// Срок сессии: 30 дней от последнего использования (зонтик, раздел 4).
pub const SESSION_TTL_SECS: u64 = 30 * 24 * 60 * 60;
/// Отметка использования пишется не чаще раза в час: каждый запрос базу не пишет.
pub const SESSION_TOUCH_SECS: u64 = 60 * 60;

/// Сессия старше срока — просрочена; ровно на границе срока — ещё жива.
#[must_use]
pub fn session_is_expired(last_used: u64, now: u64) -> bool {
    now.saturating_sub(last_used) > SESSION_TTL_SECS
}

/// Пора писать отметку использования: час и старше.
#[must_use]
pub fn session_needs_touch(last_used: u64, now: u64) -> bool {
    now.saturating_sub(last_used) >= SESSION_TOUCH_SECS
}

/// Учётка живой сессии. Просроченная или неизвестная — `None`; живая — с ленивой
/// отметкой использования.
///
/// # Errors
///
/// Возвращает ошибку хранилища, если база недоступна.
pub fn account_by_session(store: &dyn Store, token: &str, now: u64) -> Result<Option<StoredAccount>, StoreError> {
    let Some((account, last_used)) = store.session_by_token(&crate::store::session_token_hash(token))? else {
        return Ok(None);
    };
    if session_is_expired(last_used, now) {
        return Ok(None);
    }
    if session_needs_touch(last_used, now) {
        store.touch_session(&crate::store::session_token_hash(token), now)?;
    }
    Ok(Some(account))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::sqlite::SqliteStore;
    use crate::store::StoredAccount;

    /// Хранилище с одной учёткой `anna`; хеш пароля — на выбор теста.
    fn store_with_anna(password_hash: &str) -> Arc<SqliteStore> {
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        store
            .create_account(
                &StoredAccount {
                    id: "019543c0-0000-7000-8000-000000000001".to_string(),
                    username: "anna".to_string(),
                    display_name: "Анна".to_string(),
                    password_hash: password_hash.to_string(),
                    is_admin: false,
                },
                0,
            )
            .unwrap();
        store
    }

    #[test]
    fn password_round_trip_through_phc() {
        let hash = hash_password("parol-12345").unwrap();
        assert!(hash.starts_with("$argon2id$"), "{hash}");
        assert!(verify_password(&hash, "parol-12345"));
        assert!(!verify_password(&hash, "parol-12346"));
    }

    #[test]
    fn verify_checks_password_even_for_unknown_username() {
        let store = store_with_anna("$argon2id$placeholder");
        let checks = Arc::new(Mutex::new(0usize));
        let counter = Arc::clone(&checks);
        let identity = PasswordIdentity::with_verifier(store, move |_, _| {
            *counter.lock().unwrap() += 1;
            false
        });
        let unknown = identity.verify("ghost", "whatever").unwrap();
        assert_eq!(unknown, None, "логина нет — учётки нет");
        assert_eq!(
            *checks.lock().unwrap(),
            1,
            "пароль проверяется и на несуществующем логине: время ответа ровное"
        );
    }

    #[test]
    fn correct_credentials_find_the_account() {
        let hash = hash_password("parol-12345").unwrap();
        let identity = PasswordIdentity::new(store_with_anna(&hash));
        assert_eq!(
            identity.verify("anna", "parol-12345").unwrap().unwrap().username,
            "anna"
        );
        assert!(identity.verify("anna", "wrong").unwrap().is_none(), "неверный пароль");
        assert!(
            identity.verify("ghost", "parol-12345").unwrap().is_none(),
            "чужой логин"
        );
    }

    #[test]
    fn delay_grows_after_threshold_and_caps() {
        let base = Duration::from_millis(500);
        let cap = Duration::from_secs(5);
        assert_eq!(delay_for(0, 3, base, cap), Duration::ZERO);
        assert_eq!(
            delay_for(2, 3, base, cap),
            Duration::ZERO,
            "до трёх неудач ждать не нужно"
        );
        assert_eq!(delay_for(3, 3, base, cap), base, "четвёртая попытка ждёт базу");
        assert_eq!(delay_for(4, 3, base, cap), Duration::from_secs(1));
        assert_eq!(delay_for(5, 3, base, cap), Duration::from_secs(2));
        assert_eq!(delay_for(100, 3, base, cap), cap, "потолок");
    }

    #[test]
    fn limiter_counts_by_username_and_resets_on_success() {
        let limiter = LoginLimiter::new(3, Duration::from_millis(10), Duration::from_millis(50), 10_000);
        assert_eq!(limiter.delay("anna"), Duration::ZERO);
        for _ in 0..3 {
            limiter.record_failure("anna");
        }
        assert_eq!(limiter.delay("anna"), Duration::from_millis(10));
        assert_eq!(limiter.delay("peter"), Duration::ZERO, "счёт по логину раздельный");
        limiter.reset("anna");
        assert_eq!(limiter.delay("anna"), Duration::ZERO, "успех обнуляет");
    }

    #[test]
    fn limiter_stops_remembering_new_usernames_past_the_ceiling() {
        let limiter = LoginLimiter::new(3, Duration::from_millis(10), Duration::from_millis(50), 2);
        for _ in 0..3 {
            limiter.record_failure("anna");
        }
        limiter.record_failure("peter");
        for _ in 0..3 {
            limiter.record_failure("ghost");
        }
        assert_eq!(
            limiter.delay("ghost"),
            Duration::ZERO,
            "третий логин сверх потолка не запомнился — пауза не растёт"
        );
        assert_eq!(
            limiter.delay("anna"),
            Duration::from_millis(10),
            "ранее запомненные счётчики работают как прежде"
        );
        assert_eq!(limiter.delay("peter"), Duration::ZERO, "запомненный счётчик сохранён");
    }

    #[test]
    fn session_expiry_and_touch_bounds() {
        let now = 1_800_000_000;
        let month = SESSION_TTL_SECS;
        assert!(!session_is_expired(now - month, now), "ровно месяц назад — на грани");
        assert!(!session_is_expired(now - month + 1, now));
        assert!(session_is_expired(now - month - 1, now), "старше месяца — просрочена");
        let hour = SESSION_TOUCH_SECS;
        assert!(!session_needs_touch(now - hour + 1, now));
        assert!(session_needs_touch(now - hour, now), "час и старше — пора писать");
    }
}
