//! Optional encoded audio carried in a bounded-memory Matroska chunk.
use crate::{crc32_update, system, Result};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
    process::Command,
};
const MAGIC: &[u8; 8] = b"CVRAUD04";
pub struct Temporary {
    pub path: PathBuf,
}
impl Temporary {
    pub fn new() -> Result<Self> {
        Self::with_suffix("mka")
    }
    pub fn with_suffix(suffix: &str) -> Result<Self> {
        Ok(Self::create_file(suffix)?.0)
    }
    pub fn create_file(suffix: &str) -> Result<(Self, File)> {
        if !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err("invalid temporary suffix".into());
        }
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("cadvren-audio-{}-{n}.{suffix}", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path)?;
        Ok((Self { path }, file))
    }
    pub fn name(&self) -> Result<&str> {
        self.path
            .to_str()
            .ok_or_else(|| "audio temporary path is not UTF-8".into())
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
pub fn extract(input: &str, threads: usize) -> Result<Option<Temporary>> {
    if std::path::Path::new(input)
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("y4m"))
    {
        return Ok(None);
    }
    let mut probe = Command::new("ffprobe");
    probe.args([
        "-v",
        "error",
        "-select_streams",
        "a",
        "-show_entries",
        "stream=index",
        "-of",
        "csv=p=0",
        &crate::ffmpeg_path(input),
    ]);
    system::background_command(&mut probe);
    let out = probe.output()?;
    if !out.status.success() {
        return Err("audio stream probe failed".into());
    }
    if out.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let temp = Temporary::new()?;
    let mut command = Command::new("ffmpeg");
    command.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-y",
        "-threads",
        &threads.to_string(),
        "-i",
        &crate::ffmpeg_path(input),
        "-map",
        "0:a",
        "-vn",
        "-c:a",
        "copy",
        "-f",
        "matroska",
        &crate::ffmpeg_path(temp.name()?),
    ]);
    system::background_command(&mut command);
    if !command.status()?.success() {
        return Err("audio passthrough extraction failed".into());
    }
    Ok(Some(temp))
}
#[derive(Clone, Copy)]
pub struct Chunk {
    pub position: u64,
    pub length: u64,
    pub crc: u32,
}
fn copy_crc(r: &mut impl Read, mut len: u64, mut output: Option<&mut File>) -> Result<u32> {
    let mut buf = [0u8; 65536];
    let mut crc = !0u32;
    while len > 0 {
        let n = len.min(buf.len() as u64) as usize;
        r.read_exact(&mut buf[..n])?;
        crc = crc32_update(crc, &buf[..n]);
        if let Some(w) = output.as_mut() {
            w.write_all(&buf[..n])?;
        }
        len -= n as u64;
    }
    Ok(!crc)
}
pub fn write(w: &mut impl Write, audio: Option<&Temporary>) -> Result<()> {
    w.write_all(MAGIC)?;
    if let Some(audio) = audio {
        let mut f = File::open(&audio.path)?;
        let len = f.metadata()?.len();
        let crc = copy_crc(&mut f, len, None)?;
        w.write_all(&len.to_le_bytes())?;
        w.write_all(&crc.to_le_bytes())?;
        f.seek(SeekFrom::Start(0))?;
        let copied = std::io::copy(&mut f, w)?;
        if copied != len {
            return Err("audio length changed while archiving".into());
        }
    } else {
        w.write_all(&0u64.to_le_bytes())?;
        w.write_all(&0u32.to_le_bytes())?;
    }
    Ok(())
}
pub fn inspect(r: &mut (impl Read + Seek), offset: u64, index: u64) -> Result<Chunk> {
    if offset.checked_add(20).is_none_or(|n| n > index) {
        return Err("invalid audio chunk position".into());
    }
    r.seek(SeekFrom::Start(offset))?;
    let mut magic = [0; 8];
    r.read_exact(&mut magic)?;
    if &magic != MAGIC {
        return Err("invalid audio chunk marker".into());
    }
    let len = crate::read_u64(r)?;
    let crc = crate::read_u32(r)?;
    if offset.checked_add(20).and_then(|n| n.checked_add(len)) != Some(index) {
        return Err("invalid audio chunk length".into());
    }
    Ok(Chunk {
        position: offset + 20,
        length: len,
        crc,
    })
}
pub fn recover(r: &mut (impl Read + Seek), chunk: Chunk, keep: bool) -> Result<Option<Temporary>> {
    let (temp, mut out) = if keep && chunk.length > 0 {
        let (temp, file) = Temporary::create_file("mka")?;
        (Some(temp), Some(file))
    } else {
        (None, None)
    };
    r.seek(SeekFrom::Start(chunk.position))?;
    if copy_crc(r, chunk.length, out.as_mut())? != chunk.crc {
        return Err("audio chunk checksum mismatch".into());
    }
    Ok(temp)
}
