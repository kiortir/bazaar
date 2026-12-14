//! Преобразование штатного PCM 48 кГц в FLAC 16 кГц без тегов.
//! В памяти только текущий блок и по 31 соседнему отсчёту.

use std::io::{self, Read, Seek, SeekFrom, Write};

use flacenc::{
    bitsink::ByteSink,
    component::{BitRepr, Stream},
    config::Encoder,
    encode_fixed_size_frame,
    error::Verify,
    source::{Context, Fill, FrameBuf},
};

const BLOCK: usize = 4096;
const RADIUS: usize = 31;
// Симметричный ФНЧ 7 кГц, окно Блэкмана, сумма равна 2^16.
// Целочисленные коэффициенты фиксируют округление на всех устройствах.
const FILTER: [i64; 63] = [
    0, 0, 3, 3, -5, -19, -25, 0, 51, 86, 46, -79, -202, -184, 43, 356, 470, 162, -464, -927, -683, 351, 1512, 1717,
    316, -2110, -3721, -2437, 2562, 9907, 16481, 19116, 16481, 9907, 2562, -2437, -3721, -2110, 316, 1717, 1512, 351,
    -683, -927, -464, 162, 470, 356, 43, -184, -202, -79, 46, 86, 51, 0, -25, -19, -5, 3, 3, 0, 0,
];

fn invalid<T>(_: T) -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn decimate(window: &[i16]) -> i32 {
    let sum: i64 = FILTER.iter().zip(window).map(|(&k, &s)| k * i64::from(s)).sum();
    let rounded = ((sum + 32768) >> 16).clamp(-32768, 32767);
    i32::try_from(rounded).unwrap_or_default()
}

fn write_bits(out: &mut impl Write, value: &impl BitRepr) -> io::Result<()> {
    let mut sink = ByteSink::new();
    value.write(&mut sink).map_err(invalid)?;
    out.write_all(sink.as_slice())
}

pub(super) fn flac(
    input: &mut impl Read,
    count: u64,
    output: &mut (impl Write + Seek),
    cancel: &std::sync::atomic::AtomicBool,
) -> io::Result<()> {
    let mut stream = Stream::new(16_000, 1, 16).map_err(invalid)?;
    let mut encoder = Encoder::default();
    encoder.block_size = BLOCK;
    let config = encoder.into_verified().map_err(invalid)?;
    let mut frame = FrameBuf::with_size(1, BLOCK).map_err(invalid)?;
    let mut context = Context::new(16, 1);
    // Маркер fLaC и единственный блок метаданных STREAMINFO. Вернёмся к нему в конце.
    output.write_all(&[0; 42])?;
    let mut samples = vec![0i16; BLOCK * 3 + 2 * RADIUS];
    let mut bytes = vec![0u8; 2 * samples.len()];
    let mut need = usize::try_from(count).map_err(invalid)?;
    let mut kept = RADIUS;
    let mut left = need.div_ceil(3);
    while left > 0 {
        super::check_cancel(cancel)?;
        let read = need.min(samples.len() - kept);
        input.read_exact(&mut bytes[..2 * read])?;
        for (dest, pair) in samples[kept..].iter_mut().zip(bytes[..2 * read].chunks_exact(2)) {
            *dest = i16::from_le_bytes([pair[0], pair[1]]);
        }
        samples[kept + read..].fill(0);
        need -= read;
        let n = left.min(BLOCK);
        let signal: Vec<_> = samples.windows(FILTER.len()).step_by(3).take(n).map(decimate).collect();
        frame.fill_interleaved(&signal).map_err(invalid)?;
        context.fill_interleaved(&signal).map_err(invalid)?;
        let index = context.current_frame_number().ok_or_else(|| invalid(()))?;
        let block = encode_fixed_size_frame(&config, &frame, index, stream.stream_info()).map_err(invalid)?;
        stream.stream_info_mut().update_frame_info(&block);
        write_bits(output, &block)?;
        samples.copy_within(BLOCK * 3.., 0);
        kept = 2 * RADIUS;
        left -= n;
    }
    if input.read(&mut [0])? != 0 {
        return Err(invalid(()));
    }
    stream
        .stream_info_mut()
        .set_block_sizes(BLOCK, BLOCK)
        .map_err(invalid)?;
    stream.stream_info_mut().set_md5_digest(&context.md5_digest());
    output.seek(SeekFrom::Start(0))?;
    write_bits(output, &stream)?;
    if output.stream_position()? != 42 {
        return Err(invalid(()));
    }
    output.rewind()
}
