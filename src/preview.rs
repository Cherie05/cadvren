use crate::{audio, system, Options, Preset, Result};
use std::{
    fs::File,
    io::{BufReader, Read, Seek},
    path::Path,
    process::Command,
};
#[derive(Clone, Debug)]
pub struct MediaInfo {
    pub width: usize,
    pub height: usize,
    pub frames: Option<u64>,
    pub duration: Option<f64>,
    pub fps: Option<f64>,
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
pub fn preview_rgb(path: &str, seconds: f64) -> Result<Vec<u8>> {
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
        "scale=480:270:force_original_aspect_ratio=decrease,pad=480:270:(ow-iw)/2:(oh-ih)/2",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "pipe:1",
    ]);
    system::background_command(&mut command);
    let output = command.output()?;
    if !output.status.success() || output.stdout.len() != 480 * 270 * 3 {
        return Err(format!(
            "preview extraction failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(output.stdout)
}
