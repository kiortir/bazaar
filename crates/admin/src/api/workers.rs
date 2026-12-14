//! Назначение действительно только после согласия на выбранном компьютере.
use super::{AdminApi, AdminError, Value};

fn segment(id: &str) -> Result<&str, AdminError> {
    if !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        Ok(id)
    } else {
        Err(AdminError::Invalid("Недопустимый идентификатор".into()))
    }
}

impl AdminApi {
    /// Все страницы списка подтверждённых компьютеров.
    /// # Errors
    /// Служба не ответила, отклонила запрос или вернула неверную страницу.
    pub fn list_workers(&mut self, server: &str) -> Result<Value, AdminError> {
        let path = format!("/api/v1/servers/{}/workers", segment(server)?);
        let mut url = path.clone();
        let mut cursor = String::new();
        let mut items = Vec::new();
        loop {
            let page = self.call("GET", &url, None)?;
            items.extend_from_slice(page["items"].as_array().ok_or(AdminError::Rejected)?);
            if page["next_cursor"].is_null() {
                break;
            }
            let next = segment(page["next_cursor"].as_str().ok_or(AdminError::Rejected)?)?;
            if next <= cursor.as_str() {
                return Err(AdminError::Rejected);
            }
            next.clone_into(&mut cursor);
            url = format!("{path}?cursor={cursor}");
        }
        Ok(serde_json::json!({"items":items}))
    }

    /// Изменить назначение, только если администратор видел актуальную версию.
    /// # Errors
    /// Неверный идентификатор, устаревшая версия, отказ или сбой связи.
    pub fn set_worker(
        &mut self,
        server: &str,
        account: &str,
        device: &str,
        generation: u32,
        enable: bool,
    ) -> Result<Value, AdminError> {
        let path = format!("/api/v1/servers/{}/workers/{}", segment(server)?, segment(account)?);
        let body = serde_json::json!({"device_id":segment(device)?,"generation":generation});
        self.call(if enable { "PUT" } else { "DELETE" }, &path, Some(body.to_string()))
    }
}
