//! Reloj común, sincronización de pistas y pausas del archivo.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Packet times are in 100 ns units, like Media Foundation's.
pub const TICKS_PER_SECOND: i64 = 10_000_000;

/// One encoded video frame or block of audio.
#[derive(Clone, Debug)]
pub struct Packet {
    /// El muxer retiene la muestra hasta conocer la duración del fotograma.
    pub data: Arc<[u8]>,
    /// 100 ns units since the recording clock started.
    pub time: i64,
    pub duration: i64,
    /// A video keyframe (playback can start here); always true for audio.
    pub key: bool,
    /// The audio track it belongs to, in the file's order (`Audio::tracks`). Always 0 for video.
    pub track: u8,
}

/// A file's audio: how its tracks are encoded, all alike, and how many there are. With the
/// sources recorded apart, each source comes first and the mix last: players that do not choose
/// by the tracks' flags (Windows' Media Foundation) play the last one; the others play the one
/// marked as the default, also the mix (see `mp4::defragment`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Audio<F> {
    pub format: F,
    pub tracks: usize,
}

/// Writes already encoded packets into an MP4 file.
pub trait Muxer: Sized + Send {
    /// How an encoded stream is described to the muxer (codec, size, codec data...).
    type Format: Clone + Send;

    /// Creates the file; packet times are shifted so it starts at `start` (a video keyframe).
    fn create(path: &Path, video: &Self::Format, audio: Option<&Audio<Self::Format>>, start: i64) -> Result<Self, String>;
    /// Writes a packet; audio from before the file's start is skipped.
    fn write(&self, video: bool, packet: &Packet) -> Result<(), String>;
    fn finish(self) -> Result<(), String>;
}

/// Reloj común de grabación. Las pausas se descuentan al escribir las pistas.
pub struct Clock(Mutex<ClockState>);

struct ClockState {
    start: Instant,
    stopped: bool,
    /// The time last read, and the time the computer slept since the start.
    last: Duration,
    asleep: Duration,
    /// How far tests moved the clock on: an `Instant` can't go back before the computer started.
    #[cfg(test)]
    ahead: Duration,
}

impl ClockState {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            stopped: false,
            last: Duration::ZERO,
            asleep: Duration::ZERO,
            #[cfg(test)]
            ahead: Duration::ZERO,
        }
    }

    fn now(&self) -> Duration {
        let now = self.start.elapsed();
        #[cfg(test)]
        let now = now + self.ahead;
        now.saturating_sub(self.asleep)
    }
}

/// A jump of the clock at least this long is the computer having slept, and is left out: the
/// encoder and the mixer read the clock every few milliseconds while it is awake. Windows' clock
/// counts the time asleep, and making up for it filled the recording with hours of silence and
/// allocated them at once.
const SLEEP_GAP: Duration = Duration::from_secs(5);

impl Clock {
    pub fn new() -> Self {
        Self(Mutex::new(ClockState::new()))
    }

    pub fn restart(&self) {
        *self.0.lock().unwrap() = ClockState::new();
    }

    /// Time since the last restart, sleeps of the computer left out.
    pub fn elapsed(&self) -> Duration {
        self.read(false)
    }

    /// El vídeo y el mezclador dejan de avanzar juntos antes de cerrar la fuente.
    pub fn stop(&self) {
        self.read(true);
    }

    fn read(&self, stop: bool) -> Duration {
        let mut clock = self.0.lock().unwrap();
        if !clock.stopped {
            let now = clock.now();
            if now >= clock.last + SLEEP_GAP {
                let asleep = now - clock.last;
                clock.asleep += asleep;
            } else {
                clock.last = clock.last.max(now);
            }
            clock.stopped = stop;
        }
        clock.last
    }

    /// Moves the clock on by `by`, as time passing (or the computer sleeping) would.
    #[cfg(test)]
    pub fn move_on(&self, by: Duration) {
        self.0.lock().unwrap().ahead += by;
    }
}

