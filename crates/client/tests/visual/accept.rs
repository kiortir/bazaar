//! Геометрические правила вёрстки над фигурами кадра (спека, раздел 7).
use egui::epaint::ClippedShape;

/// Нарушение правила: что, где, с чем и на сколько (спека, разделы 3 и 7).
pub struct Violation {
    /// Имя правила: `no_overlaps` | `text_fits_container` | `within_viewport`.
    pub rule: &'static str,
    /// Текст субъекта.
    pub subject: String,
    /// Прямоугольник субъекта.
    pub rect: egui::Rect,
    /// Второй субъект (для `no_overlaps`).
    pub other: Option<(String, egui::Rect)>,
    /// Величина перекрытия/выхода, px.
    pub delta_px: f32,
}

/// Текст кадра: строка, прямоугольник и clip-прямоугольник контейнера.
pub struct TextBox {
    /// Нарисованный текст.
    pub text: String,
    /// Прямоугольник галлеи.
    pub rect: egui::Rect,
    /// Clip-прямоугольник контейнера (слой рисования).
    pub clip: egui::Rect,
}

/// Тексты кадра из фигур.
pub fn text_boxes(shapes: &[ClippedShape]) -> Vec<TextBox> {
    shapes
        .iter()
        .filter_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => {
                let rect = egui::Rect::from_min_size(text.pos, text.galley.size());
                // Левый край — по первому глифу каждой строки
                // (`rect_without_leading_space`): строка разметки в обёртке egui
                // несёт ведущее пространство от начала строки, и галлея кнопки
                // «Перейти» из сцены `lobby_with_toasts` начиналась от начала
                // строки, накрывая текст тоста без наложения глифов. Остальные
                // края — от галлеи: боковые подшины глифов и хвостовое
                // пространство — часть строки текста, правило не должно их ни
                // прощать, ни ужимать (квадры соседних текстов соприкасаются
                // с наложением до ~пикселя — таков шрифтовой расклад).
                let mut left: Option<f32> = None;
                for row in &text.galley.rows {
                    if row.glyphs.is_empty() {
                        continue; // строка без глифов: левый край не задаёт
                    }
                    let row_left = text.pos.x + row.rect_without_leading_space().left();
                    left = Some(left.map_or(row_left, |acc| acc.min(row_left)));
                }
                let rect = left.map_or(rect, |left| {
                    egui::Rect::from_min_max(egui::pos2(left, rect.top()), egui::pos2(rect.right(), rect.bottom()))
                });
                Some(TextBox {
                    text: text.galley.text().to_owned(),
                    rect,
                    clip: clipped.clip_rect,
                })
            }
            _ => None,
        })
        .collect()
}

/// Пустая галлея правилам не интересна: пересечься и вылезти не может.
fn empty(boxed: &TextBox) -> bool {
    boxed.text.is_empty() || !boxed.rect.is_positive()
}

/// Пересечение текст-текст в одном clip-слое; `allowed` — пары намеренно наложенных.
pub fn no_overlaps(texts: &[TextBox], allowed: &[(&str, &str)]) -> Vec<Violation> {
    let mut violations = Vec::new();
    for (i, a) in texts.iter().enumerate() {
        if empty(a) {
            continue;
        }
        for b in &texts[i + 1..] {
            if empty(b) {
                continue;
            }
            // Разные clip — разные слои: наложение не считается.
            if a.clip != b.clip {
                continue;
            }
            // Точный дубликат (одинаковая строка и прямоугольник) — egui рисует
            // некоторые галлеи дважды для тени.
            if a.text == b.text && a.rect == b.rect {
                continue;
            }
            let allowed_pair = allowed.iter().any(|&(x, y)| {
                (x == a.text.as_str() && y == b.text.as_str()) || (x == b.text.as_str() && y == a.text.as_str())
            });
            if allowed_pair {
                continue;
            }
            // `intersect` при отсутствии пересечения даёт неположительный
            // прямоугольник — такие отсеиваются `is_positive`.
            let intersection = a.rect.intersect(b.rect);
            if intersection.is_positive() {
                violations.push(Violation {
                    rule: "no_overlaps",
                    subject: a.text.clone(),
                    rect: a.rect,
                    other: Some((b.text.clone(), b.rect)),
                    delta_px: intersection.width().min(intersection.height()),
                });
            }
        }
    }
    violations
}

