//! Media capture and gallery management:
//! - Pure-Rust JPEG decoding for live display
//! - Snapshot saving (raw JPEG or rotated/mirrored PNG)
//! - Pure-Rust MJPEG-in-AVI (`RIFF AVI `) video recorder (replicates `MjpegToAvi` with zero C deps)
//! - Gallery enumeration and deletion

use crate::error::Result;
use std::fs::{self, File};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// A decoded RGBA8 frame ready to upload to an `egui::TextureHandle`.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub raw_jpeg: Vec<u8>,
    pub angle_deg: Option<f32>,
    pub seq: u32,
}

/// Decodes a raw JPEG frame into RGBA8 pixels.
pub fn decode_jpeg_frame(jpeg: Vec<u8>, angle_deg: Option<f32>, seq: u32) -> Result<DecodedFrame> {
    let img = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)?;
    let rgba = img.to_rgba8();
    let width = rgba.width() as usize;
    let height = rgba.height() as usize;
    Ok(DecodedFrame {
        width,
        height,
        rgba: rgba.into_raw(),
        raw_jpeg: jpeg,
        angle_deg,
        seq,
    })
}

/// Kind of captured item in the local gallery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GalleryKind {
    Photo,
    Video,
}

/// Metadata for a captured photo or AVI recording on disk.
#[derive(Debug, Clone)]
pub struct GalleryItem {
    pub path: PathBuf,
    pub filename: String,
    pub kind: GalleryKind,
    pub size_bytes: u64,
    pub modified_epoch_secs: u64,
}

/// Generates a unique timestamped filename inside `dir`.
#[must_use]
pub fn timestamped_path(dir: &Path, prefix: &str, ext: &str) -> PathBuf {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    dir.join(format!("{prefix}_{ms}.{ext}"))
}

/// Saves a raw JPEG snapshot into `gallery_dir`, returning the saved path.
pub fn save_snapshot_jpeg(gallery_dir: &Path, jpeg: &[u8]) -> Result<PathBuf> {
    fs::create_dir_all(gallery_dir)?;
    let path = timestamped_path(gallery_dir, "bebird_photo", "jpg");
    fs::write(&path, jpeg)?;
    Ok(path)
}

/// Lists all captured `.jpg`/`.png`/`.avi` files in `gallery_dir`, newest first.
#[must_use]
pub fn list_gallery(gallery_dir: &Path) -> Vec<GalleryItem> {
    let Ok(entries) = fs::read_dir(gallery_dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        let kind = match ext.as_deref() {
            Some("jpg" | "jpeg" | "png") => GalleryKind::Photo,
            Some("avi") => GalleryKind::Video,
            _ => continue,
        };
        let meta = entry.metadata().ok();
        let size_bytes = meta.as_ref().map_or(0, fs::Metadata::len);
        let modified_epoch_secs = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let filename = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("capture")
            .to_string();
        items.push(GalleryItem {
            path,
            filename,
            kind,
            size_bytes,
            modified_epoch_secs,
        });
    }
    items.sort_by(|a, b| {
        b.modified_epoch_secs
            .cmp(&a.modified_epoch_secs)
            .then_with(|| b.filename.cmp(&a.filename))
    });
    items
}

/// Pure-Rust MJPEG-in-AVI (`RIFF AVI `) writer replicating `MjpegToAvi`.
///
/// Writes standard `hdrl` (`avih` + `strl`/`strh`/`strf`), `movi` (`00dc` JPEG frames),
/// and `idx1` frame index so recordings play directly in VLC, mpv, Android Gallery, and FFmpeg.
pub struct MjpegAviWriter {
    path: PathBuf,
    writer: BufWriter<File>,
    width: u32,
    height: u32,
    fps: u32,
    movi_list_size_pos: u64,
    movi_data_start: u64,
    avih_total_frames_pos: u64,
    strh_length_pos: u64,
    index: Vec<(u32, u32)>, // (offset_from_movi_fourcc, chunk_len)
    finalized: bool,
}

impl MjpegAviWriter {
    /// Creates a new MJPEG AVI file at `path` for frames of size `width x height` at `fps`.
    pub fn create(path: PathBuf, width: u32, height: u32, fps: u32) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = File::create(&path)?;
        let mut w = BufWriter::new(file);
        let fps = fps.max(1);
        let us_per_frame = 1_000_000u32 / fps;

        // RIFF header (file size patched on finalize)
        w.write_all(b"RIFF")?;
        w.write_all(&0u32.to_le_bytes())?;
        w.write_all(b"AVI ")?;