/// Pistas y estado del archivo compartidos entre los codificadores.
pub struct Outputs<M: Muxer> {
    /// The recording asked for, and its file once a keyframe has arrived.
    path: Option<PathBuf>,
    file: Option<Paced<M>>,
    /// Audio not yet in the file: from the last second, or since the recording was asked for.
    pending_audio: VecDeque<Packet>,
    video_format: Option<M::Format>,
    audio_format: Option<Audio<M::Format>>,
    /// The encoder should make its next frame a keyframe, for a recording to start on.
    keyframe_wanted: bool,
    /// Why the recording failed, and why the encoder did (which outlives the recording).
    error: Option<String>,
    encoder_error: Option<String>,
    /// While paused nothing reaches the file, which goes on at the first keyframe after (`resuming`),
    /// its times moved back by the pause.
    paused: bool,
    resuming: bool,
    /// When it was last resumed: the encoder may still have frames from the pause to hand over.
    resumed: i64,
    /// Time taken out of the file by pauses, where the last pause began and ended (its video), the
    /// file's first time and the end of its last video packet (encoder times).
    skipped: i64,
    paused_from: i64,
    resumed_at: i64,
    file_start: i64,
    file_end: i64,
    /// File time of the last audio written on each track, and what it was when the file last
    /// went on: a pause can fall when one track has more written than the others.
    audio_end: Vec<i64>,
    audio_from: Vec<i64>,
    /// What has been written to the file so far: the encoded data, without the MP4 boxes.
    file_bytes: u64,
}

impl<M: Muxer> Default for Outputs<M> {
    fn default() -> Self {
        Self {
            path: None,
            file: None,
            pending_audio: VecDeque::new(),
            video_format: None,
            audio_format: None,
            keyframe_wanted: false,
            error: None,
            encoder_error: None,
            paused: false,
            resuming: false,
            resumed: 0,
            skipped: 0,
            paused_from: 0,
            resumed_at: 0,
            file_start: 0,
            file_end: 0,
            audio_end: Vec::new(),
            audio_from: Vec::new(),
            file_bytes: 0,
        }
    }
}

impl<M: Muxer> Outputs<M> {
    /// Starts recording to `path` at the next keyframe, which is asked for right away.
    pub fn start_file(&mut self, path: PathBuf) {
        (self.path, self.file, self.keyframe_wanted) = (Some(path), None, true);
        // A failed encoder makes no frame for it.
        self.error = self.encoder_error.clone();
        (self.paused, self.resuming, self.skipped, self.paused_from, self.resumed_at) = (false, false, 0, 0, 0);
        self.audio_end.clear();
        self.audio_from.clear();
        self.file_bytes = 0;
    }

    /// Pauses or resumes the recording, `now` on the recording clock, which
    /// starts again with the encoder: zero before that.
    pub fn set_file_paused(&mut self, paused: bool, now: Duration) {
        if self.path.is_none() || paused == self.paused {
            return;
        }
        self.paused = paused;
        if paused {
            // Paused again before the file went on: that resume is called off, or the keyframe
            // it waited for would take the first pause out a second time.
            self.paused_from = self.file_end;
            self.resuming = false;
            self.pending_audio.clear();
        } else {
            // The file goes on at a keyframe, asked for now; audio from then on waits for it.
            (self.resuming, self.keyframe_wanted, self.resumed) = (true, true, (now.as_nanos() / 100) as i64);
            self.pending_audio.clear();
        }
    }

    pub fn file_paused(&self) -> bool {
        self.paused
    }

    /// How long the file is so far, pauses left out.
    pub fn recorded(&self) -> Duration {
        // El último instante sigue disponible tras entregar el archivo para su cierre.
        let ticks = self.file_end - self.file_start - self.skipped;
        Duration::from_nanos(ticks.max(0) as u64 * 100)
    }

    /// About how big the file is so far, in bytes.
    pub fn file_bytes(&self) -> u64 {
        self.file_bytes
    }

    /// The recording asked for has failed (its file could not be created or written, or the
    /// encoder failed): it should be stopped, and finishing it reports why.
    pub fn failed(&self) -> bool {
        self.path.is_some() && self.error.is_some()
    }

    /// Stops recording; the returned file must still be finished (it can take a moment).
    pub fn take_file(&mut self) -> Option<PendingFile<M>> {
        let path = self.path.take()?;
        (self.paused, self.resuming) = (false, false);
        Some(PendingFile {
            path,
            file: self.file.take(),
            error: self.error.take(),
        })
    }

    /// Set by the encoder before any audio packet.
    pub fn set_audio_format(&mut self, format: Option<Audio<M::Format>>) {
        self.audio_format = format;
    }

    pub fn take_keyframe_request(&mut self) -> bool {
        std::mem::take(&mut self.keyframe_wanted)
    }

