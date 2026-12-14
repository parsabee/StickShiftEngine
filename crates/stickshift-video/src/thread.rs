// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! [`VideoThread`]: a [`VideoWriter`] on a thread of its own.

use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

use stickshift_perf::trace;
use stickshift_tasks::{set_current_thread_priority, Priority};

use crate::{check_size, VideoError, VideoSummary, VideoWriter};

/// How many frames wait for a [`VideoThread`] at most, besides the one it is
/// writing. A recording at 60 frames a second can run 50 ms ahead of the
/// encoder before a frame is dropped.
pub const QUEUE_FRAMES: usize = 3;

/// A frame on its way to the writer's thread.
struct Frame {
    bgra8: Vec<u8>,
    seconds: f64,
}

/// A [`VideoWriter`] on a thread of its own (named `ss-video`, at background
/// priority). See the [crate docs](crate#a-thread-of-its-own).
///
/// Frames are handed over with [`try_send`](Self::try_send), which never
/// waits: when [`QUEUE_FRAMES`] are already waiting, the frame is dropped and
/// counted, as [`VideoWriter::append`] drops one the encoder is not ready for.
/// Each frame's pixel buffer comes back from [`take_spare`](Self::take_spare)
/// once it is written, so the next frame can be copied into it.
///
/// Errors arrive late: the movie is started on the thread, so a path that
/// cannot be written to shows up as the error of a later
/// [`try_send`](Self::try_send) and of [`finish`](Self::finish).
///
/// Dropped without [`finish`](Self::finish), the thread still writes what it
/// was handed and finishes the movie, but nothing waits for it: a process
/// that exits first leaves an unplayable file.
pub struct VideoThread {
    frames: SyncSender<Frame>,
    spares: Receiver<Vec<u8>>,
    /// Buffers of frames the queue had no room for.
    kept: Vec<Vec<u8>>,
    /// Why the thread stopped, once it has failed.
    failed: Arc<OnceLock<VideoError>>,
    thread: JoinHandle<Result<VideoSummary, VideoError>>,
    width: u32,
    height: u32,
    /// Frames dropped for want of room in the queue.
    dropped: u64,
}

impl std::fmt::Debug for VideoThread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoThread")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("dropped", &self.dropped)
            .finish_non_exhaustive()
    }
}

/// `VideoThread` must stay `Send`: that is what it is for.
const _: fn() = || {
    fn send<T: Send>() {}
    send::<VideoThread>();
};

impl VideoThread {
    /// Start a movie `width` × `height` pixels at `path` on a thread of its
    /// own, replacing any file there, as [`VideoWriter::create`] does.
    ///
    /// # Errors
    ///
    /// [`VideoError::BadSize`] for a size the encoder cannot take, and
    /// [`VideoError::Create`] if the thread cannot be started. Anything
    /// [`VideoWriter::create`] fails with on the thread comes back from the
    /// next [`try_send`](Self::try_send) and from [`finish`](Self::finish).
    pub fn spawn(path: impl AsRef<Path>, width: u32, height: u32) -> Result<Self, VideoError> {
        check_size(width, height)?;
        let path = path.as_ref().to_path_buf();
        Self::start(width, height, move || {
            VideoWriter::create(path, width, height)
        })
    }

    /// Start the thread with the sink `open` makes there.
    fn start<S: Sink>(
        width: u32,
        height: u32,
        open: impl FnOnce() -> Result<S, VideoError> + Send + 'static,
    ) -> Result<Self, VideoError> {
        let (frames, queue) = mpsc::sync_channel(QUEUE_FRAMES);
        let (spare, spares) = mpsc::channel();
        let failed = Arc::new(OnceLock::new());
        let failure = Arc::clone(&failed);
        let thread = std::thread::Builder::new()
            .name("ss-video".into())
            .spawn(move || {
                set_current_thread_priority(Priority::Background);
                let result = run(open, &queue, &spare);
                if let Err(e) = &result {
                    let _ = failure.set(e.clone());
                }
                // The queue closes only now, so a sender that finds it closed
                // finds the reason too.
                drop(queue);
                result
            })
            .map_err(|e| VideoError::Create(format!("no thread for the writer: {e}")))?;
        Ok(Self {
            frames,
            spares,
            kept: Vec::new(),
            failed,
            thread,
            width,
            height,
            dropped: 0,
        })
    }

