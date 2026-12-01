//! Ввод ссылки на экране «Добавить сервер» (спека У2, раздел 7): поле различает
//! пустой и непустой ввод, чтобы показать честный отказ. Проверка сети удалена
//! вместе со ссылками; экран сообщит «вход по ссылке выключен» (снято в У6).

/// Что видно на экране по мере ввода ссылки (снято в У6).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LinkState {
    /// Поле пусто или из пробелов.
    #[default]
    Empty,
    /// Ввод отличим от пустого — показываем честный отказ.
    Disabled,
}

/// Чистая логика ввода ссылки; проверка сети удалена вместе со ссылками (спека У2).
#[derive(Debug, Default)]
pub struct LinkCheck {
    state: LinkState,
}

impl LinkCheck {
    /// Правка поля: пустое или из пробелов — «нечего читать», иначе — честный отказ.
    pub fn on_edit(&mut self, text: &str) {
        self.enter(text);
    }

    /// Вставка из буфера: та же логика, что и правка.
    pub fn on_paste(&mut self, text: &str) {
        self.enter(text);
    }

    /// Пустое поле и поле из пробелов человек не различает: оба — «нечего читать».
    fn enter(&mut self, text: &str) {
        self.state = if text.trim().is_empty() {
            LinkState::Empty
        } else {
            LinkState::Disabled
        };
    }

    /// Состояние для экрана.
    #[must_use]
    pub fn state(&self) -> LinkState {
        self.state.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_link_is_refused_with_the_disabled_message() {
        let mut check = LinkCheck::default();
        check.on_paste("https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq");
        assert_eq!(check.state(), LinkState::Disabled);
    }

    #[test]
    fn empty_and_blank_stay_empty() {
        let mut check = LinkCheck::default();
        check.on_edit("");
        assert_eq!(check.state(), LinkState::Empty);
        check.on_edit("   ");
        assert_eq!(check.state(), LinkState::Empty);
    }
}