    /// A video packet from the encoder; `video_format` is asked for at the first keyframe,
    /// when the encoder knows its codec data.
    pub fn video(&mut self, packet: Packet, video_format: impl FnOnce() -> Result<M::Format, String>) {
        if packet.key && self.video_format.is_none() {
            match video_format() {
                Ok(format) => self.video_format = Some(format),
                Err(e) => {
                    self.error.get_or_insert(e);
                }
            }
        }
        // Shown during the pause, so not for the file. The one asked for may be such a frame too.
        let early = self.resuming && packet.time < self.resumed;
        self.keyframe_wanted |= early && packet.key;
        // A file that could not be created is not tried again at every keyframe.
        if let (Some(path), None, None, true, false, Some(video)) = (
            &self.path,
            &self.file,
            &self.error,
            packet.key && !early,
            self.paused,
            &self.video_format,
        ) {
            match Paced::create(path, video, self.audio_format.as_ref(), packet.time) {
                Ok(file) => {
                    (self.file, self.file_start, self.file_end, self.resuming) = (Some(file), packet.time, packet.time, false);
                    for audio in std::mem::take(&mut self.pending_audio) {
                        self.write_file(false, &audio);
                    }
                }
                Err(e) => {
                    self.error.get_or_insert(e);
                }
            }
        }
        if self.resuming && packet.key && !early && self.file.is_some() {
            // The pause is taken out: the file goes on from where it stopped.
            self.skipped += packet.time - self.file_end;
            (self.resuming, self.resumed_at) = (false, packet.time);
            self.audio_from.clone_from(&self.audio_end);
            for audio in std::mem::take(&mut self.pending_audio) {
                self.write_file(false, &audio);
            }
        }
        if !self.paused && !self.resuming {
            self.write_file(true, &packet);
            self.file_end = self.file_end.max(packet.time + packet.duration);
        }
    }

    pub fn audio(&mut self, packets: Vec<Packet>) {
        for packet in packets {
            // Audio comes a little after the video of its time: what was made before the pause
            // is recorded even if it comes after it.
            let paused = (self.paused || self.resuming) && packet.time >= self.paused_from;
            match &self.file {
                // Sound made while paused is not recorded.
                _ if self.paused && paused => {}
                Some(_) if !paused => self.write_file(false, &packet),
                // Resuming: kept for the keyframe the file goes on at.
                Some(_) => self.pending_audio.push_back(packet.clone()),
                None => {
                    self.pending_audio.push_back(packet.clone());
                    // Without a recording waiting for its keyframe, a second is plenty.
                    if self.path.is_none() || self.error.is_some() {
                        while self.pending_audio.front().is_some_and(|p| p.time < packet.time - TICKS_PER_SECOND) {
                            self.pending_audio.pop_front();
                        }
                    }
                }
            }
        }
    }

    /// The encoder failed: nothing more will be encoded, for this recording or any later one.
    pub fn record_error(&mut self, error: String) {
        self.error.get_or_insert_with(|| error.clone());
        self.encoder_error.get_or_insert(error);
    }

    /// Why the encoder failed, if it did: the whole session should be stopped.
    pub fn encoder_error(&self) -> Option<&str> {
        self.encoder_error.as_deref()
    }

    /// Why creating or writing the file failed, if it did.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Writes `packet` to the file, if there is one, with the time pauses took out removed.
    /// Audio from the last pause (coming late) is dropped: it would overlap what came after it. So
    /// is audio after the pause that its track already has sound for: the muxer would place it, and
    /// every later one, after that sound, late for the video.
    fn write_file(&mut self, video: bool, packet: &Packet) {
        let Some(file) = &self.file else { return };
        if !video && (self.paused_from..self.resumed_at).contains(&packet.time) {
            return;
        }
        let time = packet.time - self.skipped;
        if !video {
            let track = usize::from(packet.track);
            if self.audio_from.get(track).is_some_and(|&from| time <= from) {
                return;
            }
            if track >= self.audio_end.len() {
                self.audio_end.resize(track + 1, i64::MIN);
            }
            self.audio_end[track] = self.audio_end[track].max(time);
        }
        let result = if self.skipped == 0 {
            file.write(video, packet)
        } else {
            file.write(video, &Packet { time, ..packet.clone() })
        };
        match result {
            Ok(()) => self.file_bytes += packet.data.len() as u64,
            Err(e) => _ = self.error.get_or_insert(e),
        }
    }
}

/// A muxer whose video packets last until the next one, as a frame stays on screen until the next
/// is shown. Frames are skipped when the machine falls behind; with their own fixed durations
/// that time was lost (Media Foundation's fragments keep no start times) and the video ran ahead
/// of the audio. So each video packet is held until the next one comes.
struct Paced<M: Muxer> {
    muxer: M,
    held: Mutex<Option<Packet>>,
}

impl<M: Muxer> Paced<M> {
    fn create(path: &Path, video: &M::Format, audio: Option<&Audio<M::Format>>, start: i64) -> Result<Self, String> {
        Ok(Self {
            muxer: M::create(path, video, audio, start)?,
            held: Mutex::new(None),
        })
    }

