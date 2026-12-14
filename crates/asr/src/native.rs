//! ABI фиксирован в native/bridge.cpp. Все функции вызываются последовательно.
//! Изменение ABI требует новой версии пакета целиком.

use std::{
    env,
    ffi::{CStr, CString, c_char, c_void},
    fs::File,
    io::Read,
    ptr,
    sync::atomic::{AtomicBool, Ordering},
};

use kiotalk_asr::protocol::{Backend, Code, Language, Model};
use libloading::os::windows::{
    LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library,
};
use sha2::{Digest, Sha256};
use windows_sys::Win32::System::LibraryLoader::SetDefaultDllDirectories;

use super::{Answer, Segment};

type Context = *mut c_void;
type Open =
    unsafe extern "C" fn(*mut u8, usize, *const c_char, *const c_char, i32, *mut u8, usize, *mut Context) -> i32;
type Notify = unsafe extern "C" fn(*mut c_void, i32) -> bool;
type Run = unsafe extern "C" fn(
    Context,
    *const f32,
    i32,
    *const c_char,
    i32,
    Notify,
    *mut c_void,
    *mut i32,
    *mut *const c_char,
) -> i32;
type ReadSegment = unsafe extern "C" fn(Context, i32, *mut i64, *mut i64) -> *const c_char;
type Free = unsafe extern "C" fn(Context);

pub struct Engine {
    _library: Library,
    ctx: Context,
    run: Run,
    segment: ReadSegment,
    free: Free,
    pub device: String,
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: один владелец контекста, библиотека выгрузится позже.
        unsafe { (self.free)(self.ctx) }
    }
}

fn check(rc: i32) -> Result<(), Code> {
    match rc {
        0 => Ok(()),
        1 => Err(Code::UnsupportedDevice),
        2 => Err(Code::ModelInvalid),
        3 => Err(Code::OutOfMemory),
        _ => Err(Code::Internal),
    }
}

fn load_model(dir: &std::path::Path, model: Model) -> Result<Vec<u8>, Code> {
    let (size, digest) = match model {
        Model::Base => (
            147_951_465,
            "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
        ),
        Model::Small => (
            487_601_967,
            "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
        ),
        Model::LargeV3Turbo => (
            1_624_555_275,
            "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69",
        ),
    };
    let path = dir
        .parent()
        .ok_or(Code::ModelInvalid)?
        .join("models")
        .join(model.weights_file());
    let info = path.symlink_metadata().map_err(|_| Code::ModelInvalid)?;
    if !info.is_file() || info.len() != size {
        return Err(Code::ModelInvalid);
    }
    let mut file = File::open(path).map_err(|_| Code::ModelInvalid)?;
    let size = usize::try_from(size).map_err(|_| Code::OutOfMemory)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(|_| Code::OutOfMemory)?;
    bytes.resize(size, 0);
    file.read_exact(&mut bytes).map_err(|_| Code::ModelInvalid)?;
    if file.read(&mut [0]).map_err(|_| Code::ModelInvalid)? != 0 {
        return Err(Code::ModelInvalid);
    }
    if format!("{:x}", Sha256::digest(&bytes)) != digest {
        return Err(Code::ModelInvalid);
    }
    Ok(bytes)
}

struct Control<'a> {
    cancel: &'a AtomicBool,
    progress: &'a (dyn Fn(u64) + Sync),
    duration: u64,
}

