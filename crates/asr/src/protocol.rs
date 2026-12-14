//! Общие типы управляющих сообщений. Строгая проверка частей результата живёт в core.

use std::io::{self, BufRead, Read, Write};

use serde::{Deserialize, Serialize};

pub const MAX_LINE: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Cpu,
    Cuda,
    Vulkan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Model {
    Base,
    Small,
    #[serde(rename = "large-v3-turbo")]
    LargeV3Turbo,
}

impl Model {
    pub const ALL: [Self; 3] = [Self::Base, Self::Small, Self::LargeV3Turbo];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Small => "small",
            Self::LargeV3Turbo => "large-v3-turbo",
        }
    }

    #[must_use]
    pub const fn weights_file(self) -> &'static str {
        match self {
            Self::Base => "ggml-base.bin",
            Self::Small => "ggml-small.bin",
            Self::LargeV3Turbo => "ggml-large-v3-turbo.bin",
        }
    }

    #[must_use]
    pub fn from_weights(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|model| model.weights_file() == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Ru,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    BadInput,
    ModelInvalid,
    UnsupportedDevice,
    OutOfMemory,
    Timeout,
    Cancelled,
    Internal,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Hello {
        protocol: u32,
        request_id: String,
        backend: Backend,
        model: Model,
        device: u16,
    },
    Recognize {
        protocol: u32,
        request_id: String,
        track_id: String,
        input: String,
        language: Language,
        model: Model,
        backend: Backend,
    },
    Cancel {
        protocol: u32,
        request_id: String,
    },
}

/// Читает ровно одно сообщение. EOF после обрыва JSON не завершает ответ.
///
/// # Errors
/// Ошибка канала, обрыв или превышение лимита.
pub fn read_line(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    let n = reader.take((MAX_LINE + 1) as u64).read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.pop() != Some(b'\n') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(buf))
}

/// # Errors
/// Сбой сериализации, записи или превышение лимита.
pub fn send(out: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(message)?;
    if bytes.len() > MAX_LINE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    bytes.push(b'\n');
    out.write_all(&bytes)?;
    out.flush()
}

#[test]
fn model_ids_match_the_wire_format_and_only_exact_weight_names_are_allowed() -> serde_json::Result<()> {
    for (model, name) in Model::ALL.into_iter().zip(["base", "small", "large-v3-turbo"]) {
        assert_eq!(model.name(), name);
        assert_eq!(serde_json::to_value(model)?, name);
        assert_eq!(serde_json::from_value::<Model>(name.into())?, model);
        assert_eq!(Model::from_weights(&format!("ggml-{name}.bin")), Some(model));
    }
    for invalid in [
        "ggml-large.bin",
        "../ggml-base.bin",
        "ggml-small.bin.exe",
        "ggml-BASE.bin",
    ] {
        assert_eq!(Model::from_weights(invalid), None);
    }
    assert!(serde_json::from_value::<Model>("largev3turbo".into()).is_err());
    Ok(())
}