    fn write(&self, video: bool, packet: &Packet) -> Result<(), String> {
        if !video {
            return self.muxer.write(false, packet);
        }
        let Some(previous) = self.held.lock().unwrap().replace(packet.clone()) else {
            return Ok(());
        };
        let gap = packet.time - previous.time;
        let duration = if gap > 0 { gap } else { previous.duration };
        self.muxer.write(true, &Packet { duration, ..previous })
    }

    /// Writes the last video packet, with its own duration (unless writing has failed already),
    /// and finishes the file.
    fn finish(self, failed: bool) -> Result<(), String> {
        let last = self.held.into_inner().unwrap().filter(|_| !failed);
        let written = last.map_or(Ok(()), |last| self.muxer.write(true, &last));
        let finished = self.muxer.finish();
        written.and(finished)
    }
}

/// A recording that was stopped, still to be written out.
pub struct PendingFile<M: Muxer> {
    path: PathBuf,
    file: Option<Paced<M>>,
    error: Option<String>,
}

impl<M: Muxer> PendingFile<M> {
    /// Finishes the file. After an error the file is finished too, so it keeps what was
    /// recorded until then, and the error says where it is.
    pub fn finish(self) -> Result<PathBuf, String> {
        let failed = self.error.is_some();
        let finished = self.file.map(|file| file.finish(failed));
        match (self.error, finished) {
            (None, Some(Ok(()))) => Ok(self.path),
            (None, None) => Err("no se codificó ningún fotograma".to_owned()),
            (Some(e), None) => Err(e),
            // Also when finishing it failed (a muxer that failed to write fails to finish too):
            // the file is there all the same.
            (Some(e), Some(_)) | (None, Some(Err(e))) => Err(kept_in(e, &self.path)),
        }
    }
}

/// `error`, saying that what was written until then is in the file at `path`.
fn kept_in(error: String, path: &Path) -> String {
    format!(
        "{} (lo grabado hasta entonces está en '{}')",
        error,
        crate::win::sys::display_path(path).display()
    )
}

#[cfg(test)]
mod tests {

    use super::*;

    fn packet(time: i64, key: bool) -> Packet {
        Packet {
            data: vec![0; 4].into(),
            time,
            duration: 0,
            key,
            track: 0,
        }
    }

    fn at(n: i64) -> Duration {
        Duration::from_nanos((n * (TICKS_PER_SECOND / 30) * 100) as u64)
    }

    /// Records the video packets written, as (time, duration).
    struct Timing(Arc<Mutex<Vec<(i64, i64)>>>);

    impl Muxer for Timing {
        type Format = Arc<Mutex<Vec<(i64, i64)>>>;

        fn create(_: &Path, video: &Self::Format, _: Option<&Audio<Self::Format>>, _: i64) -> Result<Self, String> {
            Ok(Self(video.clone()))
        }

        fn write(&self, video: bool, packet: &Packet) -> Result<(), String> {
            if video {
                self.0.lock().unwrap().push((packet.time, packet.duration));
            }
            Ok(())
        }

        fn finish(self) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn a_frame_lasts_until_the_next_one_when_frames_were_skipped() {
        // 30 fps, but the machine fell behind and frames 3 and 4 were never made: frame 2 is on
        // screen until frame 5. With 1/30 s each, the video lost that time and ran ahead of the audio.
        let step = TICKS_PER_SECOND / 30;
        let frames = [0, 1, 2, 5, 6];
        let expected = vec![(0, step), (step, step), (2 * step, 3 * step), (5 * step, step), (6 * step, step)];
        let video = |outputs: &mut Outputs<Timing>, written: &Arc<Mutex<Vec<(i64, i64)>>>| {
            for n in frames {
                outputs.video(
                    Packet {
                        duration: step,
                        ..packet(n * step, n == 0)
                    },
                    || Ok(written.clone()),
                );
            }
        };
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<Timing>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        video(&mut outputs, &written);
        outputs.take_file().unwrap().finish().unwrap();
        assert_eq!(*written.lock().unwrap(), expected, "recording");
    }

    #[test]
    fn el_corte_es_el_mismo_aunque_el_cierre_tarde() {
        let clock = Clock::new();
        clock.move_on(Duration::from_millis(200));
        clock.stop();
        let cut = clock.elapsed();
        assert!(cut >= Duration::from_millis(200));
        clock.move_on(Duration::from_secs(2));
        clock.stop();
        assert_eq!(clock.elapsed(), cut);
    }

