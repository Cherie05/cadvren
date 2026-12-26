//! Streaming Y4M and optional external FFmpeg process integration.
use crate::{bounded_line, parse_header, Preset, Result, Video};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::OnceLock;
use std::thread::JoinHandle;

const MAX_STDERR_TAIL: usize = 4096;

fn push_tail(tail: &mut Vec<u8>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    if bytes.len() >= MAX_STDERR_TAIL {
        tail.clear();
        tail.extend_from_slice(&bytes[bytes.len() - MAX_STDERR_TAIL..]);
        return;
    }
    let overflow = (tail.len() + bytes.len()).saturating_sub(MAX_STDERR_TAIL);
    if overflow > 0 {
        tail.drain(..overflow);
    }
    tail.extend_from_slice(bytes);
}
fn is_svt_info_line(line: &[u8]) -> bool {
    let trimmed = line
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map_or(&[][..], |idx| &line[idx..]);
    trimmed.starts_with(b"Svt[info]:")
}
fn filter_stderr_into(mut reader: impl Read) -> Vec<u8> {
    let mut tail = Vec::with_capacity(MAX_STDERR_TAIL);
    let mut line = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    line.push(b);
                    if b == b'\n' || line.len() >= MAX_STDERR_TAIL {
                        if !is_svt_info_line(&line) {
                            push_tail(&mut tail, &line);
                        }
                        line.clear();
                    }
                }
            }
        }
    }
    if !line.is_empty() && !is_svt_info_line(&line) {
        push_tail(&mut tail, &line);
    }
    tail
}

struct StderrTail(JoinHandle<Vec<u8>>);
impl StderrTail {
    fn spawn(stderr: Option<ChildStderr>) -> Option<Self> {
        let stderr = stderr?;
        Some(Self(std::thread::spawn(move || filter_stderr_into(stderr))))
    }
    fn finish(self) -> String {
        let bytes = self.0.join().unwrap_or_default();
        String::from_utf8_lossy(&bytes).trim().to_string()
    }
}

