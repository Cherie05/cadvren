use crate::{audio, system, Options, Preset, Result};
use std::{
    fs::File,
    io::{BufReader, Read, Seek},
    path::Path,
    process::Command,
};

const FIT_WIDTH: usize = 480;
const FIT_HEIGHT: usize = 270;
const MAX_CROP_WIDTH: usize = 1920;
const MAX_CROP_HEIGHT: usize = 1080;

#[derive(Clone, Debug)]
pub struct MediaInfo {
    pub width: usize,
    pub height: usize,
    pub frames: Option<u64>,
    pub duration: Option<f64>,
    pub fps: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewFrame {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropRegion {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

fn round_even_clamp(val: usize, limit: usize) -> usize {
    if limit <= 1 {
        return limit;
    }
    let clamped = val.clamp(2.min(limit), limit);
    let even = clamped & !1;
    even.max(2.min(limit))
}

/// Compute a YUV420-aligned native crop region matching normalized `(pan_x, pan_y)` FOV.
pub fn compute_crop(src_w: usize, src_h: usize, zoom: f32, pan_x: f32, pan_y: f32) -> CropRegion {
    if src_w == 0 || src_h == 0 || !zoom.is_finite() || zoom <= 1.0 {
        return CropRegion {
            x: 0,
            y: 0,
            width: src_w,
            height: src_h,
        };
    }
    let zoom = zoom.clamp(1.0, 16.0);
    let px = if pan_x.is_finite() {
        pan_x.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let py = if pan_y.is_finite() {
        pan_y.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let frac = 1.0 / zoom;
    let width = round_even_clamp((src_w as f32 * frac).round() as usize, src_w);
    let height = round_even_clamp((src_h as f32 * frac).round() as usize, src_h);
    let max_x = src_w.saturating_sub(width);
    let max_y = src_h.saturating_sub(height);
    let x = (((max_x as f32 * px).round() as usize) & !1).min(max_x);
    let y = (((max_y as f32 * py).round() as usize) & !1).min(max_y);
    CropRegion {
        x,
        y,
        width,
        height,
    }
}

fn capped_dimensions(crop_w: usize, crop_h: usize) -> (usize, usize, bool) {
    if crop_w <= MAX_CROP_WIDTH && crop_h <= MAX_CROP_HEIGHT {
        return (crop_w, crop_h, false);
    }
    let sx = MAX_CROP_WIDTH as f64 / crop_w as f64;
    let sy = MAX_CROP_HEIGHT as f64 / crop_h as f64;
    let scale = sx.min(sy);
    let out_w = round_even_clamp((crop_w as f64 * scale).floor() as usize, MAX_CROP_WIDTH);
    let out_h = round_even_clamp((crop_h as f64 * scale).floor() as usize, MAX_CROP_HEIGHT);
    (out_w.max(2), out_h.max(2), true)
}

fn archive(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("cvr"))
}

pub fn media_info(path: &str) -> Result<MediaInfo> {
    if archive(path) {
        let mut reader = BufReader::new(File::open(path)?);
        let mut magic = [0; 8];
        reader.read_exact(&mut magic)?;
        if ![
            crate::MAGIC,
            crate::MAGIC_V3,
            crate::MAGIC_V2,
            crate::MAGIC_V1,
        ]
        .contains(&&magic)
        {
            return Err("unsupported CVR file".into());
        }
        let len = crate::read_u32(&mut reader)? as usize;
        if len == 0 || len > crate::MAX_HEADER {
            return Err("invalid CVR header".into());
        }
        let mut header = vec![0; len];
        reader.read_exact(&mut header)?;
        let video = crate::parse_header(std::str::from_utf8(&header)?)?;
        let v4 = &magic == crate::MAGIC;
        if v4 {
            let features = crate::read_u32(&mut reader)?;
            if features & !15 != 0 {
                return Err("unknown CVR features".into());
            }
        }
        let position = reader.stream_position()?;
        let frames = if v4 || &magic == crate::MAGIC_V3 {
            Some(crate::read_index(&mut reader, position, v4)?.frames)
        } else {
            None
        };
        let fps = video.fps_num as f64 / video.fps_den as f64;
        Ok(MediaInfo {
            width: video.width,
            height: video.height,
            frames,
            duration: frames.map(|n| n as f64 / fps),
            fps: Some(fps),
        })
    } else {
        let mut command = Command::new("ffprobe");
        command.args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,avg_frame_rate,r_frame_rate,nb_frames,duration:format=duration",
            "-of",
            "json",
            &crate::ffmpeg_path(path),
        ]);
        system::background_command(&mut command);
        let output = command.output()?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
        }
        let data: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        let stream = data["streams"]
            .as_array()
            .and_then(|s| s.first())
            .ok_or("no video stream")?;
        let rate = |key: &str| {
            stream[key]
                .as_str()
                .and_then(|s| s.split_once('/'))
                .and_then(|(n, d)| Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?))
                .filter(|n| n.is_finite() && *n > 0.0)
        };
        let fps = rate("avg_frame_rate").or_else(|| rate("r_frame_rate"));
        let frames = stream["nb_frames"].as_str().and_then(|s| s.parse().ok());
        let duration = stream["duration"]
            .as_str()
            .or_else(|| data["format"]["duration"].as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n >= 0.0);
        Ok(MediaInfo {
            width: stream["width"].as_u64().ok_or("missing video width")? as usize,
            height: stream["height"].as_u64().ok_or("missing video height")? as usize,
            frames,
            duration,
            fps,
        })
    }
}