    #[test]
    fn the_clock_leaves_out_a_sleep_of_the_computer() {
        let clock = Clock::new();
        let _ = clock.elapsed();
        // Windows' clock counts the time asleep: it jumps by it on waking up.
        clock.move_on(Duration::from_secs(600));
        assert!(clock.elapsed() < Duration::from_secs(1), "{:?}", clock.elapsed());
        // Time goes on from there.
        clock.move_on(Duration::from_millis(500));
        let after = clock.elapsed();
        assert!(after >= Duration::from_millis(500) && after < Duration::from_secs(1), "{after:?}");
    }

    /// Records what would be written, as (video, time relative to the file's start).
    struct FakeMuxer {
        start: i64,
        written: Arc<Mutex<Vec<(bool, i64)>>>,
    }

    impl Muxer for FakeMuxer {
        type Format = Arc<Mutex<Vec<(bool, i64)>>>;

        fn create(_: &Path, video: &Self::Format, _: Option<&Audio<Self::Format>>, start: i64) -> Result<Self, String> {
            Ok(Self {
                start,
                written: video.clone(),
            })
        }

        fn write(&self, video: bool, packet: &Packet) -> Result<(), String> {
            let time = packet.time - self.start;
            if time >= 0 {
                self.written.lock().unwrap().push((video, time));
            }
            Ok(())
        }

        fn finish(self) -> Result<(), String> {
            Ok(())
        }
    }

    /// What a `Broken` muxer was asked to do, and what fails.
    #[derive(Default)]
    struct Calls {
        creates: usize,
        finished: bool,
        fail_create: bool,
        fail_write: bool,
        /// Finishing fails, as it does for the real muxers after a failed write.
        fail_finish: bool,
    }

    /// A muxer whose file cannot be created or written, as set in its `Calls`.
    struct Broken(Arc<Mutex<Calls>>);

    impl Muxer for Broken {
        type Format = Arc<Mutex<Calls>>;

        fn create(_: &Path, calls: &Self::Format, _: Option<&Audio<Self::Format>>, _: i64) -> Result<Self, String> {
            let mut c = calls.lock().unwrap();
            c.creates += 1;
            if c.fail_create {
                Err("cannot create".into())
            } else {
                Ok(Self(calls.clone()))
            }
        }

        fn write(&self, _: bool, _: &Packet) -> Result<(), String> {
            if self.0.lock().unwrap().fail_write {
                Err("disk full".into())
            } else {
                Ok(())
            }
        }

        fn finish(self) -> Result<(), String> {
            let mut c = self.0.lock().unwrap();
            c.finished = true;
            if c.fail_finish { Err("cannot finish".into()) } else { Ok(()) }
        }
    }

    #[test]
    fn a_file_that_cannot_be_created_fails_the_recording_once() {
        let calls = Arc::new(Mutex::new(Calls {
            fail_create: true,
            ..Calls::default()
        }));
        let mut outputs = Outputs::<Broken>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        outputs.video(packet(0, true), || Ok(calls.clone()));
        assert!(outputs.failed(), "the app must hear of it while recording");
        // 10 s: a packet of each every 0.1 s, a keyframe every second.
        for n in 1..100 {
            outputs.audio(vec![packet(n * TICKS_PER_SECOND / 10, true)]);
            outputs.video(packet(n * TICKS_PER_SECOND / 10, n % 10 == 0), || unreachable!());
        }
        assert_eq!(calls.lock().unwrap().creates, 1, "not tried again at every keyframe");
        assert!(outputs.pending_audio.len() < 20, "audio is not kept for a file that will not come");
        assert!(outputs.take_file().unwrap().finish().is_err());
    }

    #[test]
    fn a_recording_that_fails_is_still_finished() {
        let calls = Arc::new(Mutex::new(Calls {
            fail_finish: true,
            ..Calls::default()
        }));
        let mut outputs = Outputs::<Broken>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        outputs.video(packet(0, true), || Ok(calls.clone()));
        assert!(!outputs.failed());
        calls.lock().unwrap().fail_write = true;
        outputs.video(packet(10, false), || unreachable!());
        assert!(outputs.failed());
        let error = outputs.take_file().unwrap().finish().unwrap_err();
        assert!(calls.lock().unwrap().finished, "the file keeps what was recorded until then");
        assert!(error.contains("disk full") && error.contains("rec.mp4"), "{error}");
    }

    #[test]
    fn audio_waiting_for_the_first_keyframe_reports_a_write_failure() {
        let calls = Arc::new(Mutex::new(Calls {
            fail_write: true,
            ..Calls::default()
        }));
        let mut outputs = Outputs::<Broken>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        outputs.audio(vec![packet(0, true)]);
        outputs.video(packet(0, true), || Ok(calls.clone()));
        // The first video packet is held until the next frame. Only the buffered audio has
        // reached the muxer, and its error must already stop the recording.
        assert!(outputs.failed(), "the buffered audio write failed without telling the app");
        // Even a transient failure must not be reported as a successful save later.
        calls.lock().unwrap().fail_write = false;
        let error = outputs.take_file().unwrap().finish().unwrap_err();
        assert!(error.contains("disk full") && error.contains("rec.mp4"), "{error}");
        assert!(calls.lock().unwrap().finished, "the partial file is still finalized");
    }