fn svt_lp_param() -> &'static str {
    static PARAM: OnceLock<&'static str> = OnceLock::new();
    PARAM.get_or_init(|| {
        // Probe actual SVT-AV1 behavior instead of exit code alone: SVT-AV1 v2.3.0 accepts
        // level_of_parallelism=1 with exit 0 while ignoring it and logging Level of Parallelism: 5.
        let mut command = Command::new("ffmpeg");
        crate::system::background_command(&mut command);
        let ok = command
            .args([
                "-hide_banner",
                "-f",
                "lavfi",
                "-i",
                "color=size=64x64:rate=1:duration=1",
                "-frames:v",
                "1",
                "-c:v",
                "libsvtav1",
                "-preset",
                "10",
                "-svtav1-params",
                "level_of_parallelism=1",
                "-f",
                "null",
                "-",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .ok()
            .is_some_and(|out| {
                out.status.success()
                    && String::from_utf8_lossy(&out.stderr).contains("Level of Parallelism: 1\n")
            });
        if ok {
            "level_of_parallelism"
        } else {
            "lp"
        }
    })
}

fn negative_audio_offset(audio: &str) -> Option<f64> {
    let mut command = Command::new("ffprobe");
    crate::system::background_command(&mut command);
    let out = command
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-read_intervals",
            "%+#1",
            "-show_entries",
            "packet=pts_time,dts_time",
            "-of",
            "csv=p=0",
            &crate::ffmpeg_path(audio),
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first = text.lines().next()?;
    let min_ts = first
        .split(',')
        .filter_map(|part| part.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .fold(f64::INFINITY, f64::min);
    (min_ts.is_finite() && min_ts < 0.0 && min_ts > -10.0).then_some(-min_ts)
}

pub fn encoder() -> &'static str {
    static ENCODER: OnceLock<&'static str> = OnceLock::new();
    ENCODER.get_or_init(|| {
        let mut command = Command::new("ffmpeg");
        command.args(["-hide_banner", "-encoders"]);
        crate::system::background_command(&mut command);
        let svt = command.output().ok().is_some_and(|out| {
            out.status.success()
                && String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .any(|line| line.split_whitespace().nth(1) == Some("libsvtav1"))
        });
        if svt {
            "libsvtav1"
        } else {
            eprintln!("SVT-AV1 unavailable: falling back to libaom-av1.");
            "libaom-av1"
        }
    })
}
fn is_y4m(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("y4m"))
}
struct ManagedChild {
    child: Option<Child>,
    stderr: Option<StderrTail>,
}
impl ManagedChild {
    fn new(mut child: Option<Child>) -> Self {
        let stderr = child
            .as_mut()
            .and_then(|c| StderrTail::spawn(c.stderr.take()));
        Self { child, stderr }
    }
    fn wait(&mut self) -> Result<()> {
        if let Some(mut child) = self.child.take() {
            let status = child.wait()?;
            let tail = self
                .stderr
                .take()
                .map(StderrTail::finish)
                .unwrap_or_default();
            if !status.success() {
                if tail.is_empty() {
                    return Err(format!("FFmpeg exited with {status}").into());
                }
                return Err(format!("FFmpeg exited with {status}: {tail}").into());
            }
        }
        Ok(())
    }
}
impl Drop for ManagedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(stderr) = self.stderr.take() {
            let _ = stderr.finish();
        }
    }
}
pub struct VideoReader {
    reader: BufReader<Box<dyn Read>>,
    child: ManagedChild,
    pub video: Video,
    marker: Vec<u8>,
}
impl VideoReader {
    pub fn open(path: &str, threads: usize) -> Result<Self> {
        let (source, child): (Box<dyn Read>, Option<Child>) = if is_y4m(path) {
            (Box::new(File::open(path)?), None)
        } else {
            let mut command = Command::new("ffmpeg");
            crate::system::background_command(&mut command);
            let mut child = command
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-nostdin",
                    "-threads",
                    &threads.to_string(),
                    "-i",
                    &crate::ffmpeg_path(path),
                    "-map",
                    "0:v:0",
                    "-an",
                    "-pix_fmt",
                    "yuv420p",
                    "-f",
                    "yuv4mpegpipe",
                    "pipe:1",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("cannot start FFmpeg to read {path}: {e}"))?;
            let stdout = child.stdout.take().ok_or("FFmpeg stdout unavailable")?;
            (Box::new(stdout), Some(child))
        };
        let mut managed = ManagedChild::new(child);
        let mut reader = BufReader::new(source);
        let header = match bounded_line(&mut reader)? {
            Some(header) => header,
            None => {
                managed.wait()?;
                return Err("empty video input".into());
            }
        };
        let video = parse_header(&header)?;
        Ok(Self {
            reader,
            child: managed,
            video,
            marker: Vec::with_capacity(crate::MAX_HEADER + 1),
        })
    }
    pub fn frame(&mut self, out: &mut [u8]) -> Result<bool> {
        self.marker.clear();
        let count = self
            .reader
            .by_ref()
            .take((crate::MAX_HEADER + 1) as u64)
            .read_until(b'\n', &mut self.marker)?;
        if count == 0 {
            self.child.wait()?;
            return Ok(false);
        }
        if count > crate::MAX_HEADER || self.marker.last() != Some(&b'\n') {
            return Err("invalid or oversized frame marker".into());
        }
        let marker = self
            .marker
            .strip_suffix(b"\n")
            .unwrap()
            .strip_suffix(b"\r")
            .unwrap_or(self.marker.strip_suffix(b"\n").unwrap());
        if marker != b"FRAME" && !marker.starts_with(b"FRAME ") {
            return Err("invalid Y4M frame marker".into());
        }
        self.reader.read_exact(out)?;
        Ok(true)
    }
}
pub struct VideoWriter {
    writer: Option<BufWriter<Box<dyn Write>>>,
    child: ManagedChild,
}
impl VideoWriter {
    pub fn create(
        path: &str,
        audio_source: Option<&str>,
        threads: usize,
        video: &Video,
        preset: Preset,
    ) -> Result<Self> {
        Self::create_at(path, audio_source, threads, video, preset, 0.0)
    }
    pub fn create_at(
        path: &str,
        audio_source: Option<&str>,
        threads: usize,
        video: &Video,
        preset: Preset,
        seek: f64,
    ) -> Result<Self> {
        Self::create_excerpt(path, audio_source, threads, video, preset, seek, None)
    }
    pub fn create_excerpt(
        path: &str,
        audio_source: Option<&str>,
        threads: usize,
        video: &Video,
        preset: Preset,
        seek: f64,
        duration: Option<f64>,
    ) -> Result<Self> {
        let (sink, child): (Box<dyn Write>, Option<Child>) = if is_y4m(path) {
            (Box::new(File::create(path)?), None)
        } else {
            let ext = Path::new(path)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !matches!(ext.as_str(), "mp4" | "mkv" | "webm") {
                return Err("output must end in .y4m, .mp4, .mkv, or .webm".into());
            }
            let mut command = Command::new("ffmpeg");
            crate::system::background_command(&mut command);
            command.args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-y",
                "-f",
                "yuv4mpegpipe",
                "-i",
                "pipe:0",
            ]);
            if let Some(audio) = audio_source.filter(|p| !is_y4m(p)) {
                if seek > 0.0 {
                    command.args(["-ss", &format!("{seek:.9}")]);
                } else if ext == "mkv" {
                    // Matroska rounds timestamps to 1 ms; shifting negative audio priming delay
                    // forward keeps video starting at 0.000 s and avoids 24 fps DTS collisions.
                    if let Some(offset) = negative_audio_offset(audio) {
                        command.args(["-itsoffset", &format!("{offset:.6}")]);
                    }
                }
                if let Some(duration) = duration {
                    command.args(["-t", &format!("{duration:.9}")]);
                }
                command.args([
                    "-i",
                    &crate::ffmpeg_path(audio),
                    "-map",
                    "0:v:0",
                    "-map",
                    "1:a?",
                    "-c:a",
                    "copy",
                ]);
            } else {
                command.args(["-map", "0:v:0"]);
            }
            let chosen = encoder();
            let is_4k = video.width >= 3840 || video.height >= 2160;
            let mut threads = preset.thread_cap(threads);
            if is_4k && matches!(preset, Preset::Eco) {
                threads = threads.min(2);
            } else if is_4k {
                threads = threads.min(4);
            }
            eprintln!("AV1 encoder: {chosen}; preset: {preset:?}; thread request: {threads}");
            command.args([
                "-c:v",
                chosen,
                "-crf",
                "35",
                "-b:v",
                "0",
                "-threads",
                &threads.to_string(),
                "-filter_threads",
                "1",
            ]);
            if chosen == "libsvtav1" {
                let speed = if is_4k {
                    // SVT-AV1 caps 4K Random Access at preset 10; setting 10 avoids clamping warnings.
                    "10"
                } else {
                    match preset {
                        Preset::Eco => "12",
                        Preset::Balanced => "10",
                        Preset::Turbo => "8",
                    }
                };
                let lp_param = svt_lp_param();
                command.args([
                    "-preset",
                    speed,
                    "-svtav1-params",
                    &format!(
                        "{lp_param}={threads}:pin=0:lookahead=8:hierarchical-levels=2:fast-decode=1"
                    ),
                ]);
            } else {
                command.args(["-cpu-used", "6"]);
            }
            command.arg(crate::ffmpeg_path(path));
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("cannot start FFmpeg to write {path}: {e}"))?;
            let stdin = child.stdin.take().ok_or("FFmpeg stdin unavailable")?;
            (Box::new(stdin), Some(child))
        };
        let mut writer = BufWriter::new(sink);
        writer.write_all(video.header().as_bytes())?;
        Ok(Self {
            writer: Some(writer),
            child: ManagedChild::new(child),
        })
    }
    pub fn frame(&mut self, frame: &[u8]) -> Result<()> {
        let write_res = {
            let w = self.writer.as_mut().ok_or("output already closed")?;
            w.write_all(b"FRAME\n").and_then(|()| w.write_all(frame))
        };
        if let Err(err) = write_res {
            self.writer.take();
            if err.kind() == std::io::ErrorKind::BrokenPipe {
                self.child.wait()?;
            }
            return Err(err.into());
        }
        Ok(())
    }
    pub fn finish(mut self) -> Result<()> {
        if let Some(mut w) = self.writer.take() {
            if let Err(err) = w.flush() {
                drop(w);
                if err.kind() == std::io::ErrorKind::BrokenPipe {
                    self.child.wait()?;
                }
                return Err(err.into());
            }
            drop(w);
        }
        self.child.wait()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn stderr_tail_filters_svt_info_and_keeps_errors() {
        let raw = concat!(
            "Svt[info]: -------------------------------------------\n",
            "Svt[info]: SVT [version]: SVT-AV1 Encoder Lib v2.3.0\n",
            "  Svt[info]: indented banner\n",
            "Svt[warn]: logical_processors will be deprecated\n",
            "[webm @ 0x1] Only VP8/VP9/AV1 video and Vorbis/Opus audio are supported\n",
            "Svt[info]: Level of Parallelism: 4\n",
            "Could not write header for output file\n",
        );
        let filtered = String::from_utf8(filter_stderr_into(Cursor::new(raw))).unwrap();
        assert!(!filtered.contains("Svt[info]:"));
        assert!(filtered.contains("Svt[warn]: logical_processors"));
        assert!(filtered.contains("Only VP8/VP9/AV1"));
        assert!(filtered.contains("Could not write header"));
    }

    #[test]
    fn stderr_tail_caps_at_4096_bytes_including_long_single_line() {
        let mut raw = vec![b'a'; 6000];
        raw.extend_from_slice(b"TAIL_MARKER");
        let filtered = filter_stderr_into(Cursor::new(raw));
        assert_eq!(filtered.len(), MAX_STDERR_TAIL);
        assert!(filtered.ends_with(b"TAIL_MARKER"));

        let mut many = String::new();
        for i in 0..300 {
            many.push_str(&format!("line {i:03} error detail\n"));
        }
        many.push_str("FINAL_LINE\n");
        let capped = filter_stderr_into(Cursor::new(many));
        assert!(capped.len() <= MAX_STDERR_TAIL);
        assert!(String::from_utf8(capped).unwrap().contains("FINAL_LINE"));
    }
}
