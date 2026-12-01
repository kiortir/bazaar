//! Локальные команды у базы: `create-admin` и `reset-password`
//! (спека У3, раздел 6). Сервис может не работать: CLI работает с базой
//! напрямую через `SqliteStore`.

use std::path::Path;

use kiotalk_link_service::auth::hash_password;
use kiotalk_link_service::ident::random_account_id;
use kiotalk_link_service::sqlite::SqliteStore;
use kiotalk_link_service::store::{
    Store, StoreError, StoredAccount, display_name_is_valid, normalize_username, now_unix, password_is_valid,
};

use crate::error::AdminError;

/// Ошибка базы — ошибка операции с русским текстом.
fn database(error: &StoreError) -> AdminError {
    AdminError::Invalid(format!("База данных: {error}"))
}

/// Пароль команды: флаг → переменная `KIOTALK_ADMIN_PASSWORD` → скрытый
/// ввод в терминале (спека У3, раздел 7).
pub(crate) fn resolve_password(flag: Option<&str>) -> Result<String, AdminError> {
    if let Some(password) = flag {
        return Ok(password.to_string());
    }
    if let Ok(password) = std::env::var("KIOTALK_ADMIN_PASSWORD") {
        return Ok(password);
    }
    rpassword::prompt_password("Пароль: ").map_err(|_| AdminError::Invalid("Пароль не введён".to_string()))
}

/// Пароль с проверкой допустимой длины.
fn checked_password(flag: Option<&str>) -> Result<String, AdminError> {
    let password = resolve_password(flag)?;
    if !password_is_valid(&password) {
        return Err(AdminError::Invalid(
            "Пароль должен быть от 8 до 128 символов".to_string(),
        ));
    }
    Ok(password)
}

fn open_store(db: &Path) -> Result<SqliteStore, AdminError> {
    SqliteStore::open(db).map_err(|error| AdminError::Invalid(format!("Не удалось открыть базу: {error}")))
}

/// Создать администратора у базы (спека У3, раздел 6). Повторный логин —
/// отказ; уже существующие администраторы новому не мешают (зонтик, §15).
///
/// # Errors
///
/// Логин вне допустимого набора, имя длиннее 64 символов, пароль короче
/// 8 символов, логин занят, база не открылась или не приняла запись.
pub fn create_admin(
    db: &Path,
    login: &str,
    name: Option<&str>,
    password: Option<&str>,
) -> Result<StoredAccount, AdminError> {
    let username =
        normalize_username(login).ok_or_else(|| AdminError::Invalid("Логин вне допустимого набора".to_string()))?;
    // Имя по умолчанию — логин как введён.
    let display_name = name.unwrap_or(login).to_string();
    if !display_name_is_valid(&display_name) {
        return Err(AdminError::Invalid("Имя должно быть от 1 до 64 символов".to_string()));
    }
    let password = checked_password(password)?;
    let store = open_store(db)?;
    // Предварительная проверка занятости: честный текст вместо ошибки базы.
    if store
        .account_by_username(&username)
        .map_err(|error| database(&error))?
        .is_some()
    {
        return Err(AdminError::Invalid("Логин уже занят".to_string()));
    }
    let account = StoredAccount {
        id: random_account_id(),
        username,
        display_name,
        password_hash: hash_password(&password).map_err(AdminError::Invalid)?,
        is_admin: true,
    };
    store
        .create_account(&account, now_unix())
        .map_err(|error| database(&error))?;
    Ok(account)
}

/// Сбросить пароль любого логина у базы и отозвать все его сессии
/// (спека У3, раздел 6; зонтик, раздел 4).
///
/// # Errors
///
/// Пароль короче 8 символов, учётка не найдена, база не открылась или
/// не приняла запись.
pub fn reset_password(db: &Path, login: &str, password: Option<&str>) -> Result<StoredAccount, AdminError> {
    // Логин вне допустимого набора не может быть ничьим: учётки нет.
    let username = normalize_username(login).ok_or(AdminError::UnknownAccount)?;
    let password = checked_password(password)?;
    let store = open_store(db)?;
    let account = store
        .account_by_username(&username)
        .map_err(|error| database(&error))?
        .ok_or(AdminError::UnknownAccount)?;
    let password_hash = hash_password(&password).map_err(AdminError::Invalid)?;
    store
        .set_password(&account.id, &password_hash)
        .map_err(|error| database(&error))?;
    store
        .revoke_account_sessions(&account.id)
        .map_err(|error| database(&error))?;
    Ok(StoredAccount {
        password_hash,
        ..account
    })
}
