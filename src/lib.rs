#[cfg(test)]
mod allocation;
mod archive;
mod audio;
mod benchmark;
mod benchmark_quality;
mod preview;
pub use preview::{
    compute_crop, media_info, preview_frame, preview_rgb, CropRegion, MediaInfo, PreviewFrame,
};
mod codec;
mod flow;
mod quality;
mod scale;
mod simd;
mod sink;
pub mod system;
mod tiles;
mod video_io;

use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

const MAX_FRAME: usize = 256 * 1024 * 1024;
const MAX_HEADER: usize = 4096;
pub(crate) const DEFAULT_CUT_THRESHOLD: f64 = 0.15;
const MAGIC_V1: &[u8; 8] = b"CADVRN01";
const MAGIC_V2: &[u8; 8] = b"CADVRN02";
const MAGIC_V3: &[u8; 8] = b"CADVRN03";
const MAGIC: &[u8; 8] = b"CADVRN04";
const INDEX_V3: &[u8; 8] = b"CVRIDX03";
const INDEX_MAGIC: &[u8; 8] = b"CVRIDX04";
const END_V3: &[u8; 8] = b"CVREND03";
const END_MAGIC: &[u8; 8] = b"CVREND04";
const KEY_INTERVAL: u64 = 30;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Debug)]
struct Video {
    width: usize,
    height: usize,
    fps_num: u32,
    fps_den: u32,
    chroma: String,
}
impl Video {
    fn size(&self) -> Result<usize> {
        if self.width == 0
            || self.height == 0
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
        {
            return Err("width and height must be nonzero and even for YUV420".into());
        }
        let n = self
            .width
            .checked_mul(self.height)
            .and_then(|v| v.checked_mul(3))
            .map(|v| v / 2)
            .ok_or("frame size overflow")?;
        if n > MAX_FRAME {
            return Err("frame exceeds the 256 MiB safety limit".into());
        }
        Ok(n)
    }
    fn header(&self) -> String {
        format!(
            "YUV4MPEG2 W{} H{} F{}:{} Ip A0:0 C{}\n",
            self.width, self.height, self.fps_num, self.fps_den, self.chroma
        )
    }
    fn doubled(&self) -> Result<Self> {
        let v = Self {
            width: self.width.checked_mul(2).ok_or("width overflow")?,
            height: self.height.checked_mul(2).ok_or("height overflow")?,
            ..self.clone()
        };
        v.size()?;
        Ok(v)
    }
}
fn bounded_line<R: BufRead>(r: &mut R) -> Result<Option<String>> {
    let mut b = Vec::new();
    let n = r.take((MAX_HEADER + 1) as u64).read_until(b'\n', &mut b)?;
    if n == 0 {
        return Ok(None);
    }
    if n > MAX_HEADER || b.last() != Some(&b'\n') {
        return Err("invalid or oversized header/marker".into());
    }
    Ok(Some(String::from_utf8(b)?))
}
fn parse_header(line: &str) -> Result<Video> {
    let mut fields = line.split_whitespace();
    if fields.next() != Some("YUV4MPEG2") {
        return Err("expected a YUV4MPEG2 input".into());
    }
    let (mut width, mut height, mut fps, mut chroma) = (None, None, None, None);
    for f in fields {
        if let Some(v) = f.strip_prefix('W') {
            width = Some(v.parse()?);
        } else if let Some(v) = f.strip_prefix('H') {
            height = Some(v.parse()?);
        } else if let Some(v) = f.strip_prefix('F') {
            let (a, b) = v.split_once(':').ok_or("invalid frame rate")?;
            fps = Some((a.parse::<u32>()?, b.parse::<u32>()?));
        } else if let Some(v) = f.strip_prefix('C') {
            chroma = Some(v);
        } else if f.starts_with('I') && f != "Ip" && f != "I?" {
            return Err("interlaced video is not supported".into());
        }
    }
    if !matches!(
        chroma,
        None | Some("420") | Some("420jpeg") | Some("420mpeg2") | Some("420paldv")
    ) {
        return Err("only 8-bit YUV420 input is supported".into());
    }
    let (fps_num, fps_den) = fps.ok_or("missing frame rate")?;
    if fps_num == 0 || fps_den == 0 {
        return Err("frame rate must be nonzero".into());
    }
    let v = Video {
        width: width.ok_or("missing width")?,
        height: height.ok_or("missing height")?,
        fps_num,
        fps_den,
        chroma: chroma.unwrap_or("420jpeg").to_string(),
    };
    v.size()?;
    Ok(v)
}
const fn crc_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
            bit += 1;
        }
        tables[0][i] = crc;
        i += 1;
    }
    let mut t = 1;
    while t < 8 {
        let mut i = 0;
        while i < 256 {
            let c = tables[t - 1][i];
            tables[t][i] = (c >> 8) ^ tables[0][(c as u8) as usize];
            i += 1;
        }
        t += 1;
    }
    tables
}
const CRC_TABLES: [[u32; 256]; 8] = crc_tables();
fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    let (chunks, rem) = data.as_chunks::<8>();
    for c in chunks {
        let lo = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) ^ crc;
        let hi = u32::from_le_bytes([c[4], c[5], c[6], c[7]]);
        crc = CRC_TABLES[7][(lo as u8) as usize]
            ^ CRC_TABLES[6][((lo >> 8) as u8) as usize]
            ^ CRC_TABLES[5][((lo >> 16) as u8) as usize]
            ^ CRC_TABLES[4][((lo >> 24) as u8) as usize]
            ^ CRC_TABLES[3][(hi as u8) as usize]
            ^ CRC_TABLES[2][((hi >> 8) as u8) as usize]
            ^ CRC_TABLES[1][((hi >> 16) as u8) as usize]
            ^ CRC_TABLES[0][((hi >> 24) as u8) as usize];
    }
    for &b in rem {
        crc = (crc >> 8) ^ CRC_TABLES[0][((crc as u8) ^ b) as usize];
    }
    crc
}
fn crc32(data: &[u8]) -> u32 {
    !crc32_update(!0u32, data)
}
pub(crate) fn ffmpeg_path(path: &str) -> String {
    let p = Path::new(path);
    if p.is_absolute() {
        return path.to_string();
    }
    let has_colon_before_sep = path
        .split(['/', '\\'])
        .next()
        .is_some_and(|first| first.contains(':'));
    if path.starts_with('-') || has_colon_before_sep {
        format!("./{path}")
    } else {
        path.to_string()
    }
}
fn distinct(input: &str, output: &str) -> Result<()> {
    if input == output {
        return Err("input and output must be different files".into());
    }
    if let (Ok(a), Ok(b)) = (fs::canonicalize(input), fs::canonicalize(output)) {
        if a == b {
            return Err("input and output refer to the same file".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let (a, b) = (fs::metadata(a)?, fs::metadata(b)?);
            if a.dev() == b.dev() && a.ino() == b.ino() {
                return Err("input and output refer to the same file".into());
            }
        }
    }
    Ok(())
}
/// Thread-safe settings for changing pacing or cancelling a running job.
pub struct Control {
    cpu: AtomicU64,
    cancelled: AtomicBool,
    watch_signals: bool,
}
impl Control {
    pub fn new(cpu: f64) -> Self {
        Self::inner(cpu, false)
    }
    fn for_cli(cpu: f64) -> Self {
        Self::inner(cpu, true)
    }
    fn inner(cpu: f64, watch_signals: bool) -> Self {
        Self {
            cpu: AtomicU64::new(
                if cpu.is_finite() {
                    cpu.clamp(1.0, 100.0)
                } else {
                    50.0
                }
                .to_bits(),
            ),
            cancelled: AtomicBool::new(false),
            watch_signals,
        }
    }
    pub fn set_cpu(&self, cpu: f64) {
        if cpu.is_finite() {
            self.cpu
                .store(cpu.clamp(1.0, 100.0).to_bits(), Ordering::Relaxed);
        }
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
            || (self.watch_signals && crate::system::is_interrupted())
    }
}
#[cfg(test)]
struct Pacer {
    percent: f64,
    start: Instant,
    active: Duration,
    control: Option<Arc<Control>>,
}
#[cfg(test)]
impl Pacer {
    fn new(percent: f64, control: Option<Arc<Control>>) -> Self {
        Self {
            percent,
            start: Instant::now(),
            active: Duration::ZERO,
            control,
        }
    }
    fn tick(&mut self, work: Duration) -> Result<()> {
        if let Some(control) = &self.control {
            if control.is_cancelled() {
                return Err("job cancelled".into());
            }
            let percent = f64::from_bits(control.cpu.load(Ordering::Relaxed));
            if percent != self.percent {
                self.percent = percent;
                self.start = Instant::now();
                self.active = Duration::ZERO;
            }
        }
        self.active += work;
        if self.percent < 100.0 {
            let target = self.active.mul_f64(100.0 / self.percent);
            while let Some(wait) = target.checked_sub(self.start.elapsed()) {
                if wait.is_zero() {
                    break;
                }
                if let Some(control) = &self.control {
                    if control.is_cancelled() {
                        return Err("job cancelled".into());
                    }
                    if f64::from_bits(control.cpu.load(Ordering::Relaxed)) != self.percent {
                        break;
                    }
                }
                std::thread::sleep(wait.min(Duration::from_millis(50)));
            }
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug)]
pub enum Preset {
    Eco,
    Balanced,
    Turbo,
}
impl Preset {
    fn from_cpu(cpu: f64) -> Self {
        if cpu <= 25.0 {
            Self::Eco
        } else if cpu <= 50.0 {
            Self::Balanced
        } else {
            Self::Turbo
        }
    }
    pub fn thread_cap(self, requested: usize) -> usize {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        let available = if !matches!(self, Self::Turbo) && cpus >= 4 {
            cpus - 2
        } else {
            cpus
        };
        requested.min(available).max(1)
    }
}
#[derive(Clone)]
struct Options {
    cpu: f64,
    cut: f64,
    threads: usize,
    control: Option<Arc<Control>>,
    start_frame: u64,
    preset: Preset,
    near_lossless: bool,
    audio: bool,
    limit: Option<u64>,
}
fn parse_options(args: &[String]) -> Result<Options> {
    let mut preset = "balanced";
    let mut max_cpu = None;
    let mut cut = DEFAULT_CUT_THRESHOLD;
    let mut threads = 4usize;
    let mut start_frame = 0u64;
    let mut near_lossless = false;
    let mut audio = true;
    let mut limit = None;
    let mut i = 0;
    while i < args.len() {
        let flag = &args[i];
        i += 1;
        match flag.as_str() {
            "--near-lossless" => {
                near_lossless = true;
                continue;
            }
            "--no-audio" => {
                audio = false;
                continue;
            }
            "--audio" => {
                audio = true;
                continue;
            }
            _ => {}
        }
        let value = args
            .get(i)
            .ok_or_else(|| format!("missing value for {flag}"))?;
        i += 1;
        match flag.as_str() {
            "--preset" => preset = value,
            "--max-cpu" => max_cpu = Some(value.parse::<f64>()?),
            "--cut-threshold" => cut = value.parse::<f64>()?,
            "--threads" => threads = value.parse::<usize>()?,
            "--start-frame" => start_frame = value.parse::<u64>()?,
            "--frames" => {
                let n = value.parse::<u64>()?;
                if n == 0 {
                    return Err("--frames must be positive".into());
                }
                limit = Some(n);
            }
            _ => return Err(format!("unknown option: {flag}").into()),
        }
    }
    let default = match preset {
        "eco" => 25.0,
        "balanced" => 50.0,
        "turbo" => 100.0,
        _ => return Err("preset must be eco, balanced, or turbo".into()),
    };
    let cpu = max_cpu.unwrap_or(default);
    if !cpu.is_finite() || !(1.0..=100.0).contains(&cpu) {
        return Err("--max-cpu must be between 1 and 100".into());
    }
    if !cut.is_finite() || !(0.0..=1.0).contains(&cut) {
        return Err("--cut-threshold must be between 0 and 1".into());
    }
    if !(1..=64).contains(&threads) {
        return Err("--threads must be between 1 and 64".into());
    }
    Ok(Options {
        cpu,
        cut,
        threads,
        control: None,
        start_frame,
        near_lossless,
        audio,
        limit,
        preset: match preset {
            "eco" => Preset::Eco,
            "turbo" => Preset::Turbo,
            _ => Preset::Balanced,
        },
    })
}
trait VideoSource {
    fn video(&self) -> &Video;
    fn frame(&mut self, out: &mut [u8]) -> Result<bool>;
}
impl VideoSource for video_io::VideoReader {
    fn video(&self) -> &Video {
        &self.video
    }
    fn frame(&mut self, out: &mut [u8]) -> Result<bool> {
        self.frame(out)
    }
}
struct StreamReport {
    input_frames: u64,
    output_frames: u64,
    skipped_tiles: u64,
    total_tiles: u64,
    output_bytes: u64,
    source_seconds: f64,
    compute_seconds: f64,
    sink_seconds: f64,
}
fn process(
    command: &str,
    input: &str,
    output: &str,
    opts: Options,
    progress: &mut dyn FnMut(Progress),
) -> Result<()> {
    distinct(input, output)?;
    let output_existed = Path::new(output).exists();
    let result = (|| {
        let mut src = video_io::VideoReader::open(input, opts.preset.thread_cap(opts.threads))?;
        process_stream(command, &mut src, &opts, progress, |v| {
            sink::Sink::file(output, Some(input), &opts, v, command == "encode")
        })?;
        Ok(())
    })();
    if result.is_err() && !output_existed && opts.control.as_ref().is_some_and(|c| c.is_cancelled())
    {
        let _ = fs::remove_file(output);
    }
    result
}
fn process_stream(
    command: &str,
    src: &mut impl VideoSource,
    opts: &Options,
    progress: &mut dyn FnMut(Progress),
    create: impl FnOnce(&Video) -> Result<sink::Sink>,
) -> Result<StreamReport> {
    let input_video = src.video().clone();
    let scale = command == "upscale" || command == "enhance";
    let interpolate = command == "interpolate" || command == "enhance";
    let processing_video = if scale {
        input_video.doubled()?
    } else {
        input_video.clone()
    };
    if interpolate
        && (processing_video.width > i32::MAX as usize / 512
            || processing_video.height > i32::MAX as usize / 512)
    {
        return Err("interpolation dimensions exceed fixed-point coordinate bounds".into());
    }
    let mut output_video = processing_video.clone();
    if interpolate {
        output_video.fps_num = output_video
            .fps_num
            .checked_mul(2)
            .ok_or("frame rate overflow")?;
    }
    let mut w = create(&output_video)?;
    let mut raw = vec![0; input_video.size()?];
    let mut current = vec![0; processing_video.size()?];
    let mut previous = if interpolate || scale {
        vec![0; processing_video.size()?]
    } else {
        Vec::new()
    };
    let mut previous_raw = if scale || interpolate {
        vec![0; input_video.size()?]
    } else {
        Vec::new()
    };
    let mut middle = if interpolate {
        vec![0; processing_video.size()?]
    } else {
        Vec::new()
    };
    let mut flow = if interpolate {
        Some(flow::Flow::new(&input_video))
    } else {
        None
    };
    let mut n = 0u64;
    let mut cuts = 0u64;
    let mut skipped_tiles = 0u64;
    let mut total_tiles = 0u64;
    let start = Instant::now();
    let control = opts
        .control
        .clone()
        .unwrap_or_else(|| Arc::new(Control::new(opts.cpu)));
    let mut pool = tiles::TilePool::new(opts.preset.thread_cap(opts.threads), control.clone());
    let static_mask: Option<Vec<std::sync::atomic::AtomicU8>> = if scale {
        Some(
            (0..scale::tile_count(&input_video))
                .map(|_| std::sync::atomic::AtomicU8::new(0))
                .collect(),
        )
    } else {
        None
    };
    let (mut source_seconds, mut compute_seconds, mut sink_seconds) = (0.0, 0.0, 0.0);
    loop {
        if control.is_cancelled() {
            return Err("job cancelled".into());
        }
        let source_start = Instant::now();
        let available = src.frame(&mut raw)?;
        source_seconds += source_start.elapsed().as_secs_f64();
        if control.is_cancelled() {
            return Err("job cancelled".into());
        }
        if !available {
            break;
        }
        let mut compute_start = Instant::now();
        if scale {
            let cache = if n > 0 {
                Some((previous_raw.as_slice(), previous.as_slice()))
            } else {
                None
            };
            let (skipped, total) = scale::upscale_parallel_with_mask(
                &raw,
                &input_video,
                &mut current,
                cache,
                if n > 0 { static_mask.as_deref() } else { None },
                &mut pool,
            )?;
            skipped_tiles += skipped;
            total_tiles += total;
        } else {
            current.copy_from_slice(&raw);
        }
        if interpolate && n > 0 {
            let flow = flow.as_mut().expect("flow exists for interpolation");
            if flow.estimate(&previous_raw, &raw, opts.cut, &mut pool)? {
                cuts += 1;
                middle.copy_from_slice(&previous);
            } else {
                flow.render(
                    &previous,
                    &current,
                    &mut middle,
                    if scale { 2 } else { 1 },
                    &mut pool,
                )?;
            }
            compute_seconds += compute_start.elapsed().as_secs_f64();
            let write_start = Instant::now();
            w.frame(&middle, &mut pool, None)?;
            sink_seconds += write_start.elapsed().as_secs_f64();
            compute_start = Instant::now();
        }
        compute_seconds += compute_start.elapsed().as_secs_f64();
        let write_start = Instant::now();
        // Propagate the upscaler's static mask only when consecutive output frames are adjacent keyframes.
        let archive_mask = if scale && !interpolate && n > 0 {
            static_mask.as_deref()
        } else {
            None
        };
        w.frame(&current, &mut pool, archive_mask)?;
        sink_seconds += write_start.elapsed().as_secs_f64();
        let buffer_start = Instant::now();
        if interpolate || scale {
            std::mem::swap(&mut previous, &mut current);
        }
        if scale || interpolate {
            previous_raw.copy_from_slice(&raw);
        }
        compute_seconds += buffer_start.elapsed().as_secs_f64();
        n += 1;
        progress(Progress {
            frames: n,
            elapsed: start.elapsed(),
            cuts,
            skipped_tiles,
            total_tiles,
        });
    }
    let finish_start = Instant::now();
    if interpolate && n > 0 {
        w.frame(&previous, &mut pool, None)?;
    }
    let output_bytes = w.finish()?;
    sink_seconds += finish_start.elapsed().as_secs_f64();
    eprintln!(
        "Processed {n} input frames in {:.2}s; detected {cuts} scene cuts.",
        start.elapsed().as_secs_f64()
    );
    Ok(StreamReport {
        input_frames: n,
        output_frames: if interpolate { n * 2 } else { n },
        skipped_tiles,
        total_tiles,
        output_bytes,
        source_seconds,
        compute_seconds,
        sink_seconds,
    })
}
fn encode(
    input: &str,
    output: &str,
    opts: Options,
    progress: &mut dyn FnMut(Progress),
) -> Result<()> {
    process("encode", input, output, opts, progress)
}
fn read_u32(r: &mut impl Read) -> Result<u32> {
    let mut b = [0; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}
fn read_u64(r: &mut impl Read) -> Result<u64> {
    let mut b = [0; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}
struct ArchiveIndex {
    data_end: u64,
    frames: u64,
    entries: Vec<u64>,
    audio: Option<audio::Chunk>,
}
fn read_index(r: &mut BufReader<File>, first_frame: u64, v4: bool) -> Result<ArchiveIndex> {
    let file_len = r.seek(SeekFrom::End(0))?;
    let overhead = if v4 { 48u64 } else { 40 };
    if file_len < first_frame.saturating_add(overhead + 4) {
        return Err("truncated container index".into());
    }
    r.seek(SeekFrom::End(-16))?;
    let start = read_u64(r)?;
    let mut end = [0; 8];
    r.read_exact(&mut end)?;
    if &end != if v4 { END_MAGIC } else { END_V3 }
        || start < first_frame + 4
        || start > file_len - overhead
    {
        return Err("invalid container footer".into());
    }
    r.seek(SeekFrom::Start(start))?;
    let mut marker = [0; 8];
    r.read_exact(&mut marker)?;
    if &marker != if v4 { INDEX_MAGIC } else { INDEX_V3 } {
        return Err("invalid container index marker".into());
    }
    let frames = read_u64(r)?;
    let count = read_u64(r)?;
    if count != frames.div_ceil(KEY_INTERVAL)
        || count > 1_000_000
        || start
            .checked_add(overhead)
            .and_then(|x| x.checked_add(count.checked_mul(16)?))
            != Some(file_len)
    {
        return Err("invalid container index length".into());
    }
    let mut entries = Vec::with_capacity(count as usize);
    for i in 0..count {
        let number = read_u64(r)?;
        let offset = read_u64(r)?;
        if number != i * KEY_INTERVAL
            || offset < first_frame
            || offset >= start - 4
            || (i == 0 && offset != first_frame)
            || entries.last().is_some_and(|prev| *prev >= offset)
        {
            return Err("invalid container index entry".into());
        }
        entries.push(offset);
    }
    let (data_end, audio) = if v4 {
        let offset = read_u64(r)?;
        if offset < first_frame + 4 || entries.last().is_some_and(|&e| e >= offset - 4) {
            return Err("invalid audio/index boundary".into());
        }
        let info = audio::inspect(r, offset, start)?;
        (offset, Some(info))
    } else {
        (start, None)
    };
    Ok(ArchiveIndex {
        data_end,
        frames,
        entries,
        audio,
    })
}
fn decode(
    input: &str,
    output: &str,
    opts: Options,
    progress: &mut dyn FnMut(Progress),
) -> Result<()> {
    distinct(input, output)?;
    let output_existed = Path::new(output).exists();
    let result = decode_inner(input, output, opts.clone(), progress);
    if result.is_err() && !output_existed && opts.control.as_ref().is_some_and(|c| c.is_cancelled())
    {
        let _ = fs::remove_file(output);
    }
    result
}
fn decode_inner(
    input: &str,
    output: &str,
    opts: Options,
    progress: &mut dyn FnMut(Progress),
) -> Result<()> {
    let mut r = BufReader::new(File::open(input)?);
    let mut magic = [0; 8];
    r.read_exact(&mut magic)?;
    if &magic != MAGIC && &magic != MAGIC_V3 && &magic != MAGIC_V2 && &magic != MAGIC_V1 {
        return Err("not a supported Cadvren file".into());
    }
    let v1 = &magic == MAGIC_V1;
    let v4 = &magic == MAGIC;
    let indexed = v4 || &magic == MAGIC_V3;
    let len = read_u32(&mut r)? as usize;
    if len == 0 || len > MAX_HEADER {
        return Err("invalid container header length".into());
    }
    let mut header = vec![0; len];
    r.read_exact(&mut header)?;
    let video = parse_header(std::str::from_utf8(&header)?)?;
    let features = if v4 { read_u32(&mut r)? } else { 0 };
    if features & !15 != 0 {
        return Err("unknown CVR v4 features".into());
    }
    let first_frame = r.stream_position()?;
    let index = if indexed {
        Some(read_index(&mut r, first_frame, v4)?)
    } else {
        None
    };
    let keep_audio = opts.audio
        && !std::path::Path::new(output)
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("y4m"));
    let recovered_audio = if let Some(info) = index.as_ref().and_then(|idx| idx.audio) {
        if (features & 2 != 0) != (info.length > 0) {
            return Err("audio feature/chunk mismatch".into());
        }
        audio::recover(&mut r, info, keep_audio)?
    } else {
        None
    };
    let mut n = 0u64;
    if let Some(index) = &index {
        if opts.start_frame >= index.frames && opts.start_frame > 0 {
            return Err("start frame is past the end of the archive".into());
        }
        if index.frames > 0 {
            let key = opts.start_frame / KEY_INTERVAL;
            n = key * KEY_INTERVAL;
            r.seek(SeekFrom::Start(index.entries[key as usize]))?;
        } else {
            r.seek(SeekFrom::Start(first_frame))?;
        }
    } else {
        r.seek(SeekFrom::Start(first_frame))?;
    }
    let mut frame = vec![0; video.size()?];
    let mut prev = vec![0; frame.len()];
    let mut payload = Vec::new();
    let mut decoder = codec::Decoder::new(&video);
    let control = opts
        .control
        .clone()
        .unwrap_or_else(|| Arc::new(Control::new(opts.cpu)));
    let mut pool = tiles::TilePool::new(opts.preset.thread_cap(opts.threads), control.clone());
    let mut w = video_io::VideoWriter::create_excerpt(
        output,
        recovered_audio.as_ref().map(|a| a.name()).transpose()?,
        opts.threads,
        &video,
        opts.preset,
        opts.start_frame as f64 * video.fps_den as f64 / video.fps_num as f64,
        opts.limit.map(|n| {
            n.min(
                index
                    .as_ref()
                    .map_or(n, |idx| idx.frames.saturating_sub(opts.start_frame)),
            ) as f64
                * video.fps_den as f64
                / video.fps_num as f64
        }),
    )?;
    let mut written = 0u64;
    let start = Instant::now();
    let mut whole_sequence = true;
    loop {
        if control.is_cancelled() {
            return Err("job cancelled".into());
        }
        if opts.limit.is_some_and(|n| written >= n) {
            whole_sequence = false;
            break;
        }
        let size = read_u32(&mut r)? as usize;
        if size == 0 {
            break;
        }
        if size > frame.len() {
            return Err("invalid container frame size".into());
        }
        if index.as_ref().is_some_and(|idx| n >= idx.frames) {
            return Err("extra frame after indexed end".into());
        }
        let crc = read_u32(&mut r)?;
        let flags = if v1 {
            0
        } else {
            let mut b = [0];
            r.read_exact(&mut b)?;
            b[0]
        };
        let kind = if indexed {
            if flags & !3 != 0 || (flags & 2 != 0) != n.is_multiple_of(KEY_INTERVAL) {
                return Err("invalid keyframe flags".into());
            }
            if flags & 2 != 0 {
                prev.fill(0);
            }
            flags & 1
        } else {
            flags
        };
        match kind {
            0 if size == frame.len() => r.read_exact(&mut frame)?,
            1 if !v1 => {
                payload.resize(size, 0);
                r.read_exact(&mut payload)?;
                let (allow_zero, split) = if v4 && features & 8 != 0 {
                    (true, true)
                } else if v4 && features & 4 != 0 {
                    (true, false)
                } else {
                    (false, false)
                };
                decoder.decode(&payload, &prev, &mut frame, allow_zero, split, &mut pool)?;
            }
            _ => return Err("invalid container frame encoding".into()),
        }
        if crc32(&frame) != crc {
            return Err(format!("frame {n} checksum mismatch").into());
        }
        if n >= opts.start_frame {
            w.frame(&frame)?;
            written += 1;
        }
        std::mem::swap(&mut prev, &mut frame);
        n += 1;
        progress(Progress {
            frames: written,
            elapsed: start.elapsed(),
            cuts: 0,
            skipped_tiles: 0,
            total_tiles: 0,
        });
    }
    if whole_sequence {
        if let Some(index) = &index {
            if n != index.frames || r.stream_position()? != index.data_end {
                return Err("container frame count or index offset mismatch".into());
            }
        } else {
            let mut trailing = [0];
            if r.read(&mut trailing)? != 0 {
                return Err("unexpected data after container end marker".into());
            }
        }
    }
    if opts.start_frame > 0 && written == 0 {
        return Err("start frame is past the end of the archive".into());
    }
    w.finish()?;
    let mode = if v4 && features & 1 != 0 {
        "near-lossless"
    } else {
        "lossless"
    };
    eprintln!("Decoded {written} {mode} frames.");
    Ok(())
}
fn usage() {
    println!("Cadvren — offline CPU video processing\n\nUsage:\n  cadvren <upscale|interpolate|enhance|encode|decode> INPUT OUTPUT [options]\n  cadvren play INPUT\n  cadvren bench [--width N --height N --frames N]\n  cadvren quality INPUT [--frames 8]\n  cadvren verify-bench [--frames 12 --preset turbo --case compute30 --log PATH]\n  cadvren verify-bench --full --preset all --case all --resume\n\nCommands:\n  upscale      edge-directed 2× upscaling\n  interpolate  motion-compensated 2× frame rate\n  enhance      upscale and interpolate\n  encode       lossless .cvr archive\n  decode       decode .cvr archive\n  play         view a video with external ffplay\n  bench        run a synthetic in-memory benchmark\n\nOptions:\n  --preset eco|balanced|turbo   Duty-cycle pacing (default balanced)\n  --max-cpu 1..100             Engine duty-cycle target\n  --threads 1..64              Engine workers / derived FFmpeg cap (default 4)\n  --start-frame N              Decode starting at zero-based frame N\n  --near-lossless              Guarded delta ∈ {{8, 4, 2}} CVR v4 encoding (>49 dB)\n  --frames N                   Decode at most N frames (or benchmark calibration count)\n  --log PATH                   JSONL output path for verify-bench (default benchmark-results.jsonl)\n  --audio                      Preserve passthrough audio (default)\n  --no-audio                   Omit passthrough audio\n  --cut-threshold 0..1          Normalized luma difference (default 0.15)\n\nY4M works directly. MP4/MKV/WebM require FFmpeg; output is AV1. See README.md.");
}
fn bench(args: &[String]) -> Result<()> {
    let (mut width, mut height, mut frames) = (640usize, 360usize, 10usize);
    let (pairs, remainder) = args.as_chunks::<2>();
    for pair in pairs {
        let n = pair[1].parse::<usize>()?;
        match pair[0].as_str() {
            "--width" => width = n,
            "--height" => height = n,
            "--frames" => frames = n,
            _ => return Err(format!("unknown benchmark option: {}", pair[0]).into()),
        }
    }
    if !remainder.is_empty() || frames == 0 || frames > 10000 {
        return Err("invalid benchmark options or frame count".into());
    }
    let v = Video {
        width,
        height,
        fps_num: 30,
        fps_den: 1,
        chroma: "420jpeg".into(),
    };
    let n = v.size()?;
    let dst_size = v.doubled()?.size()?;
    let mut a = vec![128u8; n];
    let mut b = vec![128u8; n];
    for y in 0..height {
        for x in 0..width {
            a[y * width + x] = ((x * 3 + y * 5 + (x * y) % 251) % 256) as u8;
            b[y * width + x] = (((x + 2) * 3 + y * 5 + ((x + 2) * y) % 251) % 256) as u8;
        }
    }
    let mut up = vec![0; dst_size];
    let t = Instant::now();
    for _ in 0..frames {
        scale::upscale(&a, &v, &mut up);
        std::hint::black_box(&up);
    }
    let scale = t.elapsed().as_secs_f64();
    if width > i32::MAX as usize / 512 || height > i32::MAX as usize / 512 {
        return Err("benchmark dimensions exceed flow coordinate bounds".into());
    }
    let mut out = vec![0; n];
    let mut flow = flow::Flow::new(&v);
    let t = Instant::now();
    for _ in 0..frames {
        flow.midpoint(&a, &b, &mut out, 1.0);
        std::hint::black_box(&out);
    }
    let motion = t.elapsed().as_secs_f64();
    let t = Instant::now();
    let mut bytes = 0;
    for _ in 0..frames {
        bytes += codec::compress(&b, &a, &v).map_or(n, |c| c.len());
    }
    let compression = t.elapsed().as_secs_f64();
    println!("Synthetic {width}x{height}, {frames} frames\nUpscale: {:.2} fps\nMotion midpoint: {:.2} fps\nLossless encode: {:.2} fps, {:.1}% of raw frame bytes",frames as f64/scale,frames as f64/motion,frames as f64/compression,100.0*bytes as f64/(n*frames) as f64);
    Ok(())
}
/// A progress snapshot for the active streaming job.
#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub frames: u64,
    pub elapsed: Duration,
    pub cuts: u64,
    pub skipped_tiles: u64,
    pub total_tiles: u64,
}
/// Execute a video job using the same engine as the command-line interface.
pub fn execute(
    command: &str,
    input: &str,
    output: &str,
    cpu: f64,
    cut: f64,
    threads: usize,
) -> Result<()> {
    execute_with_progress(command, input, output, cpu, cut, threads, &mut |_| {})
}
pub fn execute_with_progress(
    command: &str,
    input: &str,
    output: &str,
    cpu: f64,
    cut: f64,
    threads: usize,
    progress: &mut dyn FnMut(Progress),
) -> Result<()> {
    execute_controlled(command, input, output, cpu, cut, threads, None, progress)
}
#[allow(clippy::too_many_arguments)]
pub fn execute_controlled(
    command: &str,
    input: &str,
    output: &str,
    cpu: f64,
    cut: f64,
    threads: usize,
    control: Option<Arc<Control>>,
    progress: &mut dyn FnMut(Progress),
) -> Result<()> {
    run_job(
        command,
        input,
        output,
        JobSettings {
            cpu,
            cut,
            threads,
            preset: Preset::from_cpu(cpu),
            ..Default::default()
        },
        control,
        progress,
    )
}
#[derive(Clone, Debug)]
pub struct JobSettings {
    pub cpu: f64,
    pub cut: f64,
    pub threads: usize,
    pub preset: Preset,
    pub near_lossless: bool,
    pub audio: bool,
    pub start_frame: u64,
    pub frames: Option<u64>,
}
impl Default for JobSettings {
    fn default() -> Self {
        Self {
            cpu: 50.0,
            cut: DEFAULT_CUT_THRESHOLD,
            threads: 4,
            preset: Preset::Balanced,
            near_lossless: false,
            audio: true,
            start_frame: 0,
            frames: None,
        }
    }
}
pub fn run_job(
    command: &str,
    input: &str,
    output: &str,
    settings: JobSettings,
    control: Option<Arc<Control>>,
    progress: &mut dyn FnMut(Progress),
) -> Result<()> {
    if !matches!(
        command,
        "upscale" | "interpolate" | "enhance" | "encode" | "decode"
    ) {
        return Err("invalid command".into());
    }
    if !settings.cpu.is_finite()
        || !(1.0..=100.0).contains(&settings.cpu)
        || !settings.cut.is_finite()
        || !(0.0..=1.0).contains(&settings.cut)
        || !(1..=64).contains(&settings.threads)
        || settings.frames == Some(0)
    {
        return Err("invalid job settings".into());
    }
    if command != "decode" && (settings.start_frame > 0 || settings.frames.is_some()) {
        return Err("frame selection requires decode".into());
    }
    if settings.near_lossless
        && command != "encode"
        && !Path::new(output)
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("cvr"))
    {
        return Err("near-lossless requires CVR output".into());
    }
    let opts = Options {
        cpu: settings.cpu,
        cut: settings.cut,
        threads: settings.threads,
        control,
        start_frame: settings.start_frame,
        preset: settings.preset,
        near_lossless: settings.near_lossless,
        audio: settings.audio,
        limit: settings.frames,
    };
    match command {
        "encode" => encode(input, output, opts, progress),
        "decode" => decode(input, output, opts, progress),
        _ => process(command, input, output, opts, progress),
    }
}
pub fn cli_run() -> Result<()> {
    let args: Vec<String> = env::args().collect();
    if args.len() == 1 || matches!(args[1].as_str(), "-h" | "--help" | "help") {
        usage();
        return Ok(());
    }
    if matches!(args[1].as_str(), "-V" | "--version") {
        println!("cadvren {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args[1] == "verify-bench" {
        return benchmark::run(&args[2..]);
    }
    if args[1] == "quality" {
        return quality::run(&args[2..]);
    }
    if args[1] == "bench" {
        return bench(&args[2..]);
    }
    if args[1] == "play" {
        if args.len() != 3 {
            return Err("usage: cadvren play INPUT".into());
        }
        if !Path::new(&args[2]).is_file() {
            return Err("input is not a regular file".into());
        }
        let status = std::process::Command::new("ffplay")
            .args(["-autoexit", &ffmpeg_path(&args[2])])
            .status()
            .map_err(|e| format!("could not start ffplay: {e}"))?;
        if !status.success() {
            return Err(format!("ffplay exited with {status}").into());
        }
        return Ok(());
    }
    if args.len() < 4 {
        return Err("expected a command, input, and output; see --help".into());
    }
    let command = args[1].as_str();
    if !matches!(
        command,
        "upscale" | "interpolate" | "enhance" | "encode" | "decode"
    ) {
        return Err(format!("unknown command: {command}").into());
    }
    if !Path::new(&args[2]).is_file() {
        return Err("input is not a regular file".into());
    }
    let mut opts = parse_options(&args[4..])?;
    if command != "encode"
        && opts.near_lossless
        && !Path::new(&args[3])
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("cvr"))
    {
        return Err("--near-lossless requires CVR output".into());
    }
    if command != "decode" && opts.limit.is_some() {
        return Err("--frames is only supported by decode".into());
    }
    if command != "decode" && opts.start_frame != 0 {
        return Err("--start-frame is only supported by decode".into());
    }
    system::install_signal_handlers();
    opts.control = Some(Arc::new(Control::for_cli(opts.cpu)));
    let mut last = Instant::now();
    let mut progress = |p: Progress| {
        if last.elapsed() >= Duration::from_secs(2) {
            eprintln!(
                "{} frames · {:.1} fps · {} scene cuts · {:.1}% tiles reused",
                p.frames,
                p.frames as f64 / p.elapsed.as_secs_f64().max(0.001),
                p.cuts,
                100.0 * p.skipped_tiles as f64 / p.total_tiles.max(1) as f64
            );
            last = Instant::now();
        }
    };
    match command {
        "decode" => decode(&args[2], &args[3], opts, &mut progress),
        "encode" => encode(&args[2], &args[3], opts, &mut progress),
        _ => process(command, &args[2], &args[3], opts, &mut progress),
    }
}

#[cfg(test)]
mod path_tests {
    use super::ffmpeg_path;
    #[test]
    fn guards_relative_ffmpeg_paths_with_leading_dash_or_protocol_colon() {
        assert_eq!(ffmpeg_path("input.mp4"), "input.mp4");
        assert_eq!(ffmpeg_path("-input.mp4"), "./-input.mp4");
        assert_eq!(ffmpeg_path("clip:1.mp4"), "./clip:1.mp4");
        assert_eq!(ffmpeg_path("dir/clip:1.mp4"), "dir/clip:1.mp4");
        #[cfg(unix)]
        assert_eq!(ffmpeg_path("/tmp/clip:1.mp4"), "/tmp/clip:1.mp4");
        assert_eq!(
            ffmpeg_path("http://example.com/a.mp4"),
            "./http://example.com/a.mp4"
        );
    }
    #[test]
    fn slice_by_8_crc32_matches_byte_by_byte() {
        for len in [0, 1, 7, 8, 9, 15, 16, 63, 64, 257, 4099] {
            let data: Vec<u8> = (0..len).map(|i| ((i * 131 + 17) % 256) as u8).collect();
            let mut ref_crc = !0u32;
            for &b in &data {
                ref_crc = (ref_crc >> 8) ^ super::CRC_TABLES[0][((ref_crc as u8) ^ b) as usize];
            }
            assert_eq!(super::crc32(&data), !ref_crc, "len={len}");
        }
    }
    #[test]
    fn control_clamps_bounds_and_pacer_tracks_updates_and_cancel() {
        use super::{Control, Pacer};
        use std::sync::Arc;
        use std::time::Duration;
        let low = Control::new(-5.0);
        assert_eq!(f64::from_bits(low.cpu.load(super::Ordering::Relaxed)), 1.0);
        let high = Control::new(200.0);
        assert_eq!(
            f64::from_bits(high.cpu.load(super::Ordering::Relaxed)),
            100.0
        );
        let inf = Control::new(f64::INFINITY);
        assert_eq!(f64::from_bits(inf.cpu.load(super::Ordering::Relaxed)), 50.0);
        inf.set_cpu(f64::NAN);
        assert_eq!(f64::from_bits(inf.cpu.load(super::Ordering::Relaxed)), 50.0);

        let control = Arc::new(Control::new(100.0));
        let mut pacer = Pacer::new(100.0, Some(control.clone()));
        pacer.tick(Duration::from_millis(1)).unwrap();
        assert_eq!(pacer.active, Duration::from_millis(1));
        control.set_cpu(50.0);
        pacer.tick(Duration::ZERO).unwrap();
        assert_eq!(pacer.percent, 50.0);
        assert_eq!(pacer.active, Duration::ZERO);
        control.cancel();
        assert!(pacer
            .tick(Duration::from_millis(1))
            .unwrap_err()
            .to_string()
            .contains("cancelled"));
    }
}