    #[test]
    fn a_recording_that_cannot_be_finished_says_where_it_is() {
        // Written whole, but it could not be made a regular MP4: it is there all the same.
        let calls = Arc::new(Mutex::new(Calls {
            fail_finish: true,
            ..Calls::default()
        }));
        let mut outputs = Outputs::<Broken>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        outputs.video(packet(0, true), || Ok(calls.clone()));
        outputs.video(packet(10, false), || unreachable!());
        assert!(!outputs.failed());
        let error = outputs.take_file().unwrap().finish().unwrap_err();
        assert!(error.contains("cannot finish") && error.contains("rec.mp4"), "{error}");
    }

    #[test]
    fn a_recording_starts_at_the_next_keyframe_with_the_audio_since_then() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        // Running for the encoder before the recording is asked for.
        outputs.video(packet(0, true), || Ok(written.clone()));
        outputs.audio(vec![packet(5, true)]);
        outputs.start_file(PathBuf::from("rec.mp4"));
        assert!(outputs.take_keyframe_request(), "a new recording must ask for a keyframe");
        assert!(!outputs.take_keyframe_request(), "the request is taken once");
        outputs.audio(vec![packet(15, true)]);
        outputs.video(packet(10, false), || unreachable!());
        outputs.video(packet(20, true), || unreachable!());
        outputs.audio(vec![packet(25, true)]);
        let file = outputs.take_file().expect("a recording was started");
        assert_eq!(file.finish().unwrap(), PathBuf::from("rec.mp4"));
        // Nothing before the keyframe at 20 reaches the file (the audio at 5 and 15 is older);
        // the rest is written relative to it (the frame once the next one, or the end, comes).
        assert_eq!(*written.lock().unwrap(), vec![(false, 5), (true, 0)]);
    }

