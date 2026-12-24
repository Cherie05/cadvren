use crate::{archive, tiles::TilePool, video_io, Options, Result, Video};
use std::{fs::File, io::BufWriter, path::Path, sync::atomic::AtomicU8};
pub enum Sink {
    Video(video_io::VideoWriter),
    Archive(Box<archive::Writer>),
    Discard { bytes: u64 },
}
impl Sink {
    pub fn file(
        path: &str,
        source: Option<&str>,
        opts: &Options,
        video: &Video,
        force_archive: bool,
    ) -> Result<Self> {
        if force_archive
            || Path::new(path)
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("cvr"))
        {
            Ok(Self::Archive(Box::new(archive::Writer::new(
                Box::new(BufWriter::new(File::create(path)?)),
                video,
                source,
                opts,
            )?)))
        } else {
            Ok(Self::Video(video_io::VideoWriter::create(
                path,
                if opts.audio { source } else { None },
                opts.threads,
                video,
                opts.preset,
            )?))
        }
    }
    pub fn frame(
        &mut self,
        frame: &[u8],
        pool: &mut TilePool,
        static_mask: Option<&[AtomicU8]>,
    ) -> Result<()> {
        match self {
            Self::Video(v) => v.frame(frame),
            Self::Archive(v) => v.frame(frame, pool, static_mask),
            Self::Discard { bytes } => {
                *bytes += frame.len() as u64;
                std::hint::black_box(frame);
                Ok(())
            }
        }
    }
    pub fn finish(self) -> Result<u64> {
        match self {
            Self::Video(v) => {
                v.finish()?;
                Ok(0)
            }
            Self::Archive(v) => v.finish(),
            Self::Discard { bytes } => Ok(bytes),
        }
    }
}
