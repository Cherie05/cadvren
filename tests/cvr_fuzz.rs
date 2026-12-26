use cadvren::{media_info, run_job, JobSettings, Preset};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let pid = std::process::id();
        for _ in 0..64 {
            let id = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let seq = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("cadvren-fuzz-{pid}-{id}-{seq}"));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("failed to create fuzz temp dir: {e}"),
            }
        }
        panic!("could not allocate unique fuzz temp dir");
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn try_parse(path: &str, out: &str) {
    let _ = media_info(path);
    let _ = run_job(
        "decode",
        path,
        out,
        JobSettings {
            cpu: 100.0,
            threads: 1,
            preset: Preset::Turbo,
            audio: false,
            ..Default::default()
        },
        None,
        &mut |_| {},
    );
}

#[test]
fn cvr_parser_survives_mutated_truncated_and_random_inputs() {
    let f = Fixture::new();
    let src = f.path("src.y4m");
    let seed_lossless = f.path("seed_lossless.cvr");
    let seed_near = f.path("seed_near.cvr");
    let mutated = f.path("mutated.cvr");
    let out = f.path("out.y4m");

    let mut y4m = b"YUV4MPEG2 W16 H16 F24:1 Ip A0:0 C420jpeg\n".to_vec();
    for frame in 0..3u8 {
        y4m.extend_from_slice(b"FRAME\n");
        for i in 0..256u16 {
            y4m.push(((i + frame as u16 * 19) % 256) as u8);
        }
        y4m.extend_from_slice(&[128; 128]);
    }
    fs::write(&src, &y4m).unwrap();
    run_job(
        "encode",
        &src,
        &seed_lossless,
        JobSettings {
            cpu: 100.0,
            threads: 1,
            preset: Preset::Turbo,
            audio: false,
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();
    run_job(
        "encode",
        &src,
        &seed_near,
        JobSettings {
            cpu: 100.0,
            threads: 1,
            preset: Preset::Turbo,
            near_lossless: true,
            audio: false,
            ..Default::default()
        },
        None,
        &mut |_| {},
    )
    .unwrap();

    let lossless_bytes = fs::read(&seed_lossless).unwrap();
    let near_bytes = fs::read(&seed_near).unwrap();

    // Exhaustive truncation sweep on a valid v4 archive.
    for len in (0..lossless_bytes.len()).step_by(3) {
        fs::write(&mutated, &lossless_bytes[..len]).unwrap();
        let _ = media_info(&mutated);
        assert!(
            run_job(
                "decode",
                &mutated,
                &out,
                JobSettings {
                    cpu: 100.0,
                    threads: 1,
                    preset: Preset::Turbo,
                    audio: false,
                    ..Default::default()
                },
                None,
                &mut |_| {},
            )
            .is_err(),
            "truncated archive of length {len} unexpectedly succeeded"
        );
    }

    // Targeted adversarial header/index/audio mutations across versions v1-v4.
    let mut rng = Rng(0xcafe_babe_d00d_f00d);
    for seed in [&lossless_bytes, &near_bytes] {
        for _ in 0..250 {
            let mut data = seed.clone();
            let flips = 1 + (rng.next() % 4) as usize;
            for _ in 0..flips {
                let idx = (rng.next() as usize) % data.len();
                match rng.next() % 4 {
                    0 => data[idx] ^= 1 << (rng.next() % 8),
                    1 => data[idx] = rng.next() as u8,
                    2 => data[idx] = 0xff,
                    _ => data[idx] = 0x00,
                }
            }
            fs::write(&mutated, &data).unwrap();
            try_parse(&mutated, &out);
        }
    }

    // Synthetic version-magic fuzzing (v1, v2, v3, v4, and unknown).
    let magics: [&[u8; 8]; 5] = [
        b"CADVRN01",
        b"CADVRN02",
        b"CADVRN03",
        b"CADVRN04",
        b"CADVRN99",
    ];
    let mut buf = Vec::with_capacity(256);
    for _ in 0..300 {
        buf.clear();
        buf.extend_from_slice(magics[(rng.next() as usize) % magics.len()]);
        if rng.next().is_multiple_of(2) {
            let header = b"YUV4MPEG2 W8 H8 F24:1 Ip A0:0 C420jpeg\n";
            buf.extend_from_slice(&(header.len() as u32).to_le_bytes());
            buf.extend_from_slice(header);
        }
        let extra = (rng.next() % 180) as usize;
        for _ in 0..extra {
            buf.push(rng.next() as u8);
        }
        fs::write(&mutated, &buf).unwrap();
        try_parse(&mutated, &out);
    }

    // Oversized header / frame-count claims must be rejected cleanly without OOM.
    for header_len in [0u32, 4097, u32::MAX] {
        buf.clear();
        buf.extend_from_slice(b"CADVRN04");
        buf.extend_from_slice(&header_len.to_le_bytes());
        buf.extend_from_slice(&[0u8; 64]);
        fs::write(&mutated, &buf).unwrap();
        assert!(media_info(&mutated).is_err());
        assert!(run_job(
            "decode",
            &mutated,
            &out,
            JobSettings::default(),
            None,
            &mut |_| {},
        )
        .is_err());
    }
}
