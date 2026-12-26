use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "cadvren-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }
    fn run(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_cadvren"))
            .args(args)
            .output()
            .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn sample(frames: &[&[u8]]) -> Vec<u8> {
    let mut data = b"YUV4MPEG2 W2 H2 F24:1 Ip A0:0 C420jpeg\n".to_vec();
    for f in frames {
        data.extend_from_slice(b"FRAME\n");
        data.extend_from_slice(f);
    }
    data
}
#[test]
fn lossless_round_trip_and_corruption_detection() {
    let f = Fixture::new();
    let input = f.path("in.y4m");
    let packed = f.path("out.cvr");
    let output = f.path("out.y4m");
    let data = sample(&[&[1, 2, 3, 4, 5, 6], &[10, 20, 30, 40, 50, 60]]);
    fs::write(&input, &data).unwrap();
    assert!(f
        .run(&["encode", &input, &packed, "--preset", "turbo"])
        .status
        .success());
    assert!(f
        .run(&["decode", &packed, &output, "--preset", "turbo"])
        .status
        .success());
    assert_eq!(fs::read(&output).unwrap(), data);
    let mut damaged = fs::read(&packed).unwrap();
    let header_len = u32::from_le_bytes(damaged[8..12].try_into().unwrap()) as usize;
    let first_payload = 12 + header_len + 9 + if &damaged[..8] == b"CADVRN04" { 4 } else { 0 };
    damaged[first_payload] ^= 1;
    fs::write(&packed, damaged).unwrap();
    let result = f.run(&["decode", &packed, &output, "--preset", "turbo"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("checksum"));
}
#[test]
fn upscale_box_means_preserve_source_planes() {
    let f = Fixture::new();
    let input = f.path("in.y4m");
    let output = f.path("out.y4m");
    fs::write(&input, sample(&[&[1, 2, 3, 4, 5, 6]])).unwrap();
    assert!(f
        .run(&["upscale", &input, &output, "--preset", "turbo"])
        .status
        .success());
    let out = fs::read(&output).unwrap();
    let mut expected = b"YUV4MPEG2 W4 H4 F24:1 Ip A0:0 C420jpeg\nFRAME\n".to_vec();
    expected.extend_from_slice(&[
        1, 1, 2, 2, 1, 1, 2, 2, 3, 3, 4, 4, 3, 3, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6,
    ]);
    assert_eq!(out, expected);
}
#[test]
fn interpolation_blends_and_avoids_blend_at_scene_cut() {
    let f = Fixture::new();
    let input = f.path("in.y4m");
    let output = f.path("out.y4m");
    fs::write(
        &input,
        sample(&[
            &[0, 0, 0, 0, 10, 20],
            &[20, 20, 20, 20, 30, 40],
            &[255, 255, 255, 255, 100, 100],
        ]),
    )
    .unwrap();
    assert!(f
        .run(&["interpolate", &input, &output, "--preset", "turbo"])
        .status
        .success());
    let mut expected = b"YUV4MPEG2 W2 H2 F48:1 Ip A0:0 C420jpeg\n".to_vec();
    for frame in [
        &[0, 0, 0, 0, 10, 20][..],
        &[10, 10, 10, 10, 20, 30],
        &[20, 20, 20, 20, 30, 40],
        &[20, 20, 20, 20, 30, 40],
        &[255, 255, 255, 255, 100, 100],
        &[255, 255, 255, 255, 100, 100],
    ] {
        expected.extend_from_slice(b"FRAME\n");
        expected.extend_from_slice(frame);
    }
    assert_eq!(fs::read(&output).unwrap(), expected);
}
#[test]
fn rejects_invalid_input_and_same_file() {
    let f = Fixture::new();
    let input = f.path("in.y4m");
    let output = f.path("out.y4m");
    fs::write(&input, sample(&[&[1, 2, 3, 4, 5, 6]])).unwrap();
    assert!(!f.run(&["upscale", &input, &input]).status.success());
    assert!(!f
        .run(&["upscale", &input, &output, "--max-cpu", "NaN"])
        .status
        .success());
    fs::write(&input, b"YUV4MPEG2 W3 H2 F24:1 Ip C420jpeg\n").unwrap();
    assert!(!f.run(&["upscale", &input, &output]).status.success());
    fs::write(&input, b"YUV4MPEG2 W2 H2 F24:1 Ip C420p10\n").unwrap();
    assert!(!f.run(&["upscale", &input, &output]).status.success());
    fs::write(&input, b"YUV4MPEG2 W2 H2 F24:1 Ip C420jpeg\nFRAME\n\x01").unwrap();
    assert!(!f
        .run(&["encode", &input, &output, "--preset", "turbo"])
        .status
        .success());
}

#[test]
fn compressed_temporal_frames_round_trip_across_partial_tiles() {
    let f = Fixture::new();
    let input = f.path("large.y4m");
    let packed = f.path("large.cvr");
    let decoded = f.path("decoded.y4m");
    let mut data = b"YUV4MPEG2 W130 H70 F30:1 Ip A0:0 C420mpeg2\n".to_vec();
    let len = 130 * 70 * 3 / 2;
    let mut frame = vec![0; len];
    let mut state = 42u32;
    for pixel in &mut frame {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        *pixel = (state >> 24) as u8;
    }
    for frame_index in 0..4 {
        if frame_index == 2 {
            for i in (0..len).step_by(127) {
                frame[i] ^= 73;
            }
        }
        data.extend_from_slice(b"FRAME\n");
        data.extend_from_slice(&frame);
    }
    fs::write(&input, &data).unwrap();
    assert!(f
        .run(&["encode", &input, &packed, "--preset", "turbo"])
        .status
        .success());
    assert!(fs::metadata(&packed).unwrap().len() < data.len() as u64 / 2);
    assert!(f
        .run(&["decode", &packed, &decoded, "--preset", "turbo"])
        .status
        .success());
    assert_eq!(fs::read(decoded).unwrap(), data);
    let mut truncated = fs::read(&packed).unwrap();
    truncated.truncate(truncated.len() - 3);
    fs::write(&packed, truncated).unwrap();
    assert!(!f
        .run(&["decode", &packed, &f.path("bad.y4m"), "--preset", "turbo"])
        .status
        .success());
}

#[test]
fn v1_container_is_still_supported() {
    let f = Fixture::new();
    let input = f.path("legacy.cvr");
    let output = f.path("legacy.y4m");
    let frame = [1u8, 2, 3, 4, 5, 6];
    let header = b"YUV4MPEG2 W2 H2 F24:1 Ip A0:0 C420jpeg\n";
    let mut bytes = b"CADVRN01".to_vec();
    bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
    bytes.extend_from_slice(header);
    bytes.extend_from_slice(&6u32.to_le_bytes());
    bytes.extend_from_slice(&0x81f67724u32.to_le_bytes());
    bytes.extend_from_slice(&frame);
    bytes.extend_from_slice(&0u32.to_le_bytes());
    fs::write(&input, bytes).unwrap();
    assert!(f
        .run(&["decode", &input, &output, "--preset", "turbo"])
        .status
        .success());
    assert_eq!(fs::read(output).unwrap(), sample(&[&frame]));
}

#[test]
fn running_job_can_be_cancelled() {
    use std::sync::Arc;
    let f = Fixture::new();
    let input = f.path("in.y4m");
    let output = f.path("out.y4m");
    fs::write(
        &input,
        sample(&[
            &[1, 2, 3, 4, 5, 6],
            &[2, 3, 4, 5, 6, 7],
            &[3, 4, 5, 6, 7, 8],
        ]),
    )
    .unwrap();
    let control = Arc::new(cadvren::Control::new(100.0));
    let result = cadvren::execute_controlled(
        "upscale",
        &input,
        &output,
        100.0,
        0.15,
        1,
        Some(control.clone()),
        &mut |_| control.cancel(),
    );
    assert!(result.unwrap_err().to_string().contains("cancelled"));
}

#[test]
fn ffmpeg_video_and_audio_round_trip_when_available() {
    let ffmpeg = matches!(Command::new("ffmpeg").args(["-hide_banner", "-encoders"]).output(),
        Ok(out) if out.status.success() && String::from_utf8_lossy(&out.stdout).contains("libaom-av1"));
    if !ffmpeg || Command::new("ffprobe").arg("-version").output().is_err() {
        return;
    }
    let f = Fixture::new();
    let input = f.path("source.mp4");
    let output = f.path("enhanced.mkv");
    let generated = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=48x32:rate=10:duration=0.3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=0.3",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
            "-shortest",
            &input,
        ])
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let enhanced = f.run(&[
        "enhance",
        &input,
        &output,
        "--preset",
        "turbo",
        "--threads",
        "1",
    ]);
    assert!(
        enhanced.status.success(),
        "{}",
        String::from_utf8_lossy(&enhanced.stderr)
    );
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_name,width,height,nb_read_frames:stream_tags=ENCODER",
            "-count_frames",
            "-of",
            "compact",
            &output,
        ])
        .output()
        .unwrap();
    assert!(probe.status.success());
    let metadata = String::from_utf8_lossy(&probe.stdout);
    assert!(metadata.contains("nb_read_frames=6"), "{metadata}");
    if String::from_utf8_lossy(
        &Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .output()
            .unwrap()
            .stdout,
    )
    .contains("libsvtav1")
    {
        assert!(String::from_utf8_lossy(&enhanced.stderr).contains("AV1 encoder: libsvtav1"));
        assert!(metadata.to_lowercase().contains("libsvtav1"), "{metadata}");
    }
    assert!(
        metadata.contains("codec_name=av1")
            && metadata.contains("width=96")
            && metadata.contains("height=64")
            && metadata.contains("codec_name=aac"),
        "{metadata}"
    );
}