/// Текст вылезает из clip-контейнера вправо (горизонталь; вертикаль — нормальный
/// скролл, спека, раздел 7).
pub fn text_fits_container(texts: &[TextBox]) -> Vec<Violation> {
    texts
        .iter()
        // Полпикселя допуска: попадание в целевой пиксель — не нарушение.
        .filter(|boxed| boxed.rect.right() > boxed.clip.right() + 0.5)
        .map(|boxed| Violation {
            rule: "text_fits_container",
            subject: boxed.text.clone(),
            rect: boxed.rect,
            other: None,
            delta_px: boxed.rect.right() - boxed.clip.right(),
        })
        .collect()
}

/// Слой скролла: clip строго внутри вьюпорта, с полупиксельным допуском внутрь.
/// Clip, совпадающий с вьюпортом или доходящий до его края, — корневой слой окна.
/// «почему»: допуск направлен внутрь — вариант с допуском наружу относил бы
/// `clip == viewport` к скроллу и пропускал бы корневой случай.
///
/// Известные края классификации: скролл-контейнер, распластанный до края
/// вьюпорта, классифицируется корневым слоем — возможны ложные срабатывания
/// на обрезанном контенте; корневая панель с отступами со всех сторон
/// классифицируется скроллом — возможны пропуски. Правка не запланирована:
/// ложные срабатывания гасятся allowlist'ом сцены (спека, раздел 7).
fn scroll_layer(clip: &egui::Rect, viewport: &egui::Rect) -> bool {
    clip.left() >= viewport.left() + 0.5
        && clip.right() <= viewport.right() - 0.5
        && clip.top() >= viewport.top() + 0.5
        && clip.bottom() <= viewport.bottom() - 0.5
}

/// Текст за пределами вьюпорта. Слои, обрезанные контейнером строго внутри
/// вьюпорта (скролл-контент), не проверяются: их обрезали нарочно
/// (спека, раздел 7); корневой слой окна проверяется.
pub fn within_viewport(texts: &[TextBox], viewport: egui::Rect) -> Vec<Violation> {
    texts
        .iter()
        // Скролл-слой пропускаем: его clip строго внутри вьюпорта, контент
        // нарочно обрезан контейнером и сам по себе за вьюпорт вылезти не мог.
        .filter(|boxed| !scroll_layer(&boxed.clip, &viewport))
        .filter(|boxed| !viewport.contains_rect(boxed.rect))
        .map(|boxed| {
            let left = viewport.left() - boxed.rect.left();
            let right = boxed.rect.right() - viewport.right();
            let top = viewport.top() - boxed.rect.top();
            let bottom = boxed.rect.bottom() - viewport.bottom();
            Violation {
                rule: "within_viewport",
                subject: boxed.text.clone(),
                rect: boxed.rect,
                other: None,
                delta_px: left.max(right).max(top).max(bottom),
            }
        })
        .collect()
}