    /// Hand over one frame, shown `seconds` into the movie: `width * height *
    /// 4` bytes of BGRA8, rows top first. Never waits. Returns whether it was
    /// queued; when the queue is full it is dropped and counted, and its buffer
    /// kept for [`take_spare`](Self::take_spare).
    ///
    /// # Errors
    ///
    /// [`VideoError::BadFrame`] for pixels of the wrong size (the movie goes
    /// on), and once the thread has failed, why it did (the movie is lost).
    pub fn try_send(&mut self, bgra8: Vec<u8>, seconds: f64) -> Result<bool, VideoError> {
        self.check(&bgra8)?;
        match self.frames.try_send(Frame { bgra8, seconds }) {
            Ok(()) => Ok(true),
            Err(TrySendError::Full(frame)) => {
                self.dropped += 1;
                if self.kept.len() < QUEUE_FRAMES {
                    self.kept.push(frame.bgra8);
                }
                Ok(false)
            }
            Err(TrySendError::Disconnected(_)) => Err(self.failure()),
        }
    }

    /// Hand over one frame as [`try_send`](Self::try_send) does, but wait for
    /// room in the queue rather than drop it: for the last frames of a
    /// recording, which nothing comes after.
    ///
    /// # Errors
    ///
    /// As [`try_send`](Self::try_send).
    pub fn send(&mut self, bgra8: Vec<u8>, seconds: f64) -> Result<(), VideoError> {
        self.check(&bgra8)?;
        self.frames
            .send(Frame { bgra8, seconds })
            .map_err(|_| self.failure())
    }

    /// A pixel buffer the thread is done with, or one the queue had no room
    /// for, to copy a later frame into. Never waits.
    pub fn take_spare(&mut self) -> Option<Vec<u8>> {
        self.kept.pop().or_else(|| self.spares.try_recv().ok())
    }

    /// The movie's size in pixels.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Finish the movie: wait for the thread to write every frame handed
    /// over and close the file, as [`VideoWriter::finish`] does. The summary's
    /// [`dropped`](VideoSummary::dropped) counts the frames the queue had no
    /// room for, too.
    ///
    /// # Errors
    ///
    /// Why the movie could not be written or finished.
    pub fn finish(self) -> Result<VideoSummary, VideoError> {
        let Self {
            frames,
            thread,
            dropped,
            ..
        } = self;
        drop(frames);
        match thread.join() {
            Ok(Ok(mut summary)) => {
                summary.dropped += dropped;
                Ok(summary)
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err(VideoError::Finish("the writer's thread panicked".into())),
        }
    }

    /// Whether `bgra8` can be sent: the thread has not failed, and it is one
    /// frame's worth of pixels.
    fn check(&self, bgra8: &[u8]) -> Result<(), VideoError> {
        if let Some(e) = self.failed.get() {
            return Err(e.clone());
        }
        let expected = self.width as usize * self.height as usize * 4;
        if bgra8.len() == expected {
            Ok(())
        } else {
            Err(VideoError::BadFrame {
                expected,
                got: bgra8.len(),
            })
        }
    }

    /// Why the thread stopped.
    fn failure(&self) -> VideoError {
        self.failed
            .get()
            .cloned()
            .unwrap_or_else(|| VideoError::Write("the writer's thread stopped".into()))
    }
}

/// Where the thread writes frames: a [`VideoWriter`], or a stand-in in tests.
trait Sink {
    fn append(&mut self, bgra8: &[u8], seconds: f64) -> Result<bool, VideoError>;
    fn finish(self) -> Result<VideoSummary, VideoError>;
}

impl Sink for VideoWriter {
    fn append(&mut self, bgra8: &[u8], seconds: f64) -> Result<bool, VideoError> {
        VideoWriter::append(self, bgra8, seconds)
    }