    #[test]
    fn the_file_size_counts_what_reaches_the_file() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.video(packet(0, true), || Ok(written.clone()));
        outputs.start_file(PathBuf::from("rec.mp4"));
        outputs.video(packet(10, false), || unreachable!());
        assert_eq!(outputs.file_bytes(), 0, "nothing before the keyframe is in the file");
        outputs.video(packet(20, true), || unreachable!());
        outputs.audio(vec![packet(25, true)]);
        assert_eq!(outputs.file_bytes(), 8);
        outputs.take_file().unwrap().finish().unwrap();
        outputs.start_file(PathBuf::from("next.mp4"));
        assert_eq!(outputs.file_bytes(), 0, "a new recording starts from nothing");
    }

    #[test]
    fn a_recording_without_frames_is_an_error() {
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        assert!(outputs.take_file().unwrap().finish().is_err());
        assert!(outputs.take_file().is_none(), "the file is handed out once");
    }

    /// 30 fps video (a keyframe every 2 s, or when asked for) and audio every 1/30 s, from `from`
    /// to `to` seconds, given to `outputs`.
    fn feed(outputs: &mut Outputs<FakeMuxer>, written: &Arc<Mutex<Vec<(bool, i64)>>>, from: i64, to: i64) {
        let step = TICKS_PER_SECOND / 30;
        for n in from * 30..to * 30 {
            outputs.audio(vec![Packet {
                duration: step,
                ..packet(n * step, true)
            }]);
            let key = n % 60 == 0 || outputs.take_keyframe_request();
            outputs.video(
                Packet {
                    duration: step,
                    ..packet(n * step, key)
                },
                || Ok(written.clone()),
            );
        }
    }

    #[test]
    fn audio_made_before_a_pause_and_coming_after_it_is_recorded() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        let step = TICKS_PER_SECOND / 30;
        outputs.video(
            Packet {
                duration: step,
                ..packet(0, true)
            },
            || Ok(written.clone()),
        );
        outputs.video(
            Packet {
                duration: step,
                ..packet(step, false)
            },
            || unreachable!(),
        );
        outputs.set_file_paused(true, Duration::ZERO);
        // Made before the video stopped, and after.
        outputs.audio(vec![packet(step, true), packet(2 * step, true)]);
        outputs.set_file_paused(false, Duration::ZERO);
        // Late, from the pause, and then the file goes on.
        outputs.audio(vec![packet(3 * step, true)]);
        outputs.video(
            Packet {
                duration: step,
                ..packet(10 * step, true)
            },
            || unreachable!(),
        );
        outputs.audio(vec![packet(5 * step, true), packet(10 * step, true)]);
        let audio: Vec<i64> = written.lock().unwrap().iter().filter(|(v, _)| !*v).map(|(_, t)| *t).collect();
        assert_eq!(audio, [step, 2 * step], "before the pause, and where the file goes on");
    }

    #[test]
    fn a_pause_while_the_encoder_is_behind_does_not_delay_the_sound() {
        // The encoder is 8 frames behind at the pause, so the file already holds sound from after
        // its last frame; at the resume it has caught up, and the file goes on at that frame.
        let step = TICKS_PER_SECOND / 30;
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        let audio = |outputs: &mut Outputs<FakeMuxer>, n: i64| outputs.audio(vec![packet(n * step, true)]);
        let video = |outputs: &mut Outputs<FakeMuxer>, n: i64, key| {
            outputs.video(
                Packet {
                    duration: step,
                    ..packet(n * step, key)
                },
                || Ok(written.clone()),
            )
        };
        for n in 0..30 {
            audio(&mut outputs, n);
            if n >= 8 {
                video(&mut outputs, n - 8, n == 8);
            }
        }
        // The file's video ends at frame 22 and its sound at 30.
        outputs.set_file_paused(true, at(30));
        outputs.set_file_paused(false, at(30));
        for n in 60..90 {
            audio(&mut outputs, n);
            video(&mut outputs, n, n == 60);
        }
        let times: Vec<i64> = written
            .lock()
            .unwrap()
            .iter()
            .filter(|(v, _)| !*v)
            .map(|(_, t)| *t / step)
            .collect();
        // Each once and in order: a muxer places a sound that overlaps the one before after it,
        // and every later one with it.
        assert_eq!(times, (0..52).collect::<Vec<_>>());
    }

    #[test]
    fn a_pause_only_skips_sound_already_written_on_that_track() {
        let step = TICKS_PER_SECOND / 30;
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.set_audio_format(Some(Audio {
            format: written.clone(),
            tracks: 3,
        }));
        outputs.start_file(PathBuf::from("rec.mp4"));
        let audio = |track, n| Packet {
            track,
            duration: step,
            ..packet(n * step, true)
        };
        outputs.video(
            Packet {
                duration: step,
                ..packet(0, true)
            },
            || Ok(written.clone()),
        );
        outputs.audio(vec![audio(0, 0), audio(1, 0), audio(2, 0)]);
        // Only the first track got ahead of the video before the pause.
        outputs.audio(vec![audio(0, 1)]);
        outputs.set_file_paused(true, at(2));
        outputs.audio(vec![audio(1, 1), audio(2, 1)]);
        outputs.set_file_paused(false, at(10));
        outputs.video(
            Packet {
                duration: step,
                ..packet(10 * step, true)
            },
            || unreachable!(),
        );
        outputs.audio(vec![audio(0, 10), audio(1, 10), audio(2, 10)]);
        let times: Vec<i64> = written
            .lock()
            .unwrap()
            .iter()
            .filter(|(v, _)| !*v)
            .map(|(_, t)| *t / step)
            .collect();
        assert_eq!(times, [0, 0, 0, 1, 1, 1]);
    }

    #[test]
    fn a_pause_right_after_the_first_frame_does_not_delay_the_sound() {
        // The encoder takes 10 frames' time to make the first, whose sound waits for it.
        let step = TICKS_PER_SECOND / 30;
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        outputs.audio((0..10).map(|n| packet(n * step, true)).collect());
        let video = |outputs: &mut Outputs<FakeMuxer>, n: i64, key| {
            outputs.video(
                Packet {
                    duration: step,
                    ..packet(n * step, key)
                },
                || Ok(written.clone()),
            )
        };
        video(&mut outputs, 0, true);
        outputs.set_file_paused(true, at(30));
        outputs.set_file_paused(false, at(30));
        for n in 60..90 {
            outputs.audio(vec![packet(n * step, true)]);
            video(&mut outputs, n, n == 60);
        }
        let times: Vec<i64> = written
            .lock()
            .unwrap()
            .iter()
            .filter(|(v, _)| !*v)
            .map(|(_, t)| *t / step)
            .collect();
        // Each once and in order, as above.
        assert_eq!(times, (0..31).collect::<Vec<_>>());
    }

    #[test]
    fn a_pause_is_left_out_of_the_file() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        feed(&mut outputs, &written, 0, 2);
        outputs.set_file_paused(true, at(60));
        assert!(outputs.file_paused());
        feed(&mut outputs, &written, 2, 5);
        let frames = |n: i64| Duration::from_nanos((n * (TICKS_PER_SECOND / 30) * 100) as u64);
        assert_eq!(outputs.recorded(), frames(60), "the timer stops while paused");
        // At 5 s, between keyframes: the file goes on at the one asked for.
        outputs.set_file_paused(false, at(150));
        feed(&mut outputs, &written, 5, 7);
        assert_eq!(outputs.recorded(), frames(120));
        outputs.take_file().unwrap().finish().unwrap();
        let written = written.lock().unwrap();
        let video: Vec<i64> = written.iter().filter(|(v, _)| *v).map(|(_, t)| *t).collect();
        let audio: Vec<i64> = written.iter().filter(|(v, _)| !*v).map(|(_, t)| *t).collect();
        // 4 s of frames, one after the other with no gap where the pause was, in both streams.
        let step = TICKS_PER_SECOND / 30;
        assert_eq!(video, (0..120).map(|n| n * step).collect::<Vec<_>>());
        assert!(audio.windows(2).all(|w| w[1] - w[0] == step), "a gap or overlap in the audio");
        assert!(*audio.last().unwrap() >= 119 * step - step);
    }

    #[test]
    fn an_encoder_that_failed_fails_every_later_recording() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        feed(&mut outputs, &written, 0, 1);
        outputs.record_error("the GPU could not convert the picture".into());
        assert!(outputs.encoder_error().is_some(), "the encoder alone must hear of it too");
        // No frame will come: a recording started now must say why, not 'no frame was encoded'.
        outputs.start_file(PathBuf::from("rec.mp4"));
        assert!(outputs.failed());
        let error = outputs.take_file().unwrap().finish().unwrap_err();
        assert!(error.contains("GPU"), "{error}");
    }

    #[test]
    fn nothing_shown_during_a_pause_is_recorded_when_the_encoder_is_behind() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        let step = TICKS_PER_SECOND / 30;
        // The encoder hands each frame over 4 frames late, so the request reaches it 4 frames
        // before the one it is made at, and it makes a keyframe every 60 frames anyway.
        let mut asked = Vec::new();
        for now in 0..100i64 {
            match now {
                30 => outputs.set_file_paused(true, at(now)),
                64 => outputs.set_file_paused(false, at(now)),
                _ => {}
            }
            let n = now - 4;
            if n < 0 {
                continue;
            }
            if outputs.take_keyframe_request() {
                asked.push(n);
            }
            let key = n % 60 == 0 || asked.last() == Some(&n);
            outputs.audio(vec![Packet {
                duration: step,
                ..packet(now * step, true)
            }]);
            outputs.video(
                Packet {
                    duration: step,
                    ..packet(n * step, key)
                },
                || Ok(written.clone()),
            );
        }
        // Up to the pause, then from the resume on: frame 64, where frame 60 is a keyframe too.
        assert_eq!((outputs.paused_from / step, outputs.resumed_at / step), (26, 64));
        // Paused and resumed before its first frame: that is not one from the pause either.
        outputs.start_file(PathBuf::from("rec.mp4"));
        outputs.set_file_paused(true, at(100));
        outputs.set_file_paused(false, at(130));
        for n in [120, 130] {
            outputs.video(
                Packet {
                    duration: step,
                    ..packet(n * step, true)
                },
                || unreachable!(),
            );
        }
        assert_eq!(outputs.file_start / step, 130);
    }

    #[test]
    fn pausing_again_before_the_file_goes_on_takes_the_pause_out_once() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut outputs = Outputs::<FakeMuxer>::default();
        outputs.start_file(PathBuf::from("rec.mp4"));
        feed(&mut outputs, &written, 0, 2);
        outputs.set_file_paused(true, at(60));
        feed(&mut outputs, &written, 2, 5);
        // Resumed and paused again before the keyframe the file would go on at.
        outputs.set_file_paused(false, at(150));
        outputs.set_file_paused(true, at(150));
        feed(&mut outputs, &written, 5, 8);
        let frames = |n: i64| Duration::from_nanos((n * (TICKS_PER_SECOND / 30) * 100) as u64);
        assert_eq!(outputs.recorded(), frames(60), "still 2 s while paused");
        outputs.set_file_paused(false, at(240));
        feed(&mut outputs, &written, 8, 10);
        assert_eq!(outputs.recorded(), frames(120));
        outputs.take_file().unwrap().finish().unwrap();
        let step = TICKS_PER_SECOND / 30;
        let video: Vec<i64> = written.lock().unwrap().iter().filter(|(v, _)| *v).map(|(_, t)| *t).collect();
        assert_eq!(video, (0..120).map(|n| n * step).collect::<Vec<_>>());
    }
}
