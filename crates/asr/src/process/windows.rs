//! Владение процессом и переданным файлом ограничено временем задания.

use std::{
    fs::File,
    io,
    mem::size_of_val,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::Child,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{DUPLICATE_CLOSE_SOURCE, DuplicateHandle, GENERIC_READ, HANDLE},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, SetInformationJobObject,
        },
        Pipes::CreatePipe,
        Threading::GetCurrentProcess,
    },
};

pub(super) fn bind(child: &Child, memory_limit: Option<usize>) -> io::Result<OwnedHandle> {
    // SAFETY: анонимный job без наследования. Владение переходит OwnedHandle только при успехе.
    let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateJobObjectW передал свежий незакрытый дескриптор.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    if let Some(bytes) = memory_limit {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        limits.ProcessMemoryLimit = bytes;
    }
    let size = u32::try_from(size_of_val(&limits)).map_err(io::Error::other)?;
    // SAFETY: правильные класс и размер структуры, оба дескриптора остаются открыты.
    let bound = unsafe {
        SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            ptr::from_ref(&limits).cast(),
            size,
        ) != 0
            && AssignProcessToJobObject(raw, child.as_raw_handle()) != 0
    };
    if !bound {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

pub(super) fn pipe() -> io::Result<(File, File)> {
    let mut read = ptr::null_mut();
    let mut write = ptr::null_mut();
    // SAFETY: при успехе получаем два новых ненаследуемых дескриптора.
    // У каждого ровно один владелец. Дочернему процессу дублируем только чтение.
    unsafe {
        if CreatePipe(&raw mut read, &raw mut write, ptr::null(), 64 * 1024) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((File::from_raw_handle(read), File::from_raw_handle(write)))
    }
}

pub(super) struct Remote<'a> {
    child: &'a Child,
    handle: HANDLE,
}

impl<'a> Remote<'a> {
    pub(super) fn new(child: &'a Child, file: &File) -> io::Result<Self> {
        let mut handle = ptr::null_mut();
        // SAFETY: передаём в запущенный процесс только чтение. Дескриптор
        // не наследуется и существует до Drop даже при ошибке канала.
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                file.as_raw_handle(),
                child.as_raw_handle(),
                &raw mut handle,
                GENERIC_READ,
                0,
                0,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { child, handle })
    }

    pub(super) fn input(&self, pipe: bool) -> String {
        let kind = if pipe { "pipe" } else { "handle" };
        format!("{kind}:{}", self.handle as usize)
    }
}

impl Drop for Remote<'_> {
    fn drop(&mut self) {
        // SAFETY: закрываем только выданный нами удалённый дескриптор.
        // С DUPLICATE_CLOSE_SOURCE без назначения копия не создаётся.
        unsafe {
            DuplicateHandle(
                self.child.as_raw_handle(),
                self.handle,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                DUPLICATE_CLOSE_SOURCE,
            );
        }
    }
}
