use super::{Action, Format, Meeting, NO_MATCH, View, button, date, dropdown, summary};
use kiotalk_core::transcript::{
    Segment, Transcript,
    export::{line, timestamp},
};
use std::collections::BTreeSet;

const SILENCE: &str = "Речь не обнаружена.";
const COPY_ALL: &str = "Копировать всё";
const COPY_PART: &str = "Копировать выбор";

#[derive(Default)]
pub(super) struct Card {
    extra: usize,
    query: String,
    speaker: String,
    picked: BTreeSet<usize>,
    revision: Option<u64>,
}

fn explanation(m: &Meeting) -> &'static str {
    if m.version.as_ref().is_some_and(|v| !v.has_key) {
        return "Проверьте подтверждение устройства. Для старых встреч понадобится помощь участника с ключом.";
    }
    match m.state.as_str() {
        "incomplete" => "Автору нужно проверить, удалось ли сохранить запись на его компьютере.",
        "waiting_source" => "Откройте приложение на компьютере, где сохранилась запись.",
        "queued" => "Автор может начать распознавание в настройках профиля.",
        "failed" => "Автору нужно проверить запись и настройки распознавания.",
        _ => "Обновим карточку, когда текст будет готов.",
    }
}

fn matches(s: &Segment, speaker: &str, query: &str) -> bool {
    (speaker.is_empty() || s.account_id == speaker) && (query.is_empty() || s.text.to_lowercase().contains(query))
}

fn copy(text: &Transcript, picked: Option<&BTreeSet<usize>>) -> String {
    text.segments
        .iter()
        .enumerate()
        .filter(|(i, _)| picked.is_none_or(|p| p.contains(i)))
        .map(|(_, s)| line(s))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Card {
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        m: &Meeting,
        text: Option<&Transcript>,
        view: &View<'_>,
        listen: bool,
    ) -> Option<Action> {
        summary(ui, m);
        if !m.participants.is_empty() {
            ui.label(format!(
                "Участники — {}",
                m.participants
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if let Some(v) = &m.version {
            ui.small(format!(
                "Опубликовано {} · Версия {}",
                date(v.published_at_ms),
                v.revision
            ));
        }
        ui.separator();
        let Some(text) = text else {
            if !m.version.as_ref().is_some_and(|v| v.has_key) {
                ui.label(explanation(m));
            } else if view.offline {
                ui.label("Текст ещё не сохранён на этом компьютере. Восстановите связь и обновите встречу.");
            } else if view.busy {
                ui.label("Получаем и проверяем расшифровку…");
            } else if button(ui, "Получить текст").clicked() {
                return Some(Action::Open(m.meeting_id.clone()));
            }
            return None;
        };
        if self.revision != Some(text.revision.revision) {
            *self = Self {
                revision: Some(text.revision.revision),
                ..Self::default()
            };
        }
        self.transcript(ui, text, listen)
    }

    fn transcript(&mut self, ui: &mut egui::Ui, text: &Transcript, listen: bool) -> Option<Action> {
        let mut export = None;
        ui.horizontal_wrapped(|ui| {
            if !text.segments.is_empty() {
                if button(ui, COPY_ALL).clicked() {
                    ui.ctx().copy_text(copy(text, None));
                }
                if !self.picked.is_empty() && button(ui, COPY_PART).clicked() {
                    ui.ctx().copy_text(copy(text, Some(&self.picked)));
                }
            }
            ui.menu_button("Экспорт", |ui| {
                for format in Format::ALL {
                    if button(ui, &format.extension().to_uppercase()).clicked() {
                        export = Some(Action::Export(format));
                        ui.close();
                    }
                }
            });
        });
        if text.segments.is_empty() {
            ui.label(SILENCE);
            return export;
        }
        ui.horizontal_wrapped(|ui| {
            dropdown(
                ui,
                "Все участники",
                &mut self.speaker,
                text.segments
                    .iter()
                    .map(|s| (s.account_id.as_str(), s.name.as_str()))
                    .collect(),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Поиск в репликах")
                    .desired_width(210.0),
            )
            .accessible_name("Поиск в репликах");
            if !self.picked.is_empty() && button(ui, &format!("Снять выбор ({})", self.picked.len())).clicked()
            {
                self.picked.clear();
            }
        });
        let query = self.query.trim().to_lowercase();
        let mut found = false;
        for (position, (i, s)) in text
            .segments
            .iter()
            .enumerate()
            .filter(|(_, s)| matches(s, &self.speaker, &query))
            .enumerate()
        {
            if position >= 100 + self.extra {
                if button(ui, "Показать ещё реплики").clicked() {
                    self.extra += 100;
                }
                break;
            }
            found = true;
            ui.separator();
            ui.push_id(i, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let mut picked = self.picked.contains(&i);
                    if ui.checkbox(&mut picked, timestamp(s.start_ms)).changed() {
                        if picked {
                            self.picked.insert(i);
                        } else {
                            self.picked.remove(&i);
                        }
                    }
                    if listen && button(ui, "Прослушать реплику").clicked() {
                        export = Some(Action::Play(i));
                    }
                    if button(ui, "Копировать").clicked() {
                        ui.ctx().copy_text(line(s));
                    }
                });
                ui.colored_label(crate::ui::theme::BLUE_TEXT, &s.name);
                ui.colored_label(crate::ui::theme::TEXT, &s.text);
            });
        }
        if !found {
            ui.label(NO_MATCH);
        }
        export
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_uses_original_order_across_speaker_and_text_filters() {
        let t: Transcript = serde_json::from_slice(include_bytes!(
            "../../../../../core/tests/fixtures/transcription/examples/transcript.json"
        ))
        .unwrap();
        let s = &t.segments[0];
        assert!(matches(s, &s.account_id, "начин"));
        assert!(!matches(s, "foreign", ""));
        assert_eq!(copy(&t, Some(&BTreeSet::from([0]))), line(s));
        assert_eq!(copy(&t, None).lines().count(), t.segments.len());
    }
}
