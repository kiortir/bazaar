//! Реестр жетонов убиваемой синтетики; путь для каркаса E2E:
//! `kiotalk_client::audio::pullable::pull_synthetic`.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, MutexGuard},
};
use tokio::sync::mpsc::UnboundedSender;

/// Реестр убиваемой синтетики: жетон → отправитель канала убийства. Запись ставит
/// старт `pullable-…`; снимают её «выдёргивание» (`pull_synthetic`) или сама нить-
/// владелец, уходя тихо. Нить снимает запись только свою — пока владеет ею.
/// Инициализация ленивая: `HashMap::new` не const на нынешнем тулчейне (E0015),
/// компилятор предлагает `LazyLock` — на поведение не влияет, карта и мьютекс те же.
static PULLABLE: LazyLock<Mutex<HashMap<String, UnboundedSender<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Смотр реестра: отравленный мьютекс не беда — паника держателя не портит карту.
pub(crate) fn registry() -> MutexGuard<'static, HashMap<String, UnboundedSender<String>>> {
    PULLABLE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Снимает запись жетона, если она ещё принадлежит владельцу `own`: проверка
/// `same_channel` и снятие — под одним захватом мьютекса, чужую запись (жетон занял
/// новый захват) хелпер не трогает. Зовёт нить-владелец при уходе и ветвь отказа
/// спавна — когда запись уже стоит, а нить, снимающая её сама, не родилась.
pub(crate) fn release_token(token: &str, own: &UnboundedSender<String>) {
    let mut guard = registry();
    if guard.get(token).is_some_and(|sender| sender.same_channel(own)) {
        guard.remove(token);
    }
}

/// «Выдёргивает» убиваемое синтетическое устройство: нить генератора получает `reason`,
/// шлёт её в канал смерти тракта (`ended`) и гаснет — тот же громкий конец, что у
/// WASAPI-захвата при исчезновении устройства. `true` — запись была и канал убийства
/// принял причину (`send` прошёл): нить увидит её при ближайшей проверке тика; это НЕ
/// гарантия доставки до канала смерти тракта — `ended` нить шлёт сама, и дойдёт ли
/// причина, зависит от живости приёмника. `false` — записи нет: не создавалась,
/// снята прежним «выдёргиванием» или нить умерла тихо. Ручка приёмки (спека У8):
/// из живого клиента недостижима — идентификаторы WASAPI (GUID) не содержат префикса
/// `synthetic:`.
#[must_use]
pub fn pull_synthetic(token: &str, reason: &str) -> bool {
    let Some(sender) = registry().remove(token) else {
        return false;
    };
    sender.send(reason.to_string()).is_ok()
}
