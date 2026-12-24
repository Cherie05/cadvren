//! Forward-only CVR v4 writer: seek indexes are accumulated, never rewritten.
use crate::{
    audio, codec, crc32, tiles::TilePool, Options, Result, Video, END_MAGIC, INDEX_MAGIC,
    KEY_INTERVAL, MAGIC,
};
use std::io::Write;
use std::sync::atomic::AtomicU8;
struct Counting {
    inner: Box<dyn Write>,
    position: u64,
}
impl Write for Counting {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(data)?;
        self.position = self
            .position
            .checked_add(n as u64)
            .ok_or_else(|| std::io::Error::other("archive position overflow"))?;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
pub struct Writer {
    w: Counting,
    video: Video,
    encoder: codec::Encoder,
    previous: Vec<u8>,
    reconstructed: Vec<u8>,
    prev_source: Option<Vec<u8>>,
    index: Vec<(u64, u64)>,
    frames: u64,
    near: bool,
    audio: Option<audio::Temporary>,
}
impl Writer {
    pub fn new(
        sink: Box<dyn Write>,
        video: &Video,
        source: Option<&str>,
        opts: &Options,
    ) -> Result<Self> {
        let audio = if opts.audio {
            match source {
                Some(path) => audio::extract(path, opts.preset.thread_cap(opts.threads))?,
                None => None,
            }
        } else {
            None
        };
        let mut w = Counting {
            inner: sink,
            position: 0,
        };
        let header = video.header();
        w.write_all(MAGIC)?;
        w.write_all(&(header.len() as u32).to_le_bytes())?;
        w.write_all(header.as_bytes())?;
        // Bit 0: near-lossless, bit 1: audio chunk, bit 2: k=255 zero-tile, bit 3: split LL/detail Rice.
        let features = 12 | opts.near_lossless as u32 | ((audio.is_some() as u32) << 1);
        w.write_all(&features.to_le_bytes())?;
        let frame_size = video.size()?;
        Ok(Self {
            w,
            video: video.clone(),
            encoder: codec::Encoder::new(video),
            previous: vec![0; frame_size],
            reconstructed: vec![0; frame_size],
            prev_source: opts.near_lossless.then(|| vec![0; frame_size]),
            index: Vec::new(),
            frames: 0,
            near: opts.near_lossless,
            audio,
        })
    }
    pub fn frame(
        &mut self,
        frame: &[u8],
        pool: &mut TilePool,
        static_mask: Option<&[AtomicU8]>,
    ) -> Result<()> {
        if frame.len() != self.previous.len() {
            return Err("archive frame size mismatch".into());
        }
        let key = self.frames.is_multiple_of(KEY_INTERVAL);
        if key {
            self.previous.fill(0);
            self.index.push((self.frames, self.w.position));
        }
        let mask = if key { None } else { static_mask };
        let prev_src = if key {
            None
        } else {
            self.prev_source.as_deref()
        };
        let (compressed, frame_crc) = if self.near {
            let ok = self.encoder.encode(
                frame,
                &self.previous,
                prev_src,
                mask,
                true,
                Some(&mut self.reconstructed),
                pool,
            )?;
            let crc = if ok {
                crc32(&self.reconstructed)
            } else {
                self.reconstructed.copy_from_slice(frame);
                crc32(frame)
            };
            (ok, crc)
        } else {
            let ok = self
                .encoder
                .encode(frame, &self.previous, None, mask, false, None, pool)?;
            (ok, crc32(frame))
        };
        let _ = &self.video;
        let (kind, payload): (u8, &[u8]) = if compressed {
            (1, &self.encoder.out)
        } else {
            (0, frame)
        };
        self.w.write_all(&(payload.len() as u32).to_le_bytes())?;
        self.w.write_all(&frame_crc.to_le_bytes())?;
        self.w.write_all(&[kind | if key { 2 } else { 0 }])?;
        self.w.write_all(payload)?;
        if let Some(ps) = self.prev_source.as_mut() {
            ps.copy_from_slice(frame);
        }
        if self.near {
            std::mem::swap(&mut self.previous, &mut self.reconstructed);
        } else {
            self.previous.copy_from_slice(frame);
        }
        self.frames += 1;
        Ok(())
    }
    pub fn finish(mut self) -> Result<u64> {
        self.w.write_all(&0u32.to_le_bytes())?;
        let audio_offset = self.w.position;
        audio::write(&mut self.w, self.audio.as_ref())?;
        let index_position = self.w.position;
        self.w.write_all(INDEX_MAGIC)?;
        self.w.write_all(&self.frames.to_le_bytes())?;
        self.w.write_all(&(self.index.len() as u64).to_le_bytes())?;
        for (frame, offset) in self.index {
            self.w.write_all(&frame.to_le_bytes())?;
            self.w.write_all(&offset.to_le_bytes())?;
        }
        self.w.write_all(&audio_offset.to_le_bytes())?;
        self.w.write_all(&index_position.to_le_bytes())?;
        self.w.write_all(END_MAGIC)?;
        self.w.flush()?;
        Ok(self.w.position)
    }
}