/// Extract either a letterboxed `480x270` fit preview (`zoom <= 1.0`) or a native-resolution
/// pixel crop (`zoom > 1.0`) centered on normalized `(pan_x, pan_y)`.
pub fn preview_frame(
    path: &str,
    seconds: f64,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
) -> Result<PreviewFrame> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err("invalid preview position".into());
    }
    let info = media_info(path)?;
    let seconds = info.duration.map_or(seconds, |d| {
        seconds.min((d - 1.0 / info.fps.unwrap_or(30.0)).max(0.0))
    });
    let temp = if archive(path) {
        Some(audio::Temporary::with_suffix("y4m")?)
    } else {
        None
    };
    let (source, seek) = if let Some(temp) = &temp {
        let frame = (seconds * info.fps.ok_or("missing CVR frame rate")?).floor() as u64;
        crate::decode(
            path,
            temp.name()?,
            Options {
                cpu: 100.0,
                cut: crate::DEFAULT_CUT_THRESHOLD,
                threads: 1,
                control: None,
                start_frame: frame,
                preset: Preset::Eco,
                near_lossless: false,
                audio: false,
                limit: Some(1),
            },
            &mut |_| {},
        )?;
        (temp.name()?, 0.0)
    } else {
        (path, seconds)
    };
    let (out_w, out_h, filter) = if zoom.is_finite() && zoom > 1.0 {
        let crop = compute_crop(info.width, info.height, zoom, pan_x, pan_y);
        let (ow, oh, scaled) = capped_dimensions(crop.width, crop.height);
        let vf = if scaled {
            format!(
                "crop={}:{}:{}:{},scale={ow}:{oh}:flags=area",
                crop.width, crop.height, crop.x, crop.y
            )
        } else {
            format!("crop={}:{}:{}:{}", crop.width, crop.height, crop.x, crop.y)
        };
        (ow, oh, vf)
    } else {
        (
            FIT_WIDTH,
            FIT_HEIGHT,
            format!(
                "scale={FIT_WIDTH}:{FIT_HEIGHT}:force_original_aspect_ratio=decrease,pad={FIT_WIDTH}:{FIT_HEIGHT}:(ow-iw)/2:(oh-ih)/2"
            ),
        )
    };
    let mut command = Command::new("ffmpeg");
    command.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-threads",
        "1",
        "-ss",
        &format!("{seek:.9}"),
        "-i",
        &crate::ffmpeg_path(source),
        "-frames:v",
        "1",
        "-vf",
        &filter,
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "pipe:1",
    ]);
    system::background_command(&mut command);
    let output = command.output()?;
    let expected_len = out_w
        .checked_mul(out_h)
        .and_then(|v| v.checked_mul(3))
        .ok_or("preview size overflow")?;
    if !output.status.success() || output.stdout.len() != expected_len {
        return Err(format!(
            "preview extraction failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(PreviewFrame {
        width: out_w,
        height: out_h,
        rgb: output.stdout,
    })
}

pub fn preview_rgb(path: &str, seconds: f64) -> Result<Vec<u8>> {
    Ok(preview_frame(path, seconds, 1.0, 0.5, 0.5)?.rgb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_crop_clamps_and_matches_fov_between_1080p_and_4k() {
        let low = compute_crop(1920, 1080, 4.0, 0.5, 0.5);
        let high = compute_crop(3840, 2160, 4.0, 0.5, 0.5);
        assert_eq!((low.width, low.height), (480, 270));
        assert_eq!((high.width, high.height), (960, 540));
        assert_eq!(low.width * 2, high.width);
        assert_eq!(low.height * 2, high.height);
        assert_eq!(low.x % 2, 0);
        assert_eq!(low.y % 2, 0);
        assert_eq!(high.x % 2, 0);
        assert_eq!(high.y % 2, 0);

        // Corners clamp strictly inside frame bounds.
        let tl = compute_crop(1920, 1080, 2.0, -5.0, -1.0);
        assert_eq!((tl.x, tl.y, tl.width, tl.height), (0, 0, 960, 540));
        let br = compute_crop(1920, 1080, 2.0, 2.0, 9.0);
        assert_eq!((br.x, br.y, br.width, br.height), (960, 540, 960, 540));
    }

    #[test]
    fn compute_crop_handles_fit_mode_and_nonfinite_inputs() {
        assert_eq!(
            compute_crop(1280, 720, 1.0, 0.2, 0.8),
            CropRegion {
                x: 0,
                y: 0,
                width: 1280,
                height: 720
            }
        );
        assert_eq!(
            compute_crop(1280, 720, f32::NAN, 0.2, 0.8),
            CropRegion {
                x: 0,
                y: 0,
                width: 1280,
                height: 720
            }
        );
        let centered = compute_crop(1920, 1080, 4.0, f32::NAN, f32::INFINITY);
        assert_eq!(centered, compute_crop(1920, 1080, 4.0, 0.5, 0.5));
    }

    #[test]
    fn compute_crop_handles_small_dimensions_and_cap() {
        let tiny = compute_crop(4, 4, 4.0, 0.5, 0.5);
        assert!(tiny.width >= 2 && tiny.width <= 4);
        assert!(tiny.height >= 2 && tiny.height <= 4);
        assert!(tiny.x + tiny.width <= 4 && tiny.y + tiny.height <= 4);

        let (cw, ch, scaled) = capped_dimensions(2560, 1440);
        assert!(scaled);
        assert!(cw <= MAX_CROP_WIDTH && ch <= MAX_CROP_HEIGHT);
        assert_eq!((cw, ch), (1920, 1080));

        let (nw, nh, nscaled) = capped_dimensions(960, 540);
        assert!(!nscaled);
        assert_eq!((nw, nh), (960, 540));
    }
}
