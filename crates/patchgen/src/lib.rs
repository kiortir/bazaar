//! Генератор дельта-патчей для релизов kiotalk: zstd-фрейм «patch-from»,
//! словарь сжатия — байты предыдущей версии. Клиент разворачивает такие
//! патчи в `update.rs` (`apply_patch`), этот крейт строит их при выпуске.

#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        reason = "в тестах падение — и есть проверка; разрешение крейтовым заголовком, как в admin"
    )
)]

/// Уровень сжатия zstd для релизных патчей — тот же, что в клиентских
/// тестах `update.rs`: дельта на похожих бинарниках компактнее всего.
const COMPRESSION_LEVEL: i32 = 3;

/// Строит дельта-патч «patch-from»: сжимает `new` zstd (уровень 3)
/// со словарём `old` — байтами предыдущей версии.
///
/// Клиент разворачивает патч через `Decompressor::with_dictionary(&old)`
/// (`update.rs::apply_patch`): словарь распаковки обязан совпадать со
/// словарём сжатия, поэтому оба файла — `old` и `new` — берутся из
/// одного таргета.
///
/// # Panics
///
/// Паникует на отказе zstd: и словарь, и результат живут в памяти,
/// IO здесь нет — отказ означает баг библиотеки, а не входные данные.
#[must_use = "патч — байты релизного артефакта: запиши их в файл"]
#[expect(
    clippy::expect_used,
    reason = "сжатие идёт в вектор памяти, словарь — произвольный срез байтов: отказ zstd здесь означает баг библиотеки, а не данные"
)]
pub fn make_patch(old: &[u8], new: &[u8]) -> Vec<u8> {
    let mut compressor = zstd::bulk::Compressor::with_dictionary(COMPRESSION_LEVEL, old)
        .expect("словарь — произвольный срез байтов в памяти; zstd принимает любой");
    compressor
        .compress(new)
        .expect("сжатие в вектор памяти без IO; отказ zstd здесь — баг библиотеки")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn make_patch_roundtrip() {
        let old: Vec<u8> = (0..64 * 1024).map(|i| u8::try_from(i % 251).unwrap()).collect();
        let mut new = old.clone();
        new[..1024].fill(7);
        let patch = make_patch(&old, &new);
        let mut decompressor = zstd::bulk::Decompressor::with_dictionary(&old).unwrap();
        let restored = decompressor.decompress(&patch, new.len() + 65536).unwrap();
        assert_eq!(restored, new);
    }
}
