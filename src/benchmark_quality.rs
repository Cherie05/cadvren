//! Quality verification is outside the timed performance interval. Reference
//! pixels are independently generated at 2x resolution, never derived from
//! Cadvren or Lanczos output. Interpolation cases sample original keyframe times.
use crate::{
    audio,
    benchmark::Synthetic,
    video_io::{VideoReader, VideoWriter},
    Options, Preset, Result, Video, VideoSource,
};
use std::{path::Path, process::Command};
pub struct Metrics {
    pub psnr: f64,
    pub ssim: f64,
    pub lanczos_psnr: f64,
    pub lanczos_ssim: f64,
    pub samples: usize,
}
fn ffmpeg(args: &[&str]) -> Result<()> {
    let mut command = Command::new("ffmpeg");
    command.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-y",
        "-threads",
        "2",
        "-filter_threads",
        "1",
        "-filter_complex_threads",
        "1",
    ]);
    command.args(args);
    crate::system::background_command(&mut command);
    let output = command.output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(())
}
struct Snapshots<'a> {
    source: &'a Synthetic,
    indices: &'a [usize],
    offset: usize,
    next: usize,
}
impl VideoSource for Snapshots<'_> {
    fn video(&self) -> &Video {
        self.source.descriptor()
    }
    fn frame(&mut self, out: &mut [u8]) -> Result<bool> {
        let Some(&time) = self.indices.get(self.next) else {
            return Ok(false);
        };
        self.source.sample_at(time + self.offset, out);
        self.next += 1;
        Ok(true)
    }
}
pub fn measure(
    w: usize,
    h: usize,
    frames: usize,
    offset: usize,
    case: &str,
    output: &Path,
) -> Result<Metrics> {
    let indices: Vec<usize> = if frames == 7200 {
        vec![
            0, 120, 300, 450, 540, 660, 780, 900, 1200, 1800, 2400, 3000, 4200, 5400, 6600, 7199,
        ]
    } else {
        (0..frames.min(8))
            .map(|i| {
                if frames <= 1 {
                    0
                } else {
                    i * (frames - 1) / (frames.min(8) - 1).max(1)
                }
            })
            .collect()
    };
    let source = Synthetic::new(w, h, frames)?;
    let mut high = source.descriptor().doubled()?;
    high.fps_num = 30;
    high.fps_den = 1;
    let reference = audio::Temporary::with_suffix("y4m")?;
    let low = audio::Temporary::with_suffix("y4m")?;
    let candidate = audio::Temporary::with_suffix("y4m")?;
    let lanczos = audio::Temporary::with_suffix("y4m")?;
    let slice = audio::Temporary::with_suffix("y4m")?;
    let mut ref_writer = VideoWriter::create(reference.name()?, None, 1, &high, Preset::Eco)?;
    let mut low_writer =
        VideoWriter::create(low.name()?, None, 1, source.descriptor(), Preset::Eco)?;
    let mut high_frame = vec![0; high.size()?];
    let mut low_frame = vec![0; source.descriptor().size()?];
    for &index in &indices {
        source.reference_at(index + offset, &mut high_frame);
        ref_writer.frame(&high_frame)?;
        source.sample_at(index + offset, &mut low_frame);
        low_writer.frame(&low_frame)?;
    }
    ref_writer.finish()?;
    low_writer.finish()?;
    let opts = Options {
        cpu: 100.0,
        cut: crate::DEFAULT_CUT_THRESHOLD,
        threads: 4,
        control: None,
        start_frame: 0,
        preset: Preset::Turbo,
        near_lossless: false,
        audio: false,
        limit: None,
    };
    if case.starts_with("compute") {
        let mut input = Snapshots {
            source: &source,
            indices: &indices,
            offset,
            next: 0,
        };
        crate::process_stream("upscale", &mut input, &opts, &mut |_| {}, |v| {
            crate::sink::Sink::file(candidate.name()?, None, &opts, v, false)
        })?;
    } else if case.starts_with("cvr") || case == "near30" {
        let mut writer = VideoWriter::create(candidate.name()?, None, 1, &high, Preset::Eco)?;
        for &index in &indices {
            let selected = index as u64 * if case.ends_with("60") { 2 } else { 1 };
            let mut opts = opts.clone();
            opts.start_frame = selected;
            opts.limit = Some(1);
            crate::decode(
                output.to_str().ok_or("non UTF-8 benchmark path")?,
                slice.name()?,
                opts,
                &mut |_| {},
            )?;
            let mut reader = VideoReader::open(slice.name()?, 1)?;
            if !reader.frame(&mut high_frame)? {
                return Err("missing archived quality frame".into());
            }
            writer.frame(&high_frame)?;
        }
        writer.finish()?;
    } else {
        let select = indices
            .iter()
            .map(|n| format!("eq(n,{})", n * if case.ends_with("60") { 2 } else { 1 }))
            .collect::<Vec<_>>()
            .join("+");
        ffmpeg(&[
            "-i",
            output.to_str().ok_or("non UTF-8 benchmark path")?,
            "-vf",
            &format!("select='{select}',setpts=N/(30*TB)"),
            "-r",
            "30",
            "-fps_mode",
            "cfr",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "yuv4mpegpipe",
            candidate.name()?,
        ])?;
    }
    // Verify extraction count before any metric can claim a successful sample.
    let mut check = VideoReader::open(candidate.name()?, 1)?;
    let mut count = 0;
    while check.frame(&mut high_frame)? {
        count += 1;
    }
    if count != indices.len() {
        return Err("quality extraction frame count mismatch".into());
    }
    ffmpeg(&[
        "-i",
        low.name()?,
        "-vf",
        "scale=iw*2:ih*2:flags=lanczos",
        "-pix_fmt",
        "yuv420p",
        "-f",
        "yuv4mpegpipe",
        lanczos.name()?,
    ])?;
    Ok(Metrics {
        psnr: crate::quality::metric(reference.name()?, candidate.name()?, "psnr", "average:")?,
        ssim: crate::quality::metric(reference.name()?, candidate.name()?, "ssim", "All:")?,
        lanczos_psnr: crate::quality::metric(
            reference.name()?,
            lanczos.name()?,
            "psnr",
            "average:",
        )?,
        lanczos_ssim: crate::quality::metric(reference.name()?, lanczos.name()?, "ssim", "All:")?,
        samples: indices.len(),
    })
}