#[test]
fn indexed_archive_seeks_across_keyframes() {
    let f = Fixture::new();
    let input = f.path("in.y4m");
    let archive = f.path("archive.cvr");
    let mut data = b"YUV4MPEG2 W2 H2 F24:1 Ip A0:0 C420jpeg\n".to_vec();
    let frames: Vec<[u8; 6]> = (0u8..67)
        .map(|i| [i, i.wrapping_mul(3), i, 255 - i, 128, 128])
        .collect();
    for frame in &frames {
        data.extend_from_slice(b"FRAME\n");
        data.extend_from_slice(frame);
    }
    fs::write(&input, &data).unwrap();
    assert!(f
        .run(&["encode", &input, &archive, "--preset", "turbo"])
        .status
        .success());
    for start in [1usize, 29, 30, 31, 60, 66] {
        let output = f.path(&format!("from{start}.y4m"));
        let result = f.run(&[
            "decode",
            &archive,
            &output,
            "--preset",
            "turbo",
            "--start-frame",
            &start.to_string(),
        ]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let refs: Vec<&[u8]> = frames[start..].iter().map(|x| x.as_slice()).collect();
        assert_eq!(fs::read(output).unwrap(), sample(&refs));
    }
    assert!(!f
        .run(&[
            "decode",
            &archive,
            &f.path("past.y4m"),
            "--start-frame",
            "67"
        ])
        .status
        .success());
}

#[test]
fn v2_container_is_still_supported() {
    let f = Fixture::new();
    let input = f.path("v2.cvr");
    let output = f.path("v2.y4m");
    let frame = [1u8, 2, 3, 4, 5, 6];
    let header = b"YUV4MPEG2 W2 H2 F24:1 Ip A0:0 C420jpeg\n";
    let mut bytes = b"CADVRN02".to_vec();
    bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
    bytes.extend_from_slice(header);
    bytes.extend_from_slice(&6u32.to_le_bytes());
    bytes.extend_from_slice(&0x81f67724u32.to_le_bytes());
    bytes.push(0);
    bytes.extend_from_slice(&frame);
    bytes.extend_from_slice(&0u32.to_le_bytes());
    fs::write(&input, bytes).unwrap();
    assert!(f
        .run(&["decode", &input, &output, "--preset", "turbo"])
        .status
        .success());
    assert_eq!(fs::read(output).unwrap(), sample(&[&frame]));
}

#[test]
fn frame_bytes_are_identical_with_one_and_four_workers() {
    let f = Fixture::new();
    let input = f.path("workers.y4m");
    let mut bytes = b"YUV4MPEG2 W130 H96 F30:1 Ip A0:0 C420jpeg\n".to_vec();
    for frame in 0..4 {
        bytes.extend_from_slice(b"FRAME\n");
        for i in 0..130 * 96 * 3 / 2 {
            bytes.push(((i * 17 + frame * 31) % 256) as u8);
        }
    }
    fs::write(&input, bytes).unwrap();
    for command in ["upscale", "interpolate", "enhance"] {
        let one = f.path(&format!("{command}-1.y4m"));
        let four = f.path(&format!("{command}-4.y4m"));
        for (threads, out) in [("1", &one), ("4", &four)] {
            let result = f.run(&[
                command,
                &input,
                out,
                "--threads",
                threads,
                "--preset",
                "turbo",
            ]);
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        assert_eq!(
            fs::read(one).unwrap(),
            fs::read(four).unwrap(),
            "{command} worker determinism"
        );
    }
}

#[test]
fn v3_indexed_container_is_still_supported() {
    let f = Fixture::new();
    let input = f.path("v3.cvr");
    let output = f.path("v3.y4m");
    let frame = [1u8, 2, 3, 4, 5, 6];
    let header = b"YUV4MPEG2 W2 H2 F24:1 Ip A0:0 C420jpeg\n";
    let mut bytes = b"CADVRN03".to_vec();
    bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
    bytes.extend_from_slice(header);
    let offset = bytes.len() as u64;
    bytes.extend_from_slice(&6u32.to_le_bytes());
    bytes.extend_from_slice(&0x81f67724u32.to_le_bytes());
    bytes.push(2);
    bytes.extend_from_slice(&frame);
    bytes.extend_from_slice(&0u32.to_le_bytes());
    let index = bytes.len() as u64;
    bytes.extend_from_slice(b"CVRIDX03");
    bytes.extend_from_slice(&1u64.to_le_bytes());
    bytes.extend_from_slice(&1u64.to_le_bytes());
    bytes.extend_from_slice(&0u64.to_le_bytes());
    bytes.extend_from_slice(&offset.to_le_bytes());
    bytes.extend_from_slice(&index.to_le_bytes());
    bytes.extend_from_slice(b"CVREND03");
    fs::write(&input, bytes).unwrap();
    let result = f.run(&["decode", &input, &output, "--preset", "turbo"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read(output).unwrap(), sample(&[&frame]));
}

#[test]
fn v4_near_lossless_is_smaller_and_exceeds_49_db() {
    let f = Fixture::new();
    let input = f.path("near.y4m");
    let lossless = f.path("lossless.cvr");
    let near = f.path("near.cvr");
    let decoded = f.path("near-decoded.y4m");
    let (w, h) = (128usize, 96usize);
    let n = w * h * 3 / 2;
    let header = b"YUV4MPEG2 W128 H96 F30:1 Ip A0:0 C420jpeg\n";
    let mut data = header.to_vec();
    let mut original = Vec::new();
    for t in 0..4 {
        data.extend_from_slice(b"FRAME\n");
        for i in 0..n {
            let x = i % w;
            let y = i / w;
            let value = (50 + (x + y + t) % 120 + ((i * 173 + t * 19) % 3)) as u8;
            data.push(value);
            original.push(value);
        }
    }
    fs::write(&input, data).unwrap();
    for (out, flags) in [(&lossless, Vec::new()), (&near, vec!["--near-lossless"])] {
        let mut args = vec!["encode", &input, out, "--preset", "turbo"];
        args.extend(flags);
        let result = f.run(&args);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    assert_eq!(&fs::read(&near).unwrap()[..8], b"CADVRN04");
    let result = f.run(&["decode", &near, &decoded, "--preset", "turbo"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let bytes = fs::read(decoded).unwrap();
    let mut at = header.len();
    let mut reconstructed = Vec::new();
    while at < bytes.len() {
        assert_eq!(&bytes[at..at + 6], b"FRAME\n");
        at += 6;
        reconstructed.extend_from_slice(&bytes[at..at + n]);
        at += n;
    }
    let sse: u64 = original
        .iter()
        .zip(&reconstructed)
        .map(|(&a, &b)| {
            let d = a as i32 - b as i32;
            (d * d) as u64
        })
        .sum();
    let psnr = 10.0 * (255.0 * 255.0 / (sse as f64 / original.len() as f64)).log10();
    let a = fs::metadata(lossless).unwrap().len();
    let b = fs::metadata(near).unwrap().len();
    eprintln!("near-lossless PSNR={psnr:.6} dB, lossless_bytes={a}, near_bytes={b}");
    assert!(psnr > 49.0);
    assert!(b < a, "near {b}, lossless {a}");
    assert!(
        sse > 0,
        "fixture should exercise accepted near-lossless coefficients"
    );
}

#[test]
fn v4_audio_packet_round_trip_when_ffmpeg_is_available() {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        return;
    }
    let f = Fixture::new();
    let input = f.path("audio.mkv");
    let archive = f.path("audio.cvr");
    let output = f.path("restored.mkv");
    let generated = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x64:rate=10:duration=0.3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=0.3",
            "-c:v",
            "mpeg4",
            "-c:a",
            "pcm_s16le",
            "-shortest",
            &input,
        ])
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    for args in [
        vec!["encode", &input, &archive, "--preset", "turbo"],
        vec!["decode", &archive, &output, "--preset", "turbo"],
    ] {
        let r = f.run(&args);
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    }
    let hash = |path: &str| {
        let out = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                path,
                "-map",
                "0:a:0",
                "-c:a",
                "copy",
                "-f",
                "hash",
                "-hash",
                "sha256",
                "-",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    assert_eq!(hash(&input), hash(&output));
    let mut damaged = fs::read(&archive).unwrap();
    let marker = damaged.windows(8).position(|w| w == b"CVRAUD04").unwrap();
    damaged[marker + 20] ^= 1;
    fs::write(&archive, damaged).unwrap();
    let r = f.run(&["decode", &archive, &f.path("bad.y4m"), "--preset", "turbo"]);
    assert!(!r.status.success());
    assert!(String::from_utf8_lossy(&r.stderr).contains("audio chunk checksum"));
}

#[test]
fn processed_cvr_export_streams_without_intermediate_y4m() {
    let f = Fixture::new();
    let input = f.path("in.y4m");
    fs::write(
        &input,
        sample(&[&[1, 2, 3, 4, 128, 128], &[10, 20, 30, 40, 128, 128]]),
    )
    .unwrap();
    for command in ["upscale", "enhance"] {
        let raw = f.path(&format!("{command}.y4m"));
        let archive = f.path(&format!("{command}.cvr"));
        let restored = f.path(&format!("{command}-restored.y4m"));
        for args in [
            vec![command, &input, &raw, "--preset", "turbo"],
            vec![command, &input, &archive, "--preset", "turbo"],
            vec!["decode", &archive, &restored, "--preset", "turbo"],
        ] {
            let r = f.run(&args);
            assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        }
        assert_eq!(fs::read(raw).unwrap(), fs::read(restored).unwrap());
    }
}

#[test]
fn native_benchmark_counts_frames_sizes_and_resumes() {
    let f = Fixture::new();
    let log = f.path("bench.jsonl");
    let encoders = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .ok();
    let with_av1 = encoders.is_some_and(|o| {
        o.status.success() && {
            let s = String::from_utf8_lossy(&o.stdout);
            s.contains("libsvtav1") || s.contains("libaom-av1")
        }
    });
    let mut cases = vec!["compute30", "cvr30", "near30", "compute60", "cvr60"];
    if with_av1 {
        cases.extend(["av130", "av160"]);
    }
    for case in &cases {
        let args = [
            "verify-bench",
            "--frames",
            "2",
            "--width",
            "96",
            "--height",
            "64",
            "--preset",
            "turbo",
            "--case",
            case,
            "--log",
            &log,
        ];
        let r = f.run(&args);
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let mut resumed = args.to_vec();
        resumed.push("--resume");
        let r = f.run(&resumed);
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        assert!(String::from_utf8_lossy(&r.stderr).contains("Resume: skipping verified"));
    }
    let data = fs::read_to_string(log).unwrap();
    let rows: Vec<serde_json::Value> = data
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows.len(), cases.len());
    for row in rows {
        let case = row["case"].as_str().unwrap();
        assert_eq!(row["status"], "pass");
        assert_eq!(row["input_frames"], 2);
        assert_eq!(
            row["output_frames"],
            if case.ends_with("60") { 4 } else { 2 }
        );
        assert_eq!(row["full_four_minutes"], false);
        assert!(row["wall_seconds"].as_f64().unwrap() > 0.0);
        if case.starts_with("cvr") || case == "near30" {
            assert_eq!(row["stored_file_bytes"], row["output_stream_bytes"]);
            assert!(row["stored_file_bytes"].as_u64().unwrap() > 0);
        }
        if case.starts_with("av1") {
            assert!(row["stored_file_bytes"].as_u64().unwrap() > 0);
        }
    }
    let r = f.run(&["verify-bench", "--full", "--frames", "2"]);
    assert!(!r.status.success());
}

#[test]
fn indexed_frame_excerpt_and_preview_use_selected_position() {
    let f = Fixture::new();
    let input = f.path("positions.y4m");
    let archive = f.path("positions.cvr");
    let excerpt = f.path("excerpt.y4m");
    let header = b"YUV4MPEG2 W8 H8 F24:1 Ip A0:0 C420jpeg\n";
    let mut data = header.to_vec();
    for pixel in [20u8, 90, 180] {
        data.extend_from_slice(b"FRAME\n");
        data.extend_from_slice(&[pixel; 64]);
        data.extend_from_slice(&[128; 32]);
    }
    fs::write(&input, data).unwrap();
    assert!(f
        .run(&["encode", &input, &archive, "--preset", "turbo"])
        .status
        .success());
    let result = f.run(&[
        "decode",
        &archive,
        &excerpt,
        "--start-frame",
        "1",
        "--frames",
        "1",
        "--preset",
        "turbo",
    ]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut expected = header.to_vec();
    expected.extend_from_slice(b"FRAME\n");
    expected.extend_from_slice(&[90; 64]);
    expected.extend_from_slice(&[128; 32]);
    assert_eq!(fs::read(excerpt).unwrap(), expected);
    let info = cadvren::media_info(&archive).unwrap();
    assert_eq!(info.frames, Some(3));
    assert_eq!(info.width, 8);
    if Command::new("ffmpeg").arg("-version").output().is_ok() {
        let first = cadvren::preview_rgb(&archive, 0.0).unwrap();
        let third = cadvren::preview_rgb(&archive, 2.0 / 24.0).unwrap();
        assert_eq!(first.len(), 480 * 270 * 3);
        assert_eq!(third.len(), first.len());
        let center = (135 * 480 + 240) * 3;
        assert!(third[center] as i32 - first[center] as i32 > 100);
    }
}

#[test]
fn benchmark_quality_is_measured_against_independent_reference() {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        return;
    }
    let f = Fixture::new();
    let log = f.path("quality.jsonl");
    let r = f.run(&[
        "verify-bench",
        "--frames",
        "2",
        "--width",
        "96",
        "--height",
        "64",
        "--preset",
        "turbo",
        "--case",
        "compute30",
        "--quality",
        "--log",
        &log,
    ]);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let row: serde_json::Value =
        serde_json::from_str(fs::read_to_string(log).unwrap().trim()).unwrap();
    assert_eq!(row["quality_status"], "measured");
    assert_eq!(row["quality_sample_count"], 2);
    assert!(row["ssim"].as_f64().is_some());
    assert!(row["lanczos_ssim"].as_f64().is_some());
    assert_eq!(row["full_four_minutes"], false);
}

#[test]
fn play_rejects_non_file_urls_and_flags() {
    let f = Fixture::new();
    for bad in [
        "http://example.com/video.mp4",
        "-autoexit",
        "file:/etc/passwd",
    ] {
        let r = f.run(&["play", bad]);
        assert!(!r.status.success(), "expected failure for {bad}");
        let err = String::from_utf8_lossy(&r.stderr);
        assert!(
            err.contains("input is not a regular file"),
            "unexpected stderr for {bad}: {err}"
        );
    }
}

#[test]
fn default_cut_threshold_holds_mid_contrast_cut_and_tracks_motion() {
    let f = Fixture::new();
    let input = f.path("cut_test.y4m");
    let output = f.path("cut_out.y4m");
    let (w, h) = (64usize, 64usize);
    let y_len = w * h;
    let frame_len = y_len * 3 / 2;
    let make_frame = |bg: u8, box_x: usize, box_val: u8| {
        let mut buf = vec![128u8; frame_len];
        buf[..y_len].fill(bg);
        for y in 20..44 {
            for x in box_x..box_x + 12 {
                buf[y * w + x] = box_val;
            }
        }
        buf
    };
    // Frame 0 -> 1: moving box on same background (small luma MAD ~0.04 < 0.15).
    // Frame 1 -> 2: mid-contrast hard cut (luma MAD ~0.20 >= 0.15, < 0.35).
    // Frame 2 -> 3: small motion after the cut.
    let f0 = make_frame(30, 8, 220);
    let f1 = make_frame(30, 14, 220);
    let f2 = make_frame(82, 24, 180);
    let f3 = make_frame(82, 30, 180);
    let mut data = b"YUV4MPEG2 W64 H64 F30:1 Ip A0:0 C420jpeg\n".to_vec();
    for fr in [&f0, &f1, &f2, &f3] {
        data.extend_from_slice(b"FRAME\n");
        data.extend_from_slice(fr);
    }
    fs::write(&input, data).unwrap();
    let r = f.run(&["interpolate", &input, &output, "--preset", "turbo"]);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(
        String::from_utf8_lossy(&r.stderr).contains("detected 1 scene cuts"),
        "expected exactly 1 scene cut, stderr={}",
        String::from_utf8_lossy(&r.stderr)
    );
    let out = fs::read(&output).unwrap();
    let header_end = out.iter().position(|&b| b == b'\n').unwrap() + 1;
    let stride = 6 + frame_len;
    let get = |i: usize| &out[header_end + i * stride + 6..header_end + (i + 1) * stride];
    // Output frames: 0=f0, 1=mid(f0,f1), 2=f1, 3=mid(f1,f2)=HOLD(f1), 4=f2, 5=mid(f2,f3), 6=f3, 7=f3.
    assert_eq!(get(3), get(2), "mid-contrast cut must hold pre-cut frame");
    assert_ne!(get(1), get(0), "normal motion must not trigger cut hold");
}

#[test]
fn decode_reports_lossless_vs_near_lossless_mode() {
    let f = Fixture::new();
    let input = f.path("src.y4m");
    let lossless = f.path("lossless.cvr");
    let near = f.path("near.cvr");
    let out_l = f.path("out_l.y4m");
    let out_n = f.path("out_n.y4m");
    let (w, h) = (64usize, 64usize);
    let n = w * h * 3 / 2;
    let mut data = b"YUV4MPEG2 W64 H64 F30:1 Ip A0:0 C420jpeg\n".to_vec();
    for t in 0..4u8 {
        data.extend_from_slice(b"FRAME\n");
        for i in 0..n {
            data.push(((i + t as usize * 7) % 256) as u8);
        }
    }
    fs::write(&input, data).unwrap();
    assert!(f
        .run(&["encode", &input, &lossless, "--preset", "turbo"])
        .status
        .success());
    assert!(f
        .run(&[
            "encode",
            &input,
            &near,
            "--near-lossless",
            "--preset",
            "turbo"
        ])
        .status
        .success());
    let dec_l = f.run(&["decode", &lossless, &out_l, "--preset", "turbo"]);
    assert!(dec_l.status.success());
    assert!(
        String::from_utf8_lossy(&dec_l.stderr).contains("Decoded 4 lossless frames."),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&dec_l.stderr)
    );
    let dec_n = f.run(&["decode", &near, &out_n, "--preset", "turbo"]);
    assert!(dec_n.status.success());
    assert!(
        String::from_utf8_lossy(&dec_n.stderr).contains("Decoded 4 near-lossless frames."),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&dec_n.stderr)
    );
}

#[test]
fn mkv_24fps_aac_has_zero_monotonic_dts_warnings_when_ffmpeg_is_available() {
    let ffmpeg = matches!(
        Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .output(),
        Ok(out) if out.status.success() && String::from_utf8_lossy(&out.stdout).contains("libaom-av1")
    );
    if !ffmpeg || Command::new("ffprobe").arg("-version").output().is_err() {
        return;
    }
    let f = Fixture::new();
    let input = f.path("clip24.mp4");
    let output = f.path("out24.mkv");
    let generated = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x64:rate=24:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=2",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
            "-ac",
            "2",
            "-shortest",
            &input,
        ])
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let r = f.run(&[
        "upscale",
        &input,
        &output,
        "--preset",
        "turbo",
        "--threads",
        "2",
    ]);
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let check = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-v",
            "warning",
            "-i",
            &output,
            "-f",
            "null",
            "-",
        ])
        .output()
        .unwrap();
    let warns = String::from_utf8_lossy(&check.stderr);
    assert!(
        !warns.contains("non monotonically increasing dts"),
        "unexpected DTS warnings on 24fps MKV: {warns}"
    );
}