        // LIST hdrl
        w.write_all(b"LIST")?;
        let hdrl_size_pos = w.stream_position()?;
        w.write_all(&0u32.to_le_bytes())?;
        let hdrl_start = w.stream_position()?;
        w.write_all(b"hdrl")?;

        // avih chunk (56 bytes)
        w.write_all(b"avih")?;
        w.write_all(&56u32.to_le_bytes())?;
        w.write_all(&us_per_frame.to_le_bytes())?; // dwMicroSecPerFrame
        w.write_all(&(width * height * 3 * fps).to_le_bytes())?; // dwMaxBytesPerSec
        w.write_all(&0u32.to_le_bytes())?; // dwPaddingGranularity
        w.write_all(&0x10u32.to_le_bytes())?; // dwFlags = AVIF_HASINDEX
        let avih_total_frames_pos = w.stream_position()?;
        w.write_all(&0u32.to_le_bytes())?; // dwTotalFrames (patched)
        w.write_all(&0u32.to_le_bytes())?; // dwInitialFrames
        w.write_all(&1u32.to_le_bytes())?; // dwStreams
        w.write_all(&(width * height * 3).to_le_bytes())?; // dwSuggestedBufferSize
        w.write_all(&width.to_le_bytes())?; // dwWidth
        w.write_all(&height.to_le_bytes())?; // dwHeight
        w.write_all(&[0u8; 16])?; // dwReserved[4]

        // LIST strl
        w.write_all(b"LIST")?;
        let strl_size_pos = w.stream_position()?;
        w.write_all(&0u32.to_le_bytes())?;
        let strl_start = w.stream_position()?;
        w.write_all(b"strl")?;

        // strh chunk (56 bytes)
        w.write_all(b"strh")?;
        w.write_all(&56u32.to_le_bytes())?;
        w.write_all(b"vids")?; // fccType
        w.write_all(b"MJPG")?; // fccHandler
        w.write_all(&0u32.to_le_bytes())?; // dwFlags
        w.write_all(&0u16.to_le_bytes())?; // wPriority
        w.write_all(&0u16.to_le_bytes())?; // wLanguage
        w.write_all(&0u32.to_le_bytes())?; // dwInitialFrames
        w.write_all(&1u32.to_le_bytes())?; // dwScale
        w.write_all(&fps.to_le_bytes())?; // dwRate
        w.write_all(&0u32.to_le_bytes())?; // dwStart
        let strh_length_pos = w.stream_position()?;
        w.write_all(&0u32.to_le_bytes())?; // dwLength (patched)
        w.write_all(&(width * height * 3).to_le_bytes())?; // dwSuggestedBufferSize
        w.write_all(&0xFFFF_FFFFu32.to_le_bytes())?; // dwQuality (-1 default)
        w.write_all(&0u32.to_le_bytes())?; // dwSampleSize
        w.write_all(&0u16.to_le_bytes())?; // rcFrame.left
        w.write_all(&0u16.to_le_bytes())?; // rcFrame.top
        #[allow(clippy::cast_possible_truncation)]
        {
            w.write_all(&(width as u16).to_le_bytes())?;
            w.write_all(&(height as u16).to_le_bytes())?;
        }

        // strf chunk (BITMAPINFOHEADER, 40 bytes)
        w.write_all(b"strf")?;
        w.write_all(&40u32.to_le_bytes())?;
        w.write_all(&40u32.to_le_bytes())?; // biSize
        #[allow(clippy::cast_possible_wrap)]
        {
            w.write_all(&(width as i32).to_le_bytes())?;
            w.write_all(&(height as i32).to_le_bytes())?;
        }
        w.write_all(&1u16.to_le_bytes())?; // biPlanes
        w.write_all(&24u16.to_le_bytes())?; // biBitCount
        w.write_all(b"MJPG")?; // biCompression
        w.write_all(&(width * height * 3).to_le_bytes())?; // biSizeImage
        w.write_all(&[0u8; 16])?; // XPels, YPels, ClrUsed, ClrImportant

        // Patch strl and hdrl sizes
        let strl_end = w.stream_position()?;
        #[allow(clippy::cast_possible_truncation)]
        let strl_size = (strl_end - strl_start) as u32;
        w.seek(SeekFrom::Start(strl_size_pos))?;
        w.write_all(&strl_size.to_le_bytes())?;
        w.seek(SeekFrom::Start(strl_end))?;

        let hdrl_end = w.stream_position()?;
        #[allow(clippy::cast_possible_truncation)]
        let hdrl_size = (hdrl_end - hdrl_start) as u32;
        w.seek(SeekFrom::Start(hdrl_size_pos))?;
        w.write_all(&hdrl_size.to_le_bytes())?;
        w.seek(SeekFrom::Start(hdrl_end))?;