    fn finish(self) -> Result<VideoSummary, VideoError> {
        VideoWriter::finish(self)
    }
}

/// The thread's work: open the sink, write each frame as it comes and hand its
/// buffer back, and finish once the queue closes.
fn run<S: Sink>(
    open: impl FnOnce() -> Result<S, VideoError>,
    queue: &Receiver<Frame>,
    spares: &Sender<Vec<u8>>,
) -> Result<VideoSummary, VideoError> {
    let mut sink = open()?;
    for Frame { bgra8, seconds } in queue {
        {
            let _span = trace::span("video frame");
            sink.append(&bgra8, seconds)?;
        }
        // Whoever sent it may be gone; then the buffer just goes.
        let _ = spares.send(bgra8);
    }
    let _span = trace::span("video finish");
    sink.finish()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::*;

    /// A sink that tells the test when it takes a frame, waits for the test's
    /// go-ahead before writing it, and fails at the frame given.
    struct Gated {
        took: Sender<()>,
        go: Receiver<()>,
        written: Arc<Mutex<Vec<f64>>>,
        fail_at: Option<usize>,
    }

    impl Sink for Gated {
        fn append(&mut self, _: &[u8], seconds: f64) -> Result<bool, VideoError> {
            let _ = self.took.send(());
            // A closed go-ahead lets every frame through.
            let _ = self.go.recv();
            let mut written = self.written.lock().unwrap();
            if self.fail_at == Some(written.len()) {
                return Err(VideoError::Write("the disk is full".into()));
            }
            written.push(seconds);
            Ok(true)
        }

        fn finish(self) -> Result<VideoSummary, VideoError> {
            let written = self.written.lock().unwrap();
            Ok(VideoSummary {
                path: PathBuf::from("gated.mp4"),
                width: 16,
                height: 16,
                frames: written.len() as u64,
                dropped: 0,
                seconds: written.last().copied().unwrap_or(0.0),
            })
        }
    }

    /// A gated thread for 16 × 16 frames: the thread, what tells the test a
    /// frame was taken, the go-ahead, and what was written.
    struct Rig {
        thread: VideoThread,
        took: Receiver<()>,
        go: Sender<()>,
        written: Arc<Mutex<Vec<f64>>>,
    }

    fn rig(fail_at: Option<usize>) -> Rig {
        let (took_tx, took) = mpsc::channel();
        let (go, go_rx) = mpsc::channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let sink_written = Arc::clone(&written);
        let thread = VideoThread::start(16, 16, move || {
            Ok(Gated {
                took: took_tx,
                go: go_rx,
                written: sink_written,
                fail_at,
            })
        })
        .unwrap();
        Rig {
            thread,
            took,
            go,
            written,
        }
    }

    fn pixels() -> Vec<u8> {
        vec![0; 16 * 16 * 4]
    }

    /// Wait (up to a few seconds) for `ready` to hold.
    fn eventually(mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready() {
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_full_queue_drops_the_frame_and_keeps_its_buffer() {
        let mut r = rig(None);
        // The thread takes the first frame and holds it; the queue then holds
        // QUEUE_FRAMES more, and the one after finds no room.
        assert_eq!(r.thread.try_send(pixels(), 0.0), Ok(true));
        r.took.recv().unwrap();
        for n in 1..=QUEUE_FRAMES {
            assert_eq!(r.thread.try_send(pixels(), n as f64), Ok(true));
        }
        assert_eq!(r.thread.try_send(pixels(), 9.0), Ok(false));
        assert!(
            r.thread.take_spare().is_some(),
            "the dropped frame's buffer"
        );
        assert!(r.thread.take_spare().is_none(), "nothing written yet");

        drop(r.go);
        let summary = r.thread.finish().unwrap();
        assert_eq!(summary.frames, 1 + QUEUE_FRAMES as u64);
        assert_eq!(summary.dropped, 1, "the frame with no room");
        let written = r.written.lock().unwrap().clone();
        assert_eq!(written, [0.0, 1.0, 2.0, 3.0][..=QUEUE_FRAMES], "in order");
    }

    #[test]
    fn each_buffer_comes_back_once_written() {
        let mut r = rig(None);
        drop(r.go);
        let sent: Vec<*const u8> = (0..3)
            .map(|n| {
                let buffer = pixels();
                let at = buffer.as_ptr();
                r.thread.send(buffer, f64::from(n)).unwrap();
                at
            })
            .collect();
        let mut back = Vec::new();
        eventually(|| {
            back.extend(std::iter::from_fn(|| r.thread.take_spare()));
            back.len() == 3
        });
        let back: Vec<*const u8> = back.iter().map(|b| b.as_ptr()).collect();
        assert_eq!(back, sent, "the same buffers, in the order sent");
        drop(r.took);
        assert_eq!(r.thread.finish().unwrap().frames, 3);
    }

    #[test]
    fn a_failure_on_the_thread_reaches_the_sender_and_finish() {
        let mut r = rig(Some(1));
        drop(r.go);
        assert_eq!(r.thread.try_send(pixels(), 0.0), Ok(true));
        assert_eq!(r.thread.try_send(pixels(), 1.0), Ok(true));
        let full = VideoError::Write("the disk is full".into());
        eventually(|| r.thread.try_send(pixels(), 2.0) == Err(full.clone()));
        assert_eq!(r.thread.send(pixels(), 3.0), Err(full.clone()));
        assert_eq!(r.thread.finish(), Err(full));
        assert_eq!(*r.written.lock().unwrap(), [0.0]);
    }

    #[test]
    fn a_movie_that_cannot_start_says_why() {
        let mut thread =
            VideoThread::start::<Gated>(16, 16, || Err(VideoError::Unsupported)).unwrap();
        eventually(|| thread.try_send(pixels(), 0.0) == Err(VideoError::Unsupported));
        assert_eq!(thread.finish(), Err(VideoError::Unsupported));
    }

    #[test]
    fn a_frame_of_the_wrong_size_is_refused_and_the_movie_goes_on() {
        let mut r = rig(None);
        drop(r.go);
        assert_eq!(
            r.thread.try_send(vec![0; 16], 0.0),
            Err(VideoError::BadFrame {
                expected: 1024,
                got: 16
            })
        );
        assert_eq!(r.thread.try_send(pixels(), 0.0), Ok(true));
        drop(r.took);
        assert_eq!(r.thread.finish().unwrap().frames, 1);
    }

    #[test]
    fn a_size_an_encoder_cannot_take_is_refused_at_once() {
        assert_eq!(
            VideoThread::spawn("unused.mp4", 17, 16).err(),
            Some(VideoError::BadSize {
                width: 17,
                height: 16
            })
        );
    }

    #[test]
    fn the_thread_is_named_for_traces() {
        let mut thread = VideoThread::start::<Gated>(16, 16, || {
            assert_eq!(std::thread::current().name(), Some("ss-video"));
            Err(VideoError::Unsupported)
        })
        .unwrap();
        eventually(|| thread.try_send(pixels(), 0.0).is_err());
        // A panic in the check would have made this a different error.
        assert_eq!(thread.finish(), Err(VideoError::Unsupported));
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn frames_written_on_the_thread_are_a_playable_movie() {
        let dir =
            std::env::temp_dir().join(format!("stickshift-video-thread-{}", std::process::id()));
        let path = dir.join("movie.mp4");
        let (width, height) = (320, 240);
        let mut thread = VideoThread::spawn(&path, width, height).expect("a thread");
        for n in 0..30u32 {
            let shade = (n * 8) as u8;
            let pixels = [shade, 128, 255 - shade, 255].repeat((width * height) as usize);
            thread.send(pixels, f64::from(n) / 30.0).expect("a frame");
        }
        let summary = thread.finish().expect("finished");
        assert_eq!((summary.width, summary.height), (width, height));
        // The encoder drops a frame it is not ready for in time (a CI runner's
        // is slow), so: every frame accounted for, and some written.
        assert_eq!(summary.frames + summary.dropped, 30, "{summary:?}");
        assert!(summary.frames >= 1, "{summary:?}");
        let movie = std::fs::read(&path).expect("the movie");
        assert_eq!(&movie[4..8], b"ftyp");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