unsafe extern "C" fn notify(data: *mut c_void, percent: i32) -> bool {
    // SAFETY: ссылка живёт до возврата синхронного kt_run, доступ только для чтения.
    let control = unsafe { &*data.cast::<Control<'_>>() };
    if let Ok(percent @ 0..=100) = u64::try_from(percent) {
        (control.progress)(control.duration * percent / 100);
    }
    control.cancel.load(Ordering::Relaxed)
}

impl Engine {
    pub fn open(model: Model, backend: Backend, index: u16) -> Result<Self, Code> {
        let exe = env::current_exe().map_err(|_| Code::Internal)?;
        let dir = exe.parent().ok_or(Code::Internal)?;
        let path = CString::new(dir.to_str().ok_or(Code::Internal)?).map_err(|_| Code::Internal)?;
        // Индекс физического адаптера выбрал родитель до загрузки Vulkan.
        // В списке ggml выбранное устройство стало единственным.
        let index = if backend == Backend::Vulkan {
            if env::var("GGML_VK_VISIBLE_DEVICES").as_deref() != Ok(&index.to_string()) {
                return Err(Code::UnsupportedDevice);
            }
            0
        } else {
            index
        };
        let backend = match backend {
            Backend::Cpu => c"CPU",
            Backend::Cuda => c"CUDA",
            Backend::Vulkan => c"Vulkan",
        };
        let mut bytes = load_model(dir, model)?;
        let mut name = [0u8; 512];
        let mut ctx = ptr::null_mut();
        // SAFETY: фиксированные флаги ограничивают поиск DLL в дочернем процессе.
        if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) } == 0
        {
            return Err(Code::Internal);
        }
        // SAFETY: только штатная библиотека стенда рядом с исполняемым файлом.
        // Сигнатуры совпадают с bridge.cpp, указатели не переживают Library.
        let (library, open, run, segment, free) = unsafe {
            let lib = Library::load_with_flags(
                dir.join("kiotalk-engine.dll"),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
            .map_err(|_| Code::UnsupportedDevice)?;
            let open = *lib.get::<Open>(b"kt_open").map_err(|_| Code::Internal)?;
            let run = *lib.get::<Run>(b"kt_run").map_err(|_| Code::Internal)?;
            let segment = *lib.get::<ReadSegment>(b"kt_segment").map_err(|_| Code::Internal)?;
            let free = *lib.get::<Free>(b"kt_free").map_err(|_| Code::Internal)?;
            (lib, open, run, segment, free)
        };
        // SAFETY: все буферы действительны на время вызова, веса копируются в контекст.
        check(unsafe {
            open(
                bytes.as_mut_ptr(),
                bytes.len(),
                path.as_ptr(),
                backend.as_ptr(),
                index.into(),
                name.as_mut_ptr(),
                name.len(),
                &raw mut ctx,
            )
        })?;
        let device = CStr::from_bytes_until_nul(&name)
            .map_err(|_| Code::Internal)?
            .to_string_lossy()
            .trim()
            .to_owned();
        Ok(Self {
            _library: library,
            ctx,
            run,
            segment,
            free,
            device,
        })
    }

    pub fn recognize(
        &mut self,
        audio: &[f32],
        lang: Language,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Sync),
    ) -> Result<Answer, Code> {
        let duration = (audio.len() as u64).div_ceil(16);
        let control = Control {
            cancel,
            progress,
            duration,
        };
        let lang = match lang {
            Language::Ru => c"ru",
            Language::Auto => c"auto",
        };
        let threads =
            std::thread::available_parallelism().map_or(1, |n| i32::try_from(n.get()).unwrap_or(1).clamp(1, 4));
        let mut segments = 0;
        let mut language = ptr::null();
        let n = i32::try_from(audio.len()).map_err(|_| Code::BadInput)?;
        // SAFETY: нативная функция синхронна, живые срезы и callback действуют до возврата.
        let code = unsafe {
            (self.run)(
                self.ctx,
                audio.as_ptr(),
                n,
                lang.as_ptr(),
                threads,
                notify,
                ptr::from_ref(&control).cast_mut().cast(),
                &raw mut segments,
                &raw mut language,
            )
        };
        if cancel.load(Ordering::Relaxed) {
            return Err(Code::Cancelled);
        }
        check(code)?;
        if language.is_null() || segments < 0 {
            return Err(Code::Internal);
        }
        // SAFETY: whisper_lang_str возвращает статическую строку с завершающим нулём.
        let language = unsafe { CStr::from_ptr(language) }
            .to_str()
            .map_err(|_| Code::Internal)?
            .to_owned();
        let mut result = Vec::new();
        for i in 0..segments {
            let (mut t0, mut t1) = (0, 0);
            // SAFETY: индекс проверен по числу сегментов этого же контекста.
            let text = unsafe { (self.segment)(self.ctx, i, &raw mut t0, &raw mut t1) };
            if text.is_null() || t0 < 0 || t1 < t0 {
                return Err(Code::Internal);
            }
            // SAFETY: заимствование ограничено одной итерацией до изменения контекста.
            let text = unsafe { CStr::from_ptr(text) }
                .to_str()
                .map_err(|_| Code::Internal)?
                .trim();
            let ms = |n| {
                u64::try_from(n)
                    .map_err(|_| Code::Internal)
                    .map(|v| v.saturating_mul(10))
            };
            // Последнее окно Whisper дополнено нулями до границы блока.
            let start_ms = ms(t0)?;
            let end_ms = ms(t1)?.min(duration);
            if !text.is_empty() && start_ms < end_ms {
                result.push(Segment {
                    start_ms,
                    end_ms,
                    text: text.to_owned(),
                });
            }
        }
        Ok(Answer {
            language,
            segments: result,
        })
    }
}