/// Отчёт: строка на нарушение; пустая строка — нарушений нет.
pub fn report(violations: &[Violation]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for violation in violations {
        let line = match violation.rule {
            // «почему»: в брифе пример «перекрытие 12.0×4.0px», но `Violation`
            // несёт только `delta_px` (меньшую сторону) — печатается одна дельта.
            "no_overlaps" => match &violation.other {
                Some((other, other_rect)) => format!(
                    "{}: текст «{}» {} пересекает текст «{}» {}, перекрытие {:.1}px",
                    violation.rule,
                    violation.subject,
                    fmt_rect(&violation.rect),
                    other,
                    fmt_rect(other_rect),
                    violation.delta_px,
                ),
                // Пара без второго субъекта не маскируется под другое правило.
                None => format!(
                    "{}: текст «{}» {} — у нарушения нет второго субъекта",
                    violation.rule,
                    violation.subject,
                    fmt_rect(&violation.rect),
                ),
            },
            "text_fits_container" => format!(
                "{}: текст «{}» {} вылезает из контейнера вправо на {:.1}px",
                violation.rule,
                violation.subject,
                fmt_rect(&violation.rect),
                violation.delta_px,
            ),
            "within_viewport" => format!(
                "{}: текст «{}» {} за пределами вьюпорта, выход {:.1}px",
                violation.rule,
                violation.subject,
                fmt_rect(&violation.rect),
                violation.delta_px,
            ),
            // Незнакомое правило не маскируется под известные — строка явно
            // помечена как неописанное.
            _ => format!("{}: правило без описания в report", violation.rule),
        };
        lines.push(line);
    }
    lines.join("\n")
}

