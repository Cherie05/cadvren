//! Streaming Y4M and optional external FFmpeg process integration.
use crate::{bounded_line, parse_header, Preset, Result, Video};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::OnceLock;
use std::thread::JoinHandle;

const MAX_STDERR_TAIL: usize = 4096;

struct StderrTail(JoinHandle<Vec<u8>>);
impl StderrTail {
    fn spawn(stderr: Option<ChildStderr>) -> Option<Self> {
        let mut stderr = stderr?;
        Some(Self(std::thread::spawn(move || {
            let mut tail = Vec::with_capacity(MAX_STDERR_TAIL);
            let mut buf = [0u8; 1024];
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        if chunk.len() >= MAX_STDERR_TAIL {
                            tail.clear();
                            tail.extend_from_slice(&chunk[chunk.len() - MAX_STDERR_TAIL..]);
                        } else {
                            let overflow =
                                (tail.len() + chunk.len()).saturating_sub(MAX_STDERR_TAIL);
                            if overflow > 0 {
                                tail.drain(..overflow);
                            }
                            tail.extend_from_slice(chunk);
                        }
                    }
                }
            }
            tail
        })))
    }
    fn finish(self) -> String {
        let bytes = self.0.join().unwrap_or_default();
        String::from_utf8_lossy(&bytes).trim().to_string()
    }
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
                command.args([
                    "-preset",
                    speed,
                    "-svtav1-params",
                    &format!("lp={threads}:pin=0:lookahead=8:hierarchical-levels=2:fast-decode=1"),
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
        let w = self.writer.as_mut().ok_or("output already closed")?;
        w.write_all(b"FRAME\n")?;
        w.write_all(frame)?;
        Ok(())
    }
    pub fn finish(mut self) -> Result<()> {
        if let Some(mut w) = self.writer.take() {
            w.flush()?;
            drop(w);
        }
        self.child.wait()
    }
}
