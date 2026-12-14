//! Изолированный процесс распознавания речи.
mod audio;
#[cfg(windows)]
mod native;
mod speech;
#[cfg(test)]
mod tests;
#[cfg(not(windows))]
mod native {
    use super::{Answer, AtomicBool, Backend, Code, Language, Model};
    pub struct Engine {
        pub device: String,
    }
    impl Engine {
        pub fn open(_: Model, _: Backend, _: u16) -> Result<Self, Code> {
            Err(Code::UnsupportedDevice)
        }
        pub fn recognize(
            &mut self,
            _: &[f32],
            _: Language,
            _: &AtomicBool,
            _: &(dyn Fn(u64) + Sync),
        ) -> Result<Answer, Code> {
            Err(Code::UnsupportedDevice)
        }
    }
}

use std::{
    io,
    process::ExitCode,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

use kiotalk_asr::protocol::{Backend, Code, Command, Language, Model, read_line, send};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Serialize)]
struct Segment {
    start_ms: u64,
    end_ms: u64,
    text: String,
}

struct Answer {
    language: String,
    segments: Vec<Segment>,
}

fn reply(message: &Value) -> io::Result<()> {
    send(&mut io::stdout().lock(), message)
}

fn fail(id: &str, code: Code) -> io::Result<()> {
    reply(&json!({"protocol":1,"type":"error","request_id":id,"code":code}))
}

fn valid(id: &str) -> bool {
    !id.trim().is_empty() && id.chars().count() <= 256 && !id.chars().any(char::is_control)
}

fn finish(out: &mut impl io::Write, id: &str, track: &str, answer: &Answer) -> io::Result<()> {
    // Даже при экранировании каждого символа шестью байтами укладываемся в 1 МиБ.
    const PER_PART: usize = 16;
    if answer.segments.iter().any(|s| s.text.chars().count() > 8192) {
        return send(
            out,
            &json!({"type":"error","protocol":1,"request_id":id,"code":"internal"}),
        );
    }
    let mut parts = 0;
    let mut final_segments = answer.segments.as_slice();
    if final_segments.len() > PER_PART {
        for (part, batch) in final_segments.chunks(PER_PART).enumerate() {
            send(
                out,
                &json!({"type":"segments","protocol":1,"request_id":id,
                "track_id":track,"part":part,"segments":batch}),
            )?;
            parts += 1;
        }
        final_segments = &[];
    }
    send(
        out,
        &json!({"type":"result","protocol":1,"request_id":id,"track_id":track,
        "language":answer.language,"parts":parts,"segments":final_segments}),
    )
}

struct Task {
    id: String,
    track: String,
    input: String,
    language: Language,
    cancel: Arc<AtomicBool>,
}

type Active = Mutex<Option<(String, Arc<AtomicBool>)>>;

fn read_command(reader: &mut impl io::BufRead) -> io::Result<Option<Command>> {
    read_line(reader)?
        .map(|line| serde_json::from_slice(&line).map_err(io::Error::from))
        .transpose()
}

fn receive(tx: &mpsc::SyncSender<Task>, active: &Active, model: Model, backend: Backend) -> io::Result<()> {
    let mut reader = io::stdin().lock();
    while let Some(command) = read_command(&mut reader)? {
        let mut running = active.lock().map_err(|_| io::ErrorKind::BrokenPipe)?;
        match command {
            Command::Cancel {
                protocol: 1,
                request_id,
            } => {
                if let Some((_, flag)) = running.as_ref().filter(|(id, _)| id == &request_id) {
                    flag.store(true, Ordering::Relaxed);
                }
            }
            Command::Recognize {
                protocol: 1,
                request_id,
                track_id,
                input,
                language,
                model: m,
                backend: b,
            } if valid(&request_id) && valid(&track_id) && m == model && b == backend && running.is_none() => {
                let cancel = Arc::new(AtomicBool::new(false));
                *running = Some((request_id.clone(), cancel.clone()));
                tx.send(Task {
                    id: request_id,
                    track: track_id,
                    input,
                    language,
                    cancel,
                })
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
            }
            Command::Recognize { request_id, .. }
            | Command::Hello { request_id, .. }
            | Command::Cancel { request_id, .. } => {
                if !valid(&request_id) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                fail(&request_id, Code::BadInput)?;
            }
        }
    }
    Ok(())
}

fn recognize(engine: &mut native::Engine, task: &Task) -> Result<Answer, Code> {
    let audio = audio::decode(audio::open(&task.input)?, &task.cancel)?;
    let progress = |ms: u64| {
        if reply(&json!({"type":"progress","protocol":1,"request_id":task.id,
            "track_id":task.track,"processed_ms":ms}))
        .is_err()
        {
            task.cancel.store(true, Ordering::Relaxed);
        }
    };
    progress(0);
    speech::recognize(&audio, task.language, &task.cancel, &progress, |part, report| {
        engine.recognize(part, task.language, &task.cancel, report)
    })
}

fn serve() -> io::Result<()> {
    let Some(Command::Hello {
        protocol,
        request_id,
        model,
        backend,
        device,
    }) = read_command(&mut io::stdin().lock())?
    else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    if protocol != 1 || !valid(&request_id) {
        return fail(&request_id, Code::BadInput);
    }
    let mut engine = match native::Engine::open(model, backend, device) {
        Ok(engine) => engine,
        Err(code) => return fail(&request_id, code),
    };
    reply(
        &json!({"protocol":1,"type":"hello","request_id":request_id,"engine":"whisper.cpp",
        "build":"b5907","backend":backend,"device":engine.device,"device_index":device,"model":model,
        "capabilities":["flac_s16_mono_16000","cancel","segments","flac_pipe"]}),
    )?;
    let (tx, rx) = mpsc::sync_channel(1);
    let active = Arc::new(Mutex::new(None));
    let receiver = active.clone();
    let reader = std::thread::spawn(move || receive(&tx, &receiver, model, backend));
    for task in rx {
        let answer = recognize(&mut engine, &task);
        let mut running = active.lock().map_err(|_| io::ErrorKind::BrokenPipe)?;
        *running = None;
        if task.cancel.load(Ordering::Relaxed) {
            fail(&task.id, Code::Cancelled)?;
        } else {
            match answer {
                Ok(result) => finish(&mut io::stdout().lock(), &task.id, &task.track, &result)?,
                Err(code) => fail(&task.id, code)?,
            }
        }
    }
    reader.join().map_err(|_| io::ErrorKind::BrokenPipe)?
}

fn main() -> ExitCode {
    std::panic::set_hook(Box::new(|_| {}));
    if serve().is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