/// Прямоугольник в формате `[x0 y0 … x1 y1]`.
fn fmt_rect(rect: &egui::Rect) -> String {
    format!(
        "[{:.1} {:.1} … {:.1} {:.1}]",
        rect.left(),
        rect.top(),
        rect.right(),
        rect.bottom()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Тост с кнопкой «Перейти» из сцены `lobby_with_toasts`: в горизонтальной
    /// обёртке egui рисует галлею кнопки от начала строки, и её прямоугольник
    /// накрывает текст тоста без фактического наложения глифов. Текст кадра
    /// должен считаться по «чернилам» (глифам), не по строке разметки.
    #[test]
    fn toast_button_ink_does_not_overlap_the_toast_text() {
        use std::time::{Duration, Instant};
        let ctx = egui::Context::default();
        kiotalk_client::ui::theme::install(&ctx);
        let mut toasts = kiotalk_client::ui::toasts::Toasts::default();
        // Тост на час вперёд: не истечёт за прогон, как в сцене (§5: файлы
        // сцена не открывает, кнопку никто не жмёт).
        toasts.push_folder_at(
            "Запись остановлена. Файлы: C:\\Записи\\встреча".to_string(),
            Some(std::path::PathBuf::from("C:\\Записи\\встреча")),
            Instant::now() + Duration::from_secs(3600),
        );
        let _input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, crate::harness::VIEWPORT)),
            ..Default::default()
        };
        // Кадры с шагом по времени: прозрачность тоста анимируется от нуля, и
        // egui не отдаёт формы полностью прозрачного содержимого (Shape::Noop) —
        // снимаем устоявшийся кадр, как это делает харнесс сцен.
        let mut shapes = Vec::new();
        for t in [0.0, 0.2, 0.4] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, crate::harness::VIEWPORT)),
                time: Some(t),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let _ = toasts.show_at(ui, &ctx, kiotalk_client::ui::toasts::MARGIN);
            });
            shapes = std::mem::take(&mut output.shapes);
            output.drop_without_applying_deltas();
        }
        let texts = text_boxes(&shapes);
        assert!(
            texts.iter().any(|t| t.text == "Перейти"),
            "кнопка тоста в кадре: {:?}",
            texts.iter().map(|t| t.text.as_str()).collect::<Vec<_>>()
        );
        assert!(
            no_overlaps(&texts, &[]).is_empty(),
            "галлея кнопки не должна накладываться на текст тоста"
        );
    }

    /// Рисует подписи в заданных прямоугольниках и возвращает тексты кадра.
    fn frame(labels: &[(egui::Rect, &str)]) -> Vec<TextBox> {
        let ctx = egui::Context::default();
        kiotalk_client::ui::theme::install(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, crate::harness::VIEWPORT)),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            for (rect, label) in labels {
                // «почему»: `ctx.fonts` отдаёт `&FontsView`, а `layout_no_wrap`
                // требует `&mut` — раскладываем через painter, как в widgets.rs.
                let galley = ui.painter().layout_no_wrap(
                    (*label).to_owned(),
                    egui::FontId::proportional(14.0),
                    egui::Color32::WHITE,
                );
                ui.painter().galley(rect.min, galley, egui::Color32::WHITE);
            }
        });
        let shapes = std::mem::take(&mut output.shapes);
        output.drop_without_applying_deltas();
        text_boxes(&shapes)
    }

    // «почему»: `Rect::from_min_size` в egui 0.37 не const — константы собраны
    // через const `from_min_max`; левый верхний угол — как в брифе.
    const INSIDE_A: egui::Rect = egui::Rect::from_min_max(egui::pos2(20.0, 20.0), egui::pos2(120.0, 40.0));
    const INSIDE_B: egui::Rect = egui::Rect::from_min_max(egui::pos2(20.0, 60.0), egui::pos2(120.0, 80.0));
    /// B сдвинут в пересечение с A: галлеи начинаются почти в одной точке,
    /// так что перекрытие есть при любых метриках шрифта.
    const OVERLAP_B: egui::Rect = egui::Rect::from_min_max(egui::pos2(22.0, 22.0), egui::pos2(122.0, 42.0));
    /// A целиком за правым краем вьюпорта (1280).
    const OUTSIDE_A: egui::Rect = egui::Rect::from_min_max(egui::pos2(1300.0, 20.0), egui::pos2(1400.0, 40.0));

    #[test]
    fn disjoint_texts_produce_no_violations() {
        let texts = frame(&[(INSIDE_A, "A"), (INSIDE_B, "B")]);
        let viewport = crate::harness::viewport_rect();
        assert_eq!(texts.len(), 2, "обе подписи в кадре");
        assert_eq!(texts[0].clip, viewport, "clip подписи — вьюпорт");
        assert!(no_overlaps(&texts, &[]).is_empty(), "без наложений");
        assert!(text_fits_container(&texts).is_empty(), "текст в контейнере");
        assert!(within_viewport(&texts, viewport).is_empty(), "текст в кадре");
        assert_eq!(report(&[]), "", "нарушений нет — отчёт пуст");
    }

    #[test]
    fn overlapping_texts_are_reported_with_pair_and_delta() {
        let texts = frame(&[(INSIDE_A, "A"), (OVERLAP_B, "B")]);
        let violations = no_overlaps(&texts, &[]);
        assert_eq!(violations.len(), 1, "пересекается одна пара");
        let violation = &violations[0];
        assert_eq!(violation.rule, "no_overlaps");
        assert_eq!(violation.subject, "A", "первый субъект пары");
        assert!(violation.delta_px > 0.0, "дельта — величина перекрытия");
        assert_eq!(violation.rect, texts[0].rect, "прямоугольник субъекта");
        assert!(
            matches!(&violation.other, Some((text, rect)) if text == "B" && *rect == texts[1].rect),
            "второй субъект — «B» с его прямоугольником"
        );
    }

    #[test]
    fn allowlisted_pair_is_not_reported() {
        let texts = frame(&[(INSIDE_A, "A"), (OVERLAP_B, "B")]);
        assert!(
            no_overlaps(&texts, &[("A", "B")]).is_empty(),
            "пара из allowed в прямом порядке не нарушает"
        );
        assert!(
            no_overlaps(&texts, &[("B", "A")]).is_empty(),
            "пара из allowed в обратном порядке не нарушает"
        );
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "проверяем точную разность координат")]
    fn text_overflowing_its_clip_to_the_right_is_reported() {
        let mut texts = frame(&[(INSIDE_A, "длинная строка для переполнения")]);
        assert_eq!(texts.len(), 1, "подпись в кадре");
        // «почему»: правило чисто геометрическое — clip контейнера задаём уже
        // готовому тексту: контейнер уже галлеи по горизонтали, вертикаль в норме.
        texts[0].clip = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(50.0, 800.0));
        let violations = text_fits_container(&texts);
        assert_eq!(violations.len(), 1, "вылезание вправо ловится");
        let violation = &violations[0];
        assert_eq!(violation.rule, "text_fits_container");
        assert_eq!(
            violation.delta_px,
            texts[0].rect.right() - texts[0].clip.right(),
            "дельта — излишек вправо"
        );
        let line = report(&violations);
        assert!(line.contains("text_fits_container"), "имя правила: {line}");
        assert!(line.contains("вправо"), "сторона названа: {line}");
    }

    #[test]
    fn vertical_clip_overflow_is_not_reported() {
        let mut texts = frame(&[(INSIDE_A, "строка ниже контейнера")]);
        // Контейнер заканчивается выше галлеи: вертикаль — нормальный скролл.
        texts[0].clip = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1280.0, 10.0));
        assert!(
            texts[0].rect.top() > texts[0].clip.bottom(),
            "сценарий: галлея целиком ниже clip"
        );
        assert!(
            text_fits_container(&texts).is_empty(),
            "вертикальное переполнение — не нарушение (спека, раздел 7)"
        );
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "проверяем точную разность координат")]
    fn text_outside_viewport_is_reported() {
        let texts = frame(&[(OUTSIDE_A, "A")]);
        let viewport = crate::harness::viewport_rect();
        assert_eq!(texts[0].clip, viewport, "корневой слой: clip совпадает с вьюпортом");
        let violations = within_viewport(&texts, viewport);
        assert_eq!(violations.len(), 1, "текст за правым краем ловится");
        let violation = &violations[0];
        assert_eq!(violation.rule, "within_viewport");
        assert_eq!(violation.subject, "A");
        assert_eq!(
            violation.delta_px,
            texts[0].rect.right() - viewport.right(),
            "дельта — выход за правый край"
        );
    }

    #[test]
    fn text_clipped_by_inner_scroll_area_is_not_reported() {
        // Галлея ниже нижнего края вьюпорта (800), как в скролл-контенте.
        let below_viewport = egui::Rect::from_min_max(egui::pos2(20.0, 790.0), egui::pos2(120.0, 810.0));
        let mut texts = frame(&[(below_viewport, "строка в скролле")]);
        let viewport = crate::harness::viewport_rect();
        // ScrollArea обрезает контент строго внутри вьюпорта.
        texts[0].clip = egui::Rect::from_min_max(egui::pos2(10.0, 10.0), egui::pos2(600.0, 700.0));
        assert!(
            viewport.contains_rect(texts[0].clip),
            "сценарий: clip скролла строго внутри вьюпорта"
        );
        assert!(
            !viewport.contains_rect(texts[0].rect),
            "сценарий: галлея вылезает за нижний край вьюпорта"
        );
        assert!(
            within_viewport(&texts, viewport).is_empty(),
            "обрезанный скроллом текст — не нарушение (спека, раздел 7)"
        );
        assert!(text_fits_container(&texts).is_empty(), "горизонталь скролла в порядке");
    }

    #[test]
    fn report_names_rule_subject_and_pixels() {
        let texts = frame(&[(INSIDE_A, "A"), (OVERLAP_B, "B")]);
        let violations = no_overlaps(&texts, &[]);
        assert_eq!(violations.len(), 1, "сценарий: одно наложение");
        let line = report(&violations);
        assert!(line.contains("no_overlaps"), "имя правила: {line}");
        assert!(line.contains("«A»"), "первый субъект: {line}");
        assert!(line.contains("«B»"), "второй субъект: {line}");
        assert!(
            line.contains(&format!("{:.1}", violations[0].delta_px)),
            "дельта с одним знаком: {line}"
        );
        let rect = texts[0].rect;
        let expected_rect = format!(
            "[{:.1} {:.1} … {:.1} {:.1}]",
            rect.left(),
            rect.top(),
            rect.right(),
            rect.bottom()
        );
        assert!(line.contains(&expected_rect), "прямоугольник субъекта: {line}");
    }
}
