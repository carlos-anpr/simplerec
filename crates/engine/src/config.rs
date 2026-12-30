#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Medium,
    High,
    Max,
}
impl Quality {
    // Referencias a 1080p60. Los bordes de letras y el desplazamiento de texto
    // necesitan más bits que una videollamada. Escalamos por píxeles por segundo.
    pub fn bitrate(self, width: u32, height: u32, fps: u32) -> u32 {
        let reference = match self {
            Self::Medium => 12_000_000.,
            Self::High => 18_000_000.,
            Self::Max => 24_000_000.,
        };
        let pixel_rate = width as f64 * height as f64 * fps as f64 / (1920.0 * 1080.0 * 60.0);
        (reference * pixel_rate).clamp(1_500_000.0, 80_000_000.0) as u32
    }
}
const MAX_MACROBLOCKS_PER_SECOND: u64 = 2_073_600;

/// The frame rate an `output`-sized recording gets: the one asked for, or 60 when more than
/// 60 would go over what H.264 level 5.2 takes (4K at 120). Hardware encoders can refuse a
/// larger level, and the software one is then used. Up to 60 nothing changes.
pub fn fitting_fps(fps: u32, (width, height): (u32, u32)) -> u32 {
    let per_frame = u64::from(width.div_ceil(16)) * u64::from(height.div_ceil(16));
    if fps <= 60 || per_frame * u64::from(fps) <= MAX_MACROBLOCKS_PER_SECOND {
        fps
    } else {
        60
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Resolution {
    Native,
    P2160,
    P1440,
    P1080,
    P720,
}

impl Resolution {
    pub fn apply(self, (w, h): (u32, u32)) -> (u32, u32) {
        let target = match self {
            Self::Native => return (w & !1, h & !1),
            Self::P2160 => 2160,
            Self::P1440 => 1440,
            Self::P1080 => 1080,
            Self::P720 => 720,
        };
        if h <= target {
            return (w & !1, h & !1);
        }
        // A 16:9 canvas is already rounded to an even width. Rounding it down
        // again would turn 1280x960 stretched to 720p into 1278x720.
        if w == ((h * 16 / 9 + 1) & !1) {
            return ((target * 16 / 9 + 1) & !1, target);
        }
        let scaled_w = (w as u64 * target as u64 / h as u64) as u32 & !1;
        // A narrow region would be left too narrow to encode: it keeps its size.
        if scaled_w < MIN_SIDE {
            (w & !1, h & !1)
        } else {
            (scaled_w, target)
        }
    }
}
/// The narrowest and lowest picture recorded: Windows' own H.264 encoder takes none with a side of
/// 32 pixels or less, and Quick Sync none of 16. A region a little smaller is made this wide or high.
const MIN_SIDE: u32 = 34;

/// Part of the source to record, in source pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Region {
    /// Smaller regions are almost certainly a mis-click.
    const MIN: u32 = 16;

    /// The region clipped to a source of `(w, h)`, with the even dimensions H.264 needs;
    /// `None` if little or nothing of it is left.
    pub fn fit(self, (w, h): (u32, u32)) -> Option<Self> {
        let side = |at: u32, requested: u32, whole: u32| {
            let length = requested.min(whole.checked_sub(at)?) & !1;
            match length {
                0..Self::MIN => None,
                // Enlarge a small selection, but never move a larger one when the window shrinks.
                Self::MIN..MIN_SIDE if whole < MIN_SIDE || requested >= MIN_SIDE => None,
                Self::MIN..MIN_SIDE => Some((at.min(whole - MIN_SIDE), MIN_SIDE)),
                _ => Some((at, length)),
            }
        };
        let ((x, width), (y, height)) = (side(self.x, self.width, w)?, side(self.y, self.height, h)?);
        Some(Self { x, y, width, height })
    }
}