        // LIST movi
        w.write_all(b"LIST")?;
        let movi_list_size_pos = w.stream_position()?;
        w.write_all(&0u32.to_le_bytes())?;
        let movi_data_start = w.stream_position()?;
        w.write_all(b"movi")?;

        Ok(Self {
            path,
            writer: w,
            width,
            height,
            fps,
            movi_list_size_pos,
            movi_data_start,
            avih_total_frames_pos,
            strh_length_pos,
            index: Vec::new(),
            finalized: false,
        })
    }

    /// Appends one MJPEG frame (`00dc` chunk, word-aligned).
    pub fn write_frame(&mut self, jpeg: &[u8]) -> Result<()> {
        if self.finalized {
            return Ok(());
        }
        let pos = self.writer.stream_position()?;
        #[allow(clippy::cast_possible_truncation)]
        let rel_offset = (pos - self.movi_data_start) as u32;
        #[allow(clippy::cast_possible_truncation)]
        let len = jpeg.len() as u32;

        self.writer.write_all(b"00dc")?;
        self.writer.write_all(&len.to_le_bytes())?;
        self.writer.write_all(jpeg)?;
        if jpeg.len() % 2 == 1 {
            self.writer.write_all(&[0u8])?;
        }
        self.index.push((rel_offset, len));
        Ok(())
    }

    #[must_use]
    pub fn frame_count(&self) -> usize {
        self.index.len()
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes `idx1` and patches all RIFF/LIST/frame-count headers cleanly.
    pub fn finish(&mut self) -> Result<PathBuf> {
        if self.finalized {
            return Ok(self.path.clone());
        }
        self.finalized = true;

        let movi_end = self.writer.stream_position()?;
        #[allow(clippy::cast_possible_truncation)]
        let movi_size = (movi_end - self.movi_data_start) as u32;

        // Write idx1 chunk
        self.writer.write_all(b"idx1")?;
        #[allow(clippy::cast_possible_truncation)]
        let idx1_size = (self.index.len() * 16) as u32;
        self.writer.write_all(&idx1_size.to_le_bytes())?;
        for &(offset, len) in &self.index {
            self.writer.write_all(b"00dc")?;
            self.writer.write_all(&0x10u32.to_le_bytes())?; // AVIIF_KEYFRAME
            self.writer.write_all(&offset.to_le_bytes())?;
            self.writer.write_all(&len.to_le_bytes())?;
        }

        let file_end = self.writer.stream_position()?;
        #[allow(clippy::cast_possible_truncation)]
        let riff_size = (file_end - 8) as u32;
        #[allow(clippy::cast_possible_truncation)]
        let frame_count = self.index.len() as u32;

        // Patch RIFF size, movi size, avih.dwTotalFrames, strh.dwLength
        self.writer.seek(SeekFrom::Start(4))?;
        self.writer.write_all(&riff_size.to_le_bytes())?;
        self.writer.seek(SeekFrom::Start(self.movi_list_size_pos))?;
        self.writer.write_all(&movi_size.to_le_bytes())?;
        self.writer
            .seek(SeekFrom::Start(self.avih_total_frames_pos))?;
        self.writer.write_all(&frame_count.to_le_bytes())?;
        self.writer.seek(SeekFrom::Start(self.strh_length_pos))?;
        self.writer.write_all(&frame_count.to_le_bytes())?;
        self.writer.flush()?;

        let _ = (self.width, self.height, self.fps);
        Ok(self.path.clone())
    }
}

impl Drop for MjpegAviWriter {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avi_writer_produces_valid_riff_structure() {
        let tmp = std::env::temp_dir().join("bebird_test_capture.avi");
        let _ = fs::remove_file(&tmp);
        {
            let mut avi = MjpegAviWriter::create(tmp.clone(), 320, 240, 20).unwrap();
            avi.write_frame(&[0xFF, 0xD8, 0x01, 0x02, 0xFF, 0xD9])
                .unwrap();
            avi.write_frame(&[0xFF, 0xD8, 0x03, 0xFF, 0xD9]).unwrap(); // odd length padding check
            assert_eq!(avi.frame_count(), 2);
            avi.finish().unwrap();
        }
        let bytes = fs::read(&tmp).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"AVI ");
        assert!(bytes.windows(4).any(|w| w == b"MJPG"));
        assert!(bytes.windows(4).any(|w| w == b"idx1"));
        let _ = fs::remove_file(&tmp);
    }
}
