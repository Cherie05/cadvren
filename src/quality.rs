//! Reproducible area-downsample/reconstruction quality comparison using FFmpeg.
use crate::{Options, Preset, Result};
use std::path::{Path, PathBuf};
use std::process::Command;
struct Workspace(PathBuf);
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn ffmpeg(args: &[&str]) -> Result<String> {
    let mut command = Command::new("ffmpeg");
    command.args([
        "-hide_banner",
        "-nostdin",
        "-threads",
        "2",
        "-filter_threads",
        "1",
        "-filter_complex_threads",
        "1",
    ]);
    command.args(args);
    crate::system::background_command(&mut command);
    let out = command.output()?;
    let log = String::from_utf8_lossy(&out.stderr).into_owned();
    if !out.status.success() {
        return Err(log.into());
    }
    Ok(log)
}
pub(crate) fn metric(reference: &str, candidate: &str, filter: &str, key: &str) -> Result<f64> {
    let log = ffmpeg(&[
        "-i", reference, "-i", candidate, "-lavfi", filter, "-f", "null", "-",
    ])?;
    let value = log
        .rsplit_once(key)
        .ok_or("missing FFmpeg metric")?
        .1
        .split_whitespace()
        .next()
        .ok_or("empty metric")?;
    Ok(value.parse()?)
}
pub fn run(args: &[String]) -> Result<()> {
    let input = args
        .first()
        .ok_or("usage: cadvren quality INPUT [--frames 8]")?;
    if !Path::new(input).is_file() {
        return Err("quality input is not a regular file".into());
    }
    let frames = if args.len() == 1 {
        8usize
    } else if args.len() == 3 && args[1] == "--frames" {
        args[2].parse()?
    } else {
        return Err("usage: cadvren quality INPUT [--frames 8]".into());
    };
    if !(1..=60).contains(&frames) {
        return Err("quality comparison supports 1..60 frames".into());
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let pid = std::process::id();
    let mut workspace = None;
    for _ in 0..64 {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let seq = crate::audio::temp_id();
        let dir = std::env::temp_dir().join(format!("cadvren-quality-{pid}-{id}-{seq}"));
        match builder.create(&dir) {
            Ok(()) => {
                workspace = Some(Workspace(dir));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    let workspace = workspace.ok_or("could not allocate unique quality workspace")?;
    let files: Vec<_> = [
        "reference.y4m",
        "low.y4m",
        "cadvren.y4m",
        "lanczos.y4m",
        "bicubic.y4m",
    ]
    .iter()
    .map(|s| workspace.0.join(s).to_string_lossy().into_owned())
    .collect();
    let reference = &files[0];
    let low = &files[1];
    let safe_input = crate::ffmpeg_path(input);
    ffmpeg(&[
        "-i",
        &safe_input,
        "-an",
        "-frames:v",
        &frames.to_string(),
        "-vf",
        "scale=trunc(iw/4)*4:trunc(ih/4)*4",
        "-pix_fmt",
        "yuv420p",
        "-f",
        "yuv4mpegpipe",
        reference,
    ])?;
    ffmpeg(&[
        "-i",
        reference,
        "-vf",
        "scale=iw/2:ih/2:flags=area",
        "-pix_fmt",
        "yuv420p",
        "-f",
        "yuv4mpegpipe",
        low,
    ])?;
    crate::process(
        "upscale",
        low,
        &files[2],
        Options {
            cpu: 100.0,
            cut: crate::DEFAULT_CUT_THRESHOLD,
            threads: 4,
            control: None,
            start_frame: 0,
            preset: Preset::Turbo,
            near_lossless: false,
            audio: false,
            limit: None,
        },
        &mut |_| {},
    )?;
    for (name, path) in [("lanczos", &files[3]), ("bicubic", &files[4])] {
        ffmpeg(&[
            "-i",
            low,
            "-vf",
            &format!("scale=iw*2:ih*2:flags={name}"),
            "-pix_fmt",
            "yuv420p",
            "-f",
            "yuv4mpegpipe",
            path,
        ])?;
    }
    println!("Quality input={input}; frames={frames}; reference normalized to multiples of 4; area downsample by 2; all-plane metrics");
    for (name, path) in [
        ("cadvren", &files[2]),
        ("lanczos", &files[3]),
        ("bicubic", &files[4]),
    ] {
        let psnr = metric(reference, path, "psnr", "average:")?;
        let ssim = metric(reference, path, "ssim", "All:")?;
        println!("{name}: PSNR={psnr:.6} dB SSIM={ssim:.8}");
    }
    Ok(())
}
