//! Measured, resumable benchmark matrix. Full mode always processes 7,200
//! generated source frames; calibration runs are explicitly labelled trials.
use crate::{
    archive, audio, process_stream,
    sink::Sink,
    system::{ResourceMonitor, Resources},
    Control, Options, Preset, Result, Video, VideoSource,
};
use serde_json::{json, Value};
use std::{
    fs::{File, OpenOptions},
    io::{BufWriter, Read, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
pub(crate) struct Synthetic {
    video: Video,
    base: Vec<u8>,
    next: usize,
    frames: usize,
    time_offset: usize,
}
impl Synthetic {
    pub(crate) fn new(w: usize, h: usize, frames: usize) -> Result<Self> {
        let video = Video {
            width: w,
            height: h,
            fps_num: 30,
            fps_den: 1,
            chroma: "420jpeg".into(),
        };
        let mut base = vec![128; video.size()?];
        for y in 0..h {
            for x in 0..w {
                base[y * w + x] = boxed_pixel(w, h, x, y, 0);
            }
        }
        Ok(Self {
            video,
            base,
            next: 0,
            frames,
            time_offset: if frames < 7200 { 270 } else { 0 },
        })
    }
}
fn world_pixel(w: usize, h: usize, qx: i32, qy: i32, t: usize) -> u8 {
    let base = if (qx + qy).rem_euclid(160 * 4) < 12 {
        235
    } else if qx.rem_euclid(96 * 4) < 8 || qy.rem_euclid(48 * 4) < 8 {
        180
    } else {
        40
    };
    match (t / 240) % 4 {
        1 if qx >= (w * 2) as i32 => {
            let x = qx + 4 * (t % 256) as i32;
            let y = qy + 4 * (t % 128) as i32;
            let checker = (x.div_euclid(32 * 4) + y.div_euclid(32 * 4)).rem_euclid(2);
            (16 + ((3 * x + 5 * y).div_euclid(4) + checker * 60).rem_euclid(220)) as u8
        }
        2 => {
            let size = (w / 8).max(4);
            let left = (t * 3) % w.saturating_sub(size).max(1);
            let top = h / 3;
            if qx >= (left * 4) as i32
                && qx < ((left + size) * 4) as i32
                && qy >= (top * 4) as i32
                && qy < ((top + size).min(h) * 4) as i32
            {
                if (qx + qy).div_euclid(4).rem_euclid(7) < 2 {
                    235
                } else {
                    180
                }
            } else {
                base
            }
        }
        3 => {
            if (t / 30).is_multiple_of(2) {
                16
            } else {
                235
            }
        }
        _ => base,
    }
}
fn boxed_pixel(w: usize, h: usize, x: usize, y: usize, t: usize) -> u8 {
    let qx = x as i32 * 4;
    let qy = y as i32 * 4;
    let sum = world_pixel(w, h, qx - 1, qy - 1, t) as u16
        + world_pixel(w, h, qx + 1, qy - 1, t) as u16
        + world_pixel(w, h, qx - 1, qy + 1, t) as u16
        + world_pixel(w, h, qx + 1, qy + 1, t) as u16;
    ((sum + 2) / 4) as u8
}
impl Synthetic {
    pub(crate) fn descriptor(&self) -> &Video {
        &self.video
    }
    pub(crate) fn sample_at(&self, t: usize, out: &mut [u8]) {
        out.copy_from_slice(&self.base);
        let (w, h) = (self.video.width, self.video.height);
        match (t / 240) % 4 {
            1 => {
                for y in 0..h {
                    for x in w / 2..w {
                        out[y * w + x] = boxed_pixel(w, h, x, y, t);
                    }
                }
            }
            2 => {
                let size = (w / 8).max(4);
                let left = (t * 3) % w.saturating_sub(size).max(1);
                let top = h / 3;
                for y in top..=(top + size).min(h - 1) {
                    for x in left..=(left + size).min(w - 1) {
                        out[y * w + x] = boxed_pixel(w, h, x, y, t);
                    }
                }
            }
            3 => out[..w * h].fill(if (t / 30).is_multiple_of(2) { 16 } else { 235 }),
            _ => {}
        }
    }
    pub(crate) fn reference_at(&self, t: usize, out: &mut [u8]) {
        let (w, h) = (self.video.width, self.video.height);
        out.fill(128);
        for y in 0..h * 2 {
            for x in 0..w * 2 {
                out[y * w * 2 + x] = world_pixel(w, h, x as i32 * 2 - 1, y as i32 * 2 - 1, t);
            }
        }
    }
}
impl VideoSource for Synthetic {
    fn video(&self) -> &Video {
        &self.video
    }
    fn frame(&mut self, out: &mut [u8]) -> Result<bool> {
        if self.next == self.frames {
            return Ok(false);
        }
        self.sample_at(self.next + self.time_offset, out);
        self.next += 1;
        Ok(true)
    }
}
struct BudgetFile {
    file: File,
    bytes: u64,
    limit: u64,
}
impl Write for BudgetFile {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if self.bytes.saturating_add(data.len() as u64) > self.limit {
            return Err(std::io::Error::other(
                "benchmark output exceeds configured disk budget",
            ));
        }
        let n = self.file.write(data)?;
        self.bytes += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}
#[derive(Default)]
struct Samples {
    cpu_seconds: f64,
    wall: f64,
    peak_rss_kib: u64,
    peak_engine_rss_kib: u64,
    count: u64,
}
fn observe(stop: Arc<AtomicBool>) -> std::thread::JoinHandle<Samples> {
    std::thread::spawn(move || {
        let mut monitor = ResourceMonitor::new();
        monitor.sample();
        let mut last = Instant::now();
        let mut result = Samples::default();
        loop {
            std::thread::park_timeout(Duration::from_millis(100));
            if let Some(Resources {
                combined_cpu,
                combined_rss_kib,
                engine_rss_kib,
                ..
            }) = monitor.sample()
            {
                let dt = last.elapsed().as_secs_f64();
                result.cpu_seconds += combined_cpu / 100.0 * dt;
                result.wall += dt;
                result.peak_rss_kib = result.peak_rss_kib.max(combined_rss_kib);
                result.peak_engine_rss_kib = result.peak_engine_rss_kib.max(engine_rss_kib);
                result.count += 1;
            }
            last = Instant::now();
            if stop.load(Ordering::Relaxed) {
                break;
            }
        }
        result
    })
}
fn binary_hash() -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut file = File::open(std::env::current_exe().ok()?).ok()?;
    let mut hash = Sha256::new();
    let mut bytes = [0u8; 65536];
    loop {
        let n = file.read(&mut bytes).ok()?;
        if n == 0 {
            break;
        }
        hash.update(&bytes[..n]);
    }
    Some(format!("{:x}", hash.finalize()))
}
#[derive(Clone)]
struct Config {
    frames: usize,
    w: usize,
    h: usize,
    full: bool,
    preset: String,
    case: String,
    log: PathBuf,
    resume: bool,
    storage: String,
    max_bytes: u64,
    quality: bool,
}
fn config(args: &[String]) -> Result<Config> {
    let mut c = Config {
        frames: 12,
        w: 1920,
        h: 1080,
        full: false,
        preset: "balanced".into(),
        case: "compute30".into(),
        log: "benchmark-results.jsonl".into(),
        resume: false,
        storage: "file".into(),
        max_bytes: 8 * 1024 * 1024 * 1024,
        quality: false,
    };
    let mut i = 0;
    while i < args.len() {
        let flag = &args[i];
        i += 1;
        match flag.as_str() {
            "--full" => {
                c.full = true;
                c.frames = 7200;
                c.quality = true;
                continue;
            }
            "--quality" => {
                c.quality = true;
                continue;
            }
            "--resume" => {
                c.resume = true;
                continue;
            }
            _ => {}
        }
        let value = args
            .get(i)
            .ok_or_else(|| format!("missing value for {flag}"))?;
        i += 1;
        match flag.as_str() {
            "--frames" => c.frames = value.parse()?,
            "--width" => c.w = value.parse()?,
            "--height" => c.h = value.parse()?,
            "--preset" => c.preset = value.clone(),
            "--case" => c.case = value.clone(),
            "--log" => c.log = value.into(),
            "--storage" => c.storage = value.clone(),
            "--max-output-mib" => {
                c.max_bytes = value
                    .parse::<u64>()?
                    .checked_mul(1024 * 1024)
                    .ok_or("output limit overflow")?
            }
            _ => return Err(format!("unknown benchmark option: {flag}").into()),
        }
    }
    if !(1..=7200).contains(&c.frames) || c.max_bytes == 0 {
        return Err("invalid benchmark frame count or output budget".into());
    }
    if c.full && (c.frames != 7200 || c.w != 1920 || c.h != 1080) {
        return Err("--full requires exactly 7200 frames at 1920x1080".into());
    }
    if !matches!(c.preset.as_str(), "eco" | "balanced" | "turbo" | "all")
        || !matches!(
            c.case.as_str(),
            "compute30" | "cvr30" | "near30" | "av130" | "compute60" | "cvr60" | "av160" | "all"
        )
        || !matches!(c.storage.as_str(), "file" | "stream")
    {
        return Err("invalid benchmark preset, case or storage".into());
    }
    if c.storage == "stream" && (c.case == "all" || c.case.starts_with("av1")) {
        return Err("AV1 benchmark requires file storage".into());
    }
    let v = Video {
        width: c.w,
        height: c.h,
        fps_num: 30,
        fps_den: 1,
        chroma: "420jpeg".into(),
    };
    v.doubled()?.size()?;
    Ok(c)
}
pub fn run(args: &[String]) -> Result<()> {
    let c = config(args)?;
    if let Some(parent) = c.log.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let old = if c.resume {
        std::fs::read_to_string(&c.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let hash = binary_hash();
    let mut log = OpenOptions::new().create(true).append(true).open(&c.log)?;
    let presets = if c.preset == "all" {
        vec!["eco", "balanced", "turbo"]
    } else {
        vec![c.preset.as_str()]
    };
    let cases = if c.case == "all" {
        vec![
            "compute30",
            "cvr30",
            "near30",
            "av130",
            "compute60",
            "cvr60",
            "av160",
        ]
    } else {
        vec![c.case.as_str()]
    };
    for preset in presets {
        for case in &cases {
            if c.resume
                && hash.is_some()
                && old.iter().any(|row| {
                    row["status"] == "pass"
                        && row["binary_sha256"] == json!(hash)
                        && row["frames"] == c.frames
                        && row["width"] == c.w
                        && row["height"] == c.h
                        && row["preset"] == preset
                        && row["case"] == *case
                        && row["storage"] == c.storage
                        && row["quality_enabled"] == c.quality
                })
            {
                eprintln!("Resume: skipping verified {preset}/{case}");
                continue;
            }
            let (preset_type, cpu) = match preset {
                "eco" => (Preset::Eco, 25.0),
                "balanced" => (Preset::Balanced, 50.0),
                _ => (Preset::Turbo, 100.0),
            };
            let opts = Options {
                cpu,
                cut: crate::DEFAULT_CUT_THRESHOLD,
                threads: 4,
                control: Some(Arc::new(Control::new(cpu))),
                start_frame: 0,
                preset: preset_type,
                near_lossless: *case == "near30",
                audio: false,
                limit: None,
            };
            let mut source = Synthetic::new(c.w, c.h, c.frames)?;
            let output = audio::Temporary::new()?;
            let file_path = output.name()?.to_string();
            let is_video = case.starts_with("av1");
            let is_archive = case.starts_with("cvr") || *case == "near30";
            let rate60 = case.ends_with("60");
            let stop = Arc::new(AtomicBool::new(false));
            let observer = observe(stop.clone());
            let start = Instant::now();
            let mut last = Instant::now();
            eprintln!(
                "{}: {preset}/{case}, {} source frames",
                if c.full {
                    "FULL 4-MINUTE RUN"
                } else {
                    "CALIBRATION ONLY"
                },
                c.frames
            );
            let result = process_stream(
                if rate60 { "enhance" } else { "upscale" },
                &mut source,
                &opts,
                &mut |p| {
                    if last.elapsed() >= Duration::from_secs(2) {
                        eprintln!("{preset}/{case}: {}/{} frames", p.frames, c.frames);
                        last = Instant::now();
                    }
                },
                |video| {
                    if is_archive {
                        let sink: Box<dyn Write> = if c.storage == "stream" {
                            Box::new(std::io::sink())
                        } else {
                            Box::new(BufWriter::new(BudgetFile {
                                file: OpenOptions::new()
                                    .write(true)
                                    .truncate(true)
                                    .open(&file_path)?,
                                bytes: 0,
                                limit: c.max_bytes,
                            }))
                        };
                        Ok(Sink::Archive(Box::new(archive::Writer::new(
                            sink, video, None, &opts,
                        )?)))
                    } else if is_video {
                        if c.storage == "stream" {
                            return Err("AV1 benchmark requires file storage".into());
                        }
                        // Explicit Matroska extension is needed by FFmpeg's muxer selection.
                        let target = output.path.with_extension("mkv");
                        Ok(Sink::Video(crate::video_io::VideoWriter::create(
                            target.to_str().ok_or("benchmark path is not UTF-8")?,
                            None,
                            opts.threads,
                            video,
                            opts.preset,
                        )?))
                    } else {
                        Ok(Sink::Discard { bytes: 0 })
                    }
                },
            );
            let elapsed = start.elapsed().as_secs_f64();
            stop.store(true, Ordering::Relaxed);
            observer.thread().unpark();
            let samples = observer.join().map_err(|_| "resource sampler panicked")?;
            let disk_path = if is_video {
                output.path.with_extension("mkv")
            } else {
                output.path.clone()
            };
            let stored = if c.storage == "file" && (is_archive || is_video) {
                std::fs::metadata(&disk_path).ok().map(|m| m.len())
            } else {
                None
            };
            let result = result.and_then(|report| {
                if report.input_frames != c.frames as u64
                    || report.output_frames != c.frames as u64 * if rate60 { 2 } else { 1 }
                {
                    return Err("benchmark did not process its requested frame count".into());
                }
                if is_archive && c.storage == "file" && stored != Some(report.output_bytes) {
                    return Err("archive file length does not match streamed byte count".into());
                }
                Ok(report)
            });
            let quality_start = Instant::now();
            let quality_result = if result.is_ok() && c.quality {
                crate::benchmark_quality::measure(
                    c.w,
                    c.h,
                    c.frames,
                    source.time_offset,
                    case,
                    &disk_path,
                )
                .map(Some)
            } else {
                Ok(None)
            };
            let (result, metrics) = match quality_result {
                Ok(metrics) => (result, metrics),
                Err(error) => (Err(error), None),
            };
            let quality_seconds = quality_start.elapsed().as_secs_f64();
            let row = match &result {
                Ok(report) => {
                    json!({"status":"pass","binary_sha256":hash,"full_four_minutes":c.full,"generator":"mixed-v2","source_time_offset_frames":source.time_offset,"frames":c.frames,"width":c.w,"height":c.h,"preset":preset,"case":case,"storage":c.storage,"wall_seconds":elapsed,"input_frames":report.input_frames,"output_frames":report.output_frames,"source_seconds":report.source_seconds,"compute_and_pacing_seconds":report.compute_seconds,"sink_wait_encode_io_seconds":report.sink_seconds,"input_fps":report.input_frames as f64/elapsed,"tile_skip_percent":100.0*report.skipped_tiles as f64/report.total_tiles.max(1) as f64,"output_stream_bytes":if is_video {Value::Null} else {json!(report.output_bytes)},"stored_file_bytes":stored,"combined_cpu_one_core_percent":100.0*samples.cpu_seconds/samples.wall.max(0.001),"peak_sampled_combined_rss_kib":samples.peak_rss_kib,"peak_sampled_engine_rss_kib":samples.peak_engine_rss_kib,"resource_samples":samples.count,"resource_sample_interval_ms":100,"quality_enabled":c.quality,"psnr_db":metrics.as_ref().map(|m|metric_value(m.psnr)),"ssim":metrics.as_ref().map(|m|m.ssim),"lanczos_psnr_db":metrics.as_ref().map(|m|metric_value(m.lanczos_psnr)),"lanczos_ssim":metrics.as_ref().map(|m|m.lanczos_ssim),"quality_sample_count":metrics.as_ref().map(|m|m.samples),"quality_seconds":quality_seconds,"quality_scope":"sampled keyframes vs analytic 2x reference; AV1 samples include coding loss","quality_status":if metrics.is_some() {"measured"} else {"not requested for calibration"}})
                }
                Err(e) => {
                    json!({"status":"fail","binary_sha256":hash,"full_four_minutes":c.full,"frames":c.frames,"width":c.w,"height":c.h,"preset":preset,"case":case,"storage":c.storage,"wall_seconds":elapsed,"error":e.to_string()})
                }
            };
            serde_json::to_writer(&mut log, &row)?;
            writeln!(&mut log)?;
            log.flush()?;
            println!("{row}");
            if is_video {
                let _ = std::fs::remove_file(&disk_path);
            }
            result?;
        }
    }
    Ok(())
}

fn metric_value(value: f64) -> Value {
    if value.is_finite() {
        json!(value)
    } else {
        json!("inf")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthetic_source_is_the_box_downsample_of_independent_reference() {
        let source = Synthetic::new(32, 24, 7200).unwrap();
        let mut low = vec![0; source.video.size().unwrap()];
        let mut high = vec![0; source.video.doubled().unwrap().size().unwrap()];
        for time in [0, 270, 510, 750, 7199] {
            source.sample_at(time, &mut low);
            source.reference_at(time, &mut high);
            for y in 0..24 {
                for x in 0..32 {
                    let p = 2 * y * 64 + 2 * x;
                    let sum = high[p] as u32
                        + high[p + 1] as u32
                        + high[p + 64] as u32
                        + high[p + 65] as u32;
                    assert_eq!(
                        (sum + 2) / 4,
                        low[y * 32 + x] as u32,
                        "source reference mismatch at {time}/{x}/{y}"
                    );
                }
            }
        }
    }
}
