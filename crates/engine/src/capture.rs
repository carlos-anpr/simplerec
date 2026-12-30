use crate::config::{Quality, Region, Resolution};
/// The part of a `size` source that is recorded or captured: all of it without a region. A region
/// that no longer fits the source (a window made smaller) is an error: recording the whole
/// source instead would show what the region was drawn to leave out.
pub fn recorded_area(region: Option<Region>, size: (u32, u32)) -> Result<Option<Region>, String> {
    match region {
        None => Ok(None),
        Some(region) => region
            .fit(size)
            .map(Some)
            .ok_or_else(|| "la región ya no cabe en la fuente; selecciónala de nuevo".to_owned()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SourceId {
    Monitor(isize),
    Window(isize),
}

#[derive(Clone, Debug)]
pub struct Source {
    pub id: SourceId,
    pub label: String,
}

#[derive(Clone)]
pub struct RecordConfig {
    pub quality: Quality,
    pub resolution: Resolution,

    /// Audio tracks: none, the mix, or the mix and each source on its own.
    pub audio_tracks: usize,
    pub hardware: bool,
    pub codec: crate::Codec,
    pub region: Option<Region>,
}
pub struct SessionOptions {
    pub source: SourceId,
    pub fps: u32,
    pub cursor: bool,
    pub record: Option<RecordConfig>,
}

/// How a captured frame goes onto a recording `input` pixels in size.
#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Placement {
    /// The frame is the recording's size.
    Copy,
    /// Copy what fits from this corner of the frame, black where it does not cover.
    Crop((u32, u32)),
    /// A window resized while recording: scale it to fit.
    Scale,
}

/// Where a `frame`-sized picture goes: `region` is the top-left corner of the recorded region,
/// if there is one. A recording is even-sized, so an odd frame loses its last column or row.
#[cfg(any(windows, test))]
pub(crate) fn placement(frame: (u32, u32), input: (u32, u32), region: Option<(u32, u32)>) -> Placement {
    match region {
        Some((0, 0)) | None if frame == input => Placement::Copy,
        Some(origin) => Placement::Crop(origin),
        None if (frame.0 & !1, frame.1 & !1) == input => Placement::Crop((0, 0)),
        None => Placement::Scale,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_region_that_no_longer_fits_is_refused_not_dropped() {
        let region = Region {
            x: 800,
            y: 100,
            width: 400,
            height: 300,
        };
        assert_eq!(recorded_area(None, (1920, 1080)), Ok(None));
        assert_eq!(recorded_area(Some(region), (1920, 1080)), Ok(Some(region)));
        // The window was made narrower than where the region starts: the whole window was
        // recorded, what the region was drawn to leave out included.
        assert!(recorded_area(Some(region), (640, 1080)).is_err());
    }

    #[test]
    fn an_odd_sized_frame_is_cropped_not_scaled() {
        assert_eq!(placement((1001, 701), (1000, 700), None), Placement::Crop((0, 0)));
        assert_eq!(placement((1000, 700), (1000, 700), None), Placement::Copy);
        assert_eq!(placement((1000, 700), (1000, 700), Some((0, 0))), Placement::Copy);
        assert_eq!(placement((1920, 1080), (1000, 700), Some((8, 4))), Placement::Crop((8, 4)));
        // A window resized while recording.
        assert_eq!(placement((1200, 800), (1000, 700), None), Placement::Scale);
        assert_eq!(placement((999, 700), (1000, 700), None), Placement::Scale);
    }
}

#[cfg(test)]
mod reference {
    /// Area-average downscale of BGRA rows (`pitch` bytes apart) to `size` opaque RGBA. Every
    /// source pixel counts, so text stays legible; picking one pixel per block did not. This runs
    /// for every preview picture, so the rows of each output row are first added up as plain
    /// numbers (which the compiler vectorizes), and only then grouped into output columns.
    pub(crate) fn downscale(bgra: &[u8], (w, h): (usize, usize), pitch: usize, size: (usize, usize)) -> Vec<u8> {
        let (pw, ph) = size;
        // Source column x belongs to output column x * pw / w; `starts[c]..starts[c + 1]` are
        // the source columns of output column c (empty when the preview is wider than the source).
        let starts: Vec<usize> = (0..=pw).map(|c| (c * w).div_ceil(pw)).collect();
        // The mean is the sum divided by the rows, then by the columns (each rounded down, the same
        // as dividing by both at once), by multiplying: a division per colour took half the time.
        let column_magic: Vec<u64> = starts.windows(2).map(|span| magic(span[1] - span[0])).collect();
        let columns = starts.windows(2).map(|s| s[1] - s[0]).max().unwrap_or(0) as u64;
        let mut rows = vec![0u32; w * 4];
        let mut rgba = Vec::with_capacity(pw * ph * 4);
        for y in 0..ph {
            let (top, bottom) = (y * h / ph, ((y + 1) * h / ph).max(y * h / ph + 1));
            // A preview is at least 64 pixels wide (or as wide as the source) and keeps its shape, so
            // for a source up to 65536 wide an output pixel covers at most 2049 rows and 1024 columns,
            // and `magic` is exact (see its comment).
            let r = (bottom - top) as u64;
            debug_assert!(255 * r * r * columns < 1 << MAGIC_SHIFT && 255 * columns * columns < 1 << MAGIC_SHIFT && columns <= 1024);
            let row_magic = magic(bottom - top);
            rows.fill(0);
            for sy in top..bottom {
                for (sum, &v) in rows.iter_mut().zip(&bgra[sy * pitch..sy * pitch + w * 4]) {
                    *sum += v as u32;
                }
            }
            for (span, &column_magic) in starts.windows(2).zip(&column_magic) {
                let mut bgr = [0u32; 3];
                for px in rows[span[0] * 4..span[1] * 4].as_chunks::<4>().0 {
                    bgr = [bgr[0] + px[0], bgr[1] + px[1], bgr[2] + px[2]];
                }
                let mean = |sum: u32| ((((sum as u64 * row_magic) >> MAGIC_SHIFT) * column_magic) >> MAGIC_SHIFT) as u8;
                rgba.extend_from_slice(&[mean(bgr[2]), mean(bgr[1]), mean(bgr[0]), 255]);
            }
        }
        rgba
    }

    const MAGIC_SHIFT: u32 = 42;

    /// `(x * magic(d)) >> MAGIC_SHIFT` is `x / d` (rounded down) for every `x` with `x * d` below
    /// 2^42: a sum of `r` rows of `c` pixels is at most 255·r·c, divided first by `r`, and
    /// 255·2049²·1024 is below that; the product stays below 2^64 while `c` is at most 1024.
    fn magic(d: usize) -> u64 {
        (1u64 << MAGIC_SHIFT).div_ceil(d.max(1) as u64)
    }
}
#[cfg(test)]
pub(crate) use reference::downscale;
