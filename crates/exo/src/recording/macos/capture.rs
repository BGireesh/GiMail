//! A display, the computer's audio and the microphone, from ScreenCaptureKit into an `AVAssetWriter`.
//!
//! [`Capture`] is the app's [`Engine`]. Each recording is a [`Session`]: one `SCStream` whose
//! screen, audio and microphone outputs arrive on the session's serial queue, and one
//! `AVAssetWriter` with an HEVC track and two AAC tracks that is touched only on that queue.
//! Starting asks macOS for its permissions and its displays without holding up the main thread,
//! and says how it went through the events [`Engine::poll`] drains.
//!
//! The movie's time starts at the first whole frame of the screen, and sound from before it is
//! dropped. However a recording ends (it was stopped, the stream stopped by itself, a sound never
//! came, the writer failed), it ends once, with the movie closed before [`EngineEvent::Ended`] is
//! reported.
//!
//! ScreenCaptureKit only sends a frame when the screen changes, so the last frame is written once
//! more as the movie is closed, at the latest time anything came. A recording that ends on a still
//! screen then has a picture for as long as it has sound.
//!
//! What happens on the way is noted in the recording's [`Telemetry`], a file beside the movie for
//! finding out later what the hardware did. Recording doesn't depend on it: every `note` call,
//! and the counting and the reading of audio devices that only feed those calls, can go when the
//! telemetry does.

use std::{
    ffi::c_void,
    path::{Path, PathBuf},
    ptr,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant},
};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained, DispatchTime};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, Message, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_app_kit::NSScreen;
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterInputPixelBufferAdaptor, AVAssetWriterStatus,
    AVFileTypeQuickTimeMovie, AVMediaTypeAudio, AVMediaTypeVideo, AVVideoAverageBitRateKey,
    AVVideoCodecKey, AVVideoCodecTypeHEVC, AVVideoCompressionPropertiesKey,
    AVVideoExpectedSourceFrameRateKey, AVVideoHeightKey, AVVideoMaxKeyFrameIntervalKey,
    AVVideoWidthKey,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{
    CMAudioFormatDescriptionGetStreamBasicDescription, CMSampleBuffer, CMTime, CMTimeFlags,
    CMVideoFormatDescriptionGetDimensions,
};
use objc2_core_video::CVPixelBuffer;
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSProcessInfo, NSString,
    NSURL, ns_string,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamErrorCode, SCStreamErrorDomain, SCStreamFrameInfoStatus,
    SCStreamOutput, SCStreamOutputType,
};
use serde_json::{Value, json};

use super::permissions;
use crate::recording::{
    Display, Encoding, Engine, EngineEvent, Failure, Start, telemetry::Telemetry,
};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    /// The `CGDirectDisplayID` of the display with the menu bar.
    fn CGMainDisplayID() -> u32;
}

/// CoreAudio's `AudioObjectPropertyAddress`: which property of an audio object is meant.
#[repr(C)]
struct AudioAddress {
    /// The property, an `AudioObjectPropertySelector`.
    selector: u32,
    /// The side of the object it's read for, an `AudioObjectPropertyScope`.
    scope: u32,
    /// The channel it's read for, an `AudioObjectPropertyElement`.
    element: u32,
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    /// Reads the property of the audio object `object` (an `AudioObjectID`) that `address` names
    /// into the `size` bytes at `data`, and sets `size` to the bytes written. No property read
    /// here takes a qualifier. Returns an `OSStatus`, zero when the property was read.
    fn AudioObjectGetPropertyData(
        object: u32,
        address: *const AudioAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> i32;
}

/// `kAudioObjectSystemObject`, the audio object that knows the default devices.
const AUDIO_SYSTEM: u32 = 1;
/// `kAudioHardwarePropertyDefaultInputDevice`: the `AudioObjectID` of the default microphone.
const DEFAULT_INPUT: u32 = u32::from_be_bytes(*b"dIn ");
/// `kAudioHardwarePropertyDefaultOutputDevice`: the `AudioObjectID` of the default speakers.
const DEFAULT_OUTPUT: u32 = u32::from_be_bytes(*b"dOut");
/// `kAudioObjectPropertyName`: an audio object's name, a `CFStringRef` the reader owns.
const AUDIO_NAME: u32 = u32::from_be_bytes(*b"lnam");
/// `kAudioDevicePropertyNominalSampleRate`: a device's samples a second, a `Float64`.
const AUDIO_RATE: u32 = u32::from_be_bytes(*b"nsrt");
/// `kAudioDevicePropertyTransportType`: how a device is connected, a `UInt32` four-char code
/// (`bltn` built in, `blue` Bluetooth, `usb `, `virt` virtual, and so on).
const AUDIO_TRANSPORT: u32 = u32::from_be_bytes(*b"tran");
/// `kAudioObjectPropertyScopeGlobal`.
const AUDIO_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
/// `kAudioObjectPropertyElementMain`.
const AUDIO_MAIN: u32 = 0;

#[link(name = "AVFAudio", kind = "framework")]
unsafe extern "C" {
    /// The audio setting for the format, a `kAudioFormat…` code.
    #[link_name = "AVFormatIDKey"]
    static FORMAT_KEY: &'static NSString;
    /// The audio setting for the samples a second.
    #[link_name = "AVSampleRateKey"]
    static SAMPLE_RATE_KEY: &'static NSString;
    /// The audio setting for the number of channels.
    #[link_name = "AVNumberOfChannelsKey"]
    static CHANNELS_KEY: &'static NSString;
    /// The audio setting for the encoder's bits a second.
    #[link_name = "AVEncoderBitRateKey"]
    static BIT_RATE_KEY: &'static NSString;
}

/// `kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange`, the encoder's own pixel format.
const PIXEL_FORMAT: u32 = u32::from_be_bytes(*b"420v");
/// `kAudioFormatMPEG4AAC`.
const AAC: u32 = u32::from_be_bytes(*b"aac ");
/// Samples a second, in both audio tracks and asked of the stream.
const SAMPLE_RATE: u32 = 48_000;
/// The computer's audio is stereo.
const COMPUTER_CHANNELS: u32 = 2;
/// The microphone is mono.
const MICROPHONE_CHANNELS: u32 = 1;
/// What the telemetry calls the screen's track.
const SCREEN: &str = "screen";
/// What the telemetry calls the computer's audio track.
const COMPUTER: &str = "computer_audio";
/// What the telemetry calls the microphone's track.
const MICROPHONE: &str = "microphone";
/// Frames the stream keeps for a writer that falls behind.
const QUEUE_DEPTH: isize = 6;
/// The most frames between two key frames.
const KEY_FRAME_INTERVAL: u32 = 300;
/// The movie is written in fragments this many seconds long, so a crash loses at most the last.
const FRAGMENT_SECONDS: i64 = 10;
/// How long each sound has to arrive after a recording starts.
const SILENCE: Duration = Duration::from_secs(5);
/// How long quitting waits for the movie to be closed.
const QUIT_WAIT: Duration = Duration::from_secs(5);
/// How often a recording's counts are noted in its telemetry.
const STATS_EVERY: Duration = Duration::from_secs(10);
/// How many changes of a track's format are noted in the telemetry. A track that changes more
/// often than that is only counted, so the notes never slow the recording down.
const FORMAT_CHANGES_NOTED: u32 = 100;

/// The engine that records a display with ScreenCaptureKit.
pub(crate) struct Capture {
    /// What has happened since the last [`Engine::poll`].
    events: Arc<Mutex<Vec<EngineEvent>>>,
    /// Called after each event is queued, from any thread.
    wake: Arc<dyn Fn() + Send + Sync>,
    /// The recording asked for last, under way or over.
    session: Option<Arc<Session>>,
}

impl Capture {
    /// An engine that calls `wake` after every event it queues. `wake` is called off the main
    /// thread.
    pub(crate) fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            events: Arc::default(),
            wake,
            session: None,
        }
    }
}

impl Engine for Capture {
    /// The screens AppKit lists, the one with the menu bar first.
    fn displays(&self) -> Vec<Display> {
        let Some(mtm) = MainThreadMarker::new() else {
            return Vec::new();
        };
        NSScreen::screens(mtm)
            .to_vec()
            .iter()
            .enumerate()
            .filter_map(|(index, screen)| {
                let number = screen
                    .deviceDescription()
                    .objectForKey(ns_string!("NSScreenNumber"))?;
                let id = number.downcast_ref::<NSNumber>()?.unsignedIntValue();
                Some(Display {
                    id,
                    name: screen.localizedName().to_string(),
                    main: index == 0,
                })
            })
            .collect()
    }

    /// Checks the folder and the screen permission at once, then asks for the microphone and the
    /// displays without waiting. A start while the last recording isn't over yet fails at once,
    /// and leaves that recording alone.
    fn start(&mut self, start: Start) {
        if self.session.as_ref().is_some_and(|session| !session.over()) {
            log::warn!("asked to record while a recording is under way");
            self.events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(EngineEvent::Failed(Failure::Other(
                    "The last recording is still finishing".to_owned(),
                )));
            (self.wake)();
            return;
        }
        // The folder comes first, since the session's telemetry is kept in it.
        let made = make_folder(&start.path);
        let session = Session::new(
            Arc::clone(&self.events),
            Arc::clone(&self.wake),
            &start.path,
        );
        self.session = Some(Arc::clone(&session));
        session.note_start(&start);
        session.check_devices();
        if let Err(failure) = made {
            session.fail(failure);
            return;
        }
        if !permissions::screen() {
            session.telemetry.note(
                "permissions",
                json!({ "screen": false, "microphone": "not asked" }),
            );
            session.fail(Failure::Screen);
            return;
        }
        permissions::microphone(move |allowed| {
            session.telemetry.note(
                "permissions",
                json!({ "screen": true, "microphone": allowed }),
            );
            if allowed {
                session.find_display(start);
            } else {
                session.fail(Failure::Microphone);
            }
        });
    }

    fn stop(&mut self) {
        if let Some(session) = &self.session {
            session.note_stop("the recorder");
            session.finish(None);
        }
    }

    fn poll(&mut self) -> Vec<EngineEvent> {
        std::mem::take(&mut *self.events.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Drop for Capture {
    /// Stops the recording and waits for its movie to be closed, since Exo is quitting.
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        session.note_stop("Exo quitting");
        session.finish(None);
        session.wait(QUIT_WAIT);
    }
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and `Output` doesn't implement `Drop`.
    // It isn't main-thread-only: ScreenCaptureKit calls it on the session's queue and its own.
    #[unsafe(super(NSObject))]
    #[name = "ExoRecordingOutput"]
    #[ivars = Weak<Session>]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if let Some(session) = self.ivars().upgrade() {
                session.sample(sample, kind);
            }
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            if let Some(session) = self.ivars().upgrade() {
                session.telemetry.note("stream_stopped", error_fields(error));
                session.finish(Some(describe(error)));
            }
        }
    }
);

impl Output {
    /// The stream's output and delegate for `session`, which it doesn't keep alive.
    fn new(session: Weak<Session>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(session);
        // SAFETY: `NSObject`'s designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// The movie being written.
struct Movie {
    /// The writer of the file.
    writer: Retained<AVAssetWriter>,
    /// The screen's track.
    video: Retained<AVAssetWriterInput>,
    /// The computer's audio track.
    computer: Retained<AVAssetWriterInput>,
    /// The microphone's track.
    microphone: Retained<AVAssetWriterInput>,
    /// Writes a picture to the screen's track at a time of its own, which is how the last frame
    /// is repeated as the movie is closed.
    frames: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    /// The time of the first whole frame, where the movie starts. `None` until that frame.
    began: Option<CMTime>,
    /// The picture of the last frame written and its time. `None` until a frame is written.
    last: Option<(CFRetained<CVPixelBuffer>, CMTime)>,
    /// The latest time of anything any track was given since the movie began.
    latest: Option<CMTime>,
}

impl Movie {
    /// A QuickTime movie at `path` with an HEVC track `width` by `height` and two AAC tracks.
    /// Nothing is on disk until writing starts.
    fn new(path: &Path, width: u32, height: u32, encoding: Encoding) -> Result<Self, String> {
        // SAFETY: AVFoundation's constants, which are only read.
        let constants = unsafe {
            (
                AVFileTypeQuickTimeMovie,
                AVMediaTypeVideo,
                AVMediaTypeAudio,
                AVVideoCodecKey,
                AVVideoCodecTypeHEVC,
                AVVideoWidthKey,
                AVVideoHeightKey,
                AVVideoCompressionPropertiesKey,
                AVVideoAverageBitRateKey,
                AVVideoExpectedSourceFrameRateKey,
                AVVideoMaxKeyFrameIntervalKey,
            )
        };
        let (
            Some(file),
            Some(video),
            Some(audio),
            Some(codec_key),
            Some(hevc),
            Some(width_key),
            Some(height_key),
            Some(compression_key),
            Some(bit_rate_key),
            Some(frame_rate_key),
            Some(key_frame_key),
        ) = constants
        else {
            return Err("This Mac can't write HEVC movies".to_owned());
        };
        let Some(url) = NSURL::from_file_path(path) else {
            return Err(format!("{} isn't a place for a movie", path.display()));
        };
        // SAFETY: `url` is a file URL and `file` a file type AVFoundation writes.
        let writer = unsafe { AVAssetWriter::assetWriterWithURL_fileType_error(&url, file) }
            .map_err(|error| describe(&error))?;
        // SAFETY: the writer hasn't started, which is when its fragment interval may be set, and
        // `CMTimeMake` only builds a value.
        unsafe { writer.setMovieFragmentInterval(CMTime::new(FRAGMENT_SECONDS, 1)) };

        let compression = settings(vec![
            (bit_rate_key, number(encoding.video_bitrate)),
            (frame_rate_key, number(encoding.fps)),
            (key_frame_key, number(KEY_FRAME_INTERVAL)),
        ]);
        let picture = settings(vec![
            (codec_key, any(hevc.retain())),
            (width_key, number(width)),
            (height_key, number(height)),
            (compression_key, any(compression)),
        ]);
        let video = input(&writer, video, &picture)?;
        // SAFETY: `video` is a video input of a writer that hasn't started and has no adaptor
        // yet, which is when one may be attached. Without attributes there's no buffer pool, and
        // none is needed for buffers that come from the stream.
        let frames = unsafe {
            AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(
                &video,
                None,
            )
        };
        let computer = input(
            &writer,
            audio,
            &sound(COMPUTER_CHANNELS, encoding.audio_bitrate),
        )?;
        let microphone = input(
            &writer,
            audio,
            &sound(MICROPHONE_CHANNELS, encoding.audio_bitrate),
        )?;
        Ok(Self {
            writer,
            video,
            computer,
            microphone,
            frames,
            began: None,
            last: None,
            latest: None,
        })
    }

    /// Whether the writer is still writing. Once it isn't (it failed, say), nothing more can be
    /// given to it.
    fn writing(&self) -> bool {
        // SAFETY: reading the writer's status is allowed at any time.
        unsafe { self.writer.status() == AVAssetWriterStatus::Writing }
    }

    /// Notes that something timed `time` came for a track, at or after the movie's start.
    fn saw(&mut self, time: CMTime) {
        // SAFETY: `CMTimeCompare` only reads its two values.
        if self
            .latest
            .is_none_or(|latest| unsafe { time.compare(latest) } > 0)
        {
            self.latest = Some(time);
        }
    }

    /// Writes the last frame once more, at the latest time anything came, so the picture lasts
    /// as long as the sound when the screen stood still at the end. Nothing is written when no
    /// frame was, when nothing came after the last one, or when the track is busy.
    /// [`Repeat::Failed`] is the writer failing. The writer must be writing, on the session's
    /// queue.
    fn repeat_last_frame(&self) -> Repeat {
        let (Some((picture, shown)), Some(latest)) = (&self.last, self.latest) else {
            return Repeat::Unneeded;
        };
        let flags = latest.flags;
        let numeric = flags.intersection(CMTimeFlags::Valid | CMTimeFlags::ImpliedValueFlagsMask)
            == CMTimeFlags::Valid;
        // SAFETY: `CMTimeCompare` only reads its two values.
        if !numeric || unsafe { latest.compare(*shown) } <= 0 {
            return Repeat::Unneeded;
        }
        // SAFETY: the writer is writing with its session started (a frame was written) and not
        // ended, the input is the adaptor's own and is asked first whether it's ready, the time
        // is numeric, the picture is a buffer the stream delivered in the input's size and
        // format, kept alive by `last`, and this is the only thread using the writer.
        unsafe {
            if !self.video.isReadyForMoreMediaData() {
                Repeat::Busy
            } else if self
                .frames
                .appendPixelBuffer_withPresentationTime(picture, latest)
            {
                Repeat::Written
            } else {
                Repeat::Failed
            }
        }
    }

    /// What the telemetry says of the last frame's repeating, which went as `repeat` says.
    fn repeat_fields(&self, repeat: Repeat) -> Value {
        json!({
            "repeated": matches!(repeat, Repeat::Written),
            "outcome": match repeat {
                Repeat::Unneeded => "not needed",
                Repeat::Busy => "the screen's track was busy",
                Repeat::Written => "written",
                Repeat::Failed => "the writer failed",
            },
            "repeated_at": self
                .latest
                .filter(|_| matches!(repeat, Repeat::Written))
                .map(seconds),
            "last_frame": self.last.as_ref().map(|(_, shown)| seconds(*shown)),
            "latest": self.latest.map(seconds),
        })
    }

    /// The writer's status and error, for the telemetry.
    fn condition(&self) -> Value {
        writer_condition(&self.writer)
    }

    /// Why the writer failed, in macOS's words.
    fn error(&self) -> String {
        // SAFETY: reading the writer's error is allowed at any time.
        unsafe { self.writer.error() }.map_or_else(
            || "The movie couldn't be written".to_owned(),
            |error| describe(&error),
        )
    }
}

/// What became of the last frame as the movie was closed.
#[derive(Clone, Copy)]
enum Repeat {
    /// It wasn't written again: no frame was ever written, or nothing came after the last one.
    Unneeded,
    /// It wasn't written again, since the screen's track was busy.
    Busy,
    /// It was written again, at the latest time anything came.
    Written,
    /// The writer failed on it.
    Failed,
}

/// The format of a track's buffers, as far as the telemetry tells one from another.
#[derive(Clone, Copy, PartialEq)]
enum Format {
    /// A picture this many pixels wide and high.
    Picture {
        /// Its width.
        width: i32,
        /// Its height.
        height: i32,
    },
    /// Sound, as its `AudioStreamBasicDescription` has it.
    Sound {
        /// Samples a second.
        rate: f64,
        /// The number of channels.
        channels: u32,
        /// The `kAudioFormat…` code.
        format: u32,
        /// Bits a sample in each channel.
        bits: u32,
    },
}

impl Format {
    /// What the telemetry says of it.
    fn fields(self) -> Value {
        match self {
            Self::Picture { width, height } => json!({ "width": width, "height": height }),
            Self::Sound {
                rate,
                channels,
                format,
                bits,
            } => json!({
                "sample_rate": rate,
                "channels": channels,
                "format": four_chars(format),
                "bits": bits,
            }),
        }
    }

    /// The size of the picture in a screen buffer. `None` when the buffer doesn't say.
    fn of_picture(sample: &CMSampleBuffer) -> Option<Self> {
        // SAFETY: `sample` is a live buffer, and its format description is retained.
        let description = unsafe { sample.format_description() }?;
        // SAFETY: `description` is live, and only read.
        let size = unsafe { CMVideoFormatDescriptionGetDimensions(&description) };
        Some(Self::Picture {
            width: size.width,
            height: size.height,
        })
    }

    /// The format of the sound in an audio buffer. `None` when the buffer doesn't say.
    fn of_sound(sample: &CMSampleBuffer) -> Option<Self> {
        // SAFETY: `sample` is a live buffer, and its format description is retained.
        let description = unsafe { sample.format_description() }?;
        // SAFETY: `description` is live. What's returned is null (the description isn't of
        // sound) or points into the description, which outlives the reading of it here.
        let basic =
            unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(&description).as_ref() }?;
        Some(Self::Sound {
            // A rate that isn't a number would never equal itself, and so look new every time.
            rate: if basic.mSampleRate.is_nan() {
                0.0
            } else {
                basic.mSampleRate
            },
            channels: basic.mChannelsPerFrame,
            format: basic.mFormatID,
            bits: basic.mBitsPerChannel,
        })
    }
}

/// What one track was given, counted for the telemetry.
#[derive(Clone, Copy, Default)]
struct Track {
    /// The buffers the stream delivered for it. For the screen, whole frames only.
    received: u64,
    /// The buffers its input took.
    appended: u64,
    /// The buffers dropped because its input wasn't ready for more.
    dropped: u64,
    /// The time of the last buffer its input took.
    last: Option<CMTime>,
    /// The format of the last buffer delivered whose format could be read.
    format: Option<Format>,
    /// How many times the format changed.
    changes: u32,
}

impl Track {
    /// Counts a buffer the stream delivered for the track called `name`, timed `time` and in
    /// `format`. The track's first buffer is noted, and so is a format that isn't the last one's,
    /// [`FORMAT_CHANGES_NOTED`] times at most. Every other buffer costs a count and a comparison.
    fn arrived(&mut self, name: &str, time: CMTime, format: Option<Format>, telemetry: &Telemetry) {
        self.received += 1;
        if self.received == 1 {
            self.format = format;
            telemetry.note(
                "first_sample",
                json!({
                    "track": name,
                    "time": seconds(time),
                    "format": format.map(Format::fields),
                }),
            );
        } else if let Some(format) = format
            && self.format != Some(format)
        {
            self.changes = self.changes.saturating_add(1);
            if self.changes <= FORMAT_CHANGES_NOTED {
                telemetry.note(
                    "format_changed",
                    json!({
                        "track": name,
                        "time": seconds(time),
                        "buffer": self.received,
                        "from": self.format.map(Format::fields),
                        "to": format.fields(),
                    }),
                );
            }
            self.format = Some(format);
        }
    }

    /// What the telemetry says of it.
    fn fields(&self) -> Value {
        json!({
            "received": self.received,
            "appended": self.appended,
            "dropped": self.dropped,
            "last_time": self.last.map(seconds),
            "format_changes": self.changes,
        })
    }
}

/// What a recording's tracks were given, counted for the telemetry.
#[derive(Clone, Copy, Default)]
struct Stats {
    /// The screen's track.
    screen: Track,
    /// The computer's audio track.
    computer: Track,
    /// The microphone's track.
    microphone: Track,
    /// Screen buffers that were whole frames.
    complete: u64,
    /// Screen buffers that said the screen hadn't changed.
    idle: u64,
    /// Screen buffers with any other status, or none.
    other: u64,
}

impl Stats {
    /// Counts a screen buffer by its `SCFrameStatus`.
    fn frame(&mut self, status: Option<isize>) {
        if status == Some(SCFrameStatus::Complete.0) {
            self.complete += 1;
        } else if status == Some(SCFrameStatus::Idle.0) {
            self.idle += 1;
        } else {
            self.other += 1;
        }
    }

    /// What the telemetry says of each track.
    fn tracks(&self) -> Value {
        json!({
            "screen": self.screen.fields(),
            "computer_audio": self.computer.fields(),
            "microphone": self.microphone.fields(),
        })
    }

    /// What the telemetry says of the screen's buffers, by status.
    fn frames(&self) -> Value {
        json!({ "complete": self.complete, "idle": self.idle, "other": self.other })
    }
}

/// An audio device, as far as the telemetry tells one from another.
#[derive(Clone)]
struct AudioDevice {
    /// Its `AudioObjectID`, which lasts until the device goes or Core Audio restarts.
    id: u32,
    /// Its name, as System Settings shows it.
    name: Option<String>,
    /// Its nominal samples a second.
    rate: Option<f64>,
    /// How it's connected, a `kAudioDeviceTransportType…` code.
    transport: Option<u32>,
}

impl AudioDevice {
    /// The default device that `selector` ([`DEFAULT_INPUT`] or [`DEFAULT_OUTPUT`]) asks the
    /// system for. `None` when there's none, or Core Audio won't say.
    fn default_for(selector: u32) -> Option<Self> {
        // SAFETY: the system object's default devices are each an `AudioObjectID`, a `u32`.
        let id =
            unsafe { audio_property::<u32>(AUDIO_SYSTEM, selector, 0) }.filter(|id| *id != 0)?;
        // SAFETY: a device's nominal sample rate is a `Float64`, and its transport type a
        // `UInt32`.
        let (rate, transport) = unsafe {
            (
                audio_property::<f64>(id, AUDIO_RATE, 0.0),
                audio_property::<u32>(id, AUDIO_TRANSPORT, 0),
            )
        };
        // SAFETY: an object's name is one `CFStringRef`, which is a pointer, and the reader owns
        // the reference it's handed. A `CFString` is an `NSString`, so `Retained` takes that
        // reference over and releases it. A null pointer is no name.
        let name = unsafe {
            audio_property::<*mut NSString>(id, AUDIO_NAME, ptr::null_mut())
                .and_then(|name| Retained::from_raw(name))
        };
        Some(Self {
            id,
            name: name.map(|name| name.to_string()),
            rate,
            transport,
        })
    }

    /// The default microphone and the default speakers, as they are now.
    fn defaults() -> Devices {
        Devices {
            input: Self::default_for(DEFAULT_INPUT),
            output: Self::default_for(DEFAULT_OUTPUT),
        }
    }

    /// Whether `new` isn't the device `old` was, or runs at another rate.
    fn changed(old: Option<&Self>, new: Option<&Self>) -> bool {
        old.map(|device| (device.id, device.rate)) != new.map(|device| (device.id, device.rate))
    }

    /// What the telemetry says of `device`.
    fn fields(device: Option<&Self>) -> Value {
        let Some(device) = device else {
            return Value::Null;
        };
        json!({
            "id": device.id,
            "name": device.name,
            "sample_rate": device.rate,
            "transport": device.transport.map(four_chars),
        })
    }
}

/// The default audio devices at one moment.
#[derive(Clone)]
struct Devices {
    /// The default microphone.
    input: Option<AudioDevice>,
    /// The default speakers.
    output: Option<AudioDevice>,
}

/// Reads the property `selector` of the audio object `object`, starting from `empty`. `None`
/// when Core Audio refuses, or hands back fewer or more bytes than a `T`.
///
/// # Safety
///
/// `T` must be the type Core Audio documents for the property, and one that any bytes Core Audio
/// writes make a valid value of (a number or a pointer).
unsafe fn audio_property<T: Copy>(object: u32, selector: u32, empty: T) -> Option<T> {
    let address = AudioAddress {
        selector,
        scope: AUDIO_GLOBAL,
        element: AUDIO_MAIN,
    };
    let mut value = empty;
    let mut size = size_of::<T>() as u32;
    // SAFETY: `address`, `size` and `value` are live for the call, `size` is the room at `value`,
    // which Core Audio never writes past, there's no qualifier, and the caller vouches for `T`.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &raw const address,
            0,
            ptr::null(),
            &raw mut size,
            (&raw mut value).cast(),
        )
    };
    (status == 0 && size as usize == size_of::<T>()).then_some(value)
}

/// What a session's stream and writer are doing. Only ever used with the session's lock held.
struct State {
    /// The stream, from when it's made until the recording ends.
    stream: Option<Retained<SCStream>>,
    /// The stream's output and delegate, kept for as long as the stream.
    output: Option<Retained<Output>>,
    /// The movie, from when it's made until the recording ends.
    movie: Option<Movie>,
    /// Whether [`EngineEvent::Started`] was reported.
    recording: bool,
    /// Whether the computer's audio has delivered anything.
    heard_computer: bool,
    /// Whether the microphone has delivered anything.
    heard_microphone: bool,
    /// Whether the recording is ending or over, after which nothing more is written or started.
    closed: bool,
    /// When [`EngineEvent::Started`] was reported, for the telemetry.
    began: Option<Instant>,
    /// What each track was given, for the telemetry.
    stats: Stats,
    /// The default audio devices when they were last read, for the telemetry.
    devices: Option<Devices>,
}

// SAFETY: the stream, its output, the writer and the last frame's picture are thread-safe to hold
// and release, and they're only used with the session's lock held or on the session's serial
// queue after being taken out of the state, so never from two threads at once.
unsafe impl Send for State {}

impl State {
    /// Writes a buffer of `kind` to its track. A screen buffer that isn't a whole frame, sound
    /// from before the first frame, and anything a busy track can't take are dropped. The error
    /// is the writer's when it fails, or when a track can't take the buffer because the writer
    /// has stopped writing. What came is counted, and `telemetry` is told of a track's first
    /// buffer, of a change of format, and of the writer failing.
    fn write(
        &mut self,
        sample: &CMSampleBuffer,
        kind: SCStreamOutputType,
        telemetry: &Telemetry,
    ) -> Result<(), String> {
        if kind == SCStreamOutputType::Audio {
            self.heard_computer = true;
        } else if kind == SCStreamOutputType::Microphone {
            self.heard_microphone = true;
        }
        let Some(movie) = &mut self.movie else {
            return Ok(());
        };
        // SAFETY: `sample` is a live buffer for the length of the stream's call.
        let (ready, time) = unsafe {
            (
                sample.is_valid() && sample.data_is_ready(),
                sample.presentation_time_stamp(),
            )
        };
        let flags = time.flags;
        if !ready || !flags.contains(CMTimeFlags::Valid) {
            return Ok(());
        }
        let screen = kind == SCStreamOutputType::Screen;
        let (input, track, name) = if screen {
            // A whole new frame is what the buffer's status calls complete. Idle, blank and
            // suspended buffers carry no picture.
            let status = frame_status(sample);
            self.stats.frame(status);
            if status != Some(SCFrameStatus::Complete.0) {
                return Ok(());
            }
            let size = Format::of_picture(sample);
            self.stats.screen.arrived(SCREEN, time, size, telemetry);
            if movie.began.is_none() {
                // SAFETY: the writer is writing (see `Session::capture`) and has no session yet.
                unsafe { movie.writer.startSessionAtSourceTime(time) };
                movie.began = Some(time);
            }
            movie.saw(time);
            (&movie.video, &mut self.stats.screen, SCREEN)
        } else {
            // Sound from before the first frame is counted too, so the telemetry shows a track
            // that delivers while the screen doesn't.
            if kind == SCStreamOutputType::Audio {
                let format = Format::of_sound(sample);
                self.stats
                    .computer
                    .arrived(COMPUTER, time, format, telemetry);
            } else if kind == SCStreamOutputType::Microphone {
                let format = Format::of_sound(sample);
                self.stats
                    .microphone
                    .arrived(MICROPHONE, time, format, telemetry);
            }
            let Some(began) = movie.began else {
                return Ok(());
            };
            // SAFETY: `CMTimeCompare` only reads its two values.
            if unsafe { time.compare(began) } < 0 {
                return Ok(());
            }
            movie.saw(time);
            if kind == SCStreamOutputType::Audio {
                (&movie.computer, &mut self.stats.computer, COMPUTER)
            } else if kind == SCStreamOutputType::Microphone {
                (&movie.microphone, &mut self.stats.microphone, MICROPHONE)
            } else {
                return Ok(());
            }
        };
        // SAFETY: asking an input whether it's ready is allowed at any time, and this is the
        // only thread using the writer.
        if !unsafe { input.isReadyForMoreMediaData() } {
            // A busy track drops the buffer. A track of a writer that has stopped writing is
            // never ready again, so that ends the recording instead of hiding it.
            return if movie.writing() {
                track.dropped += 1;
                Ok(())
            } else {
                telemetry.note(
                    "write_failed",
                    json!({
                        "track": name,
                        "doing": "waiting for the track",
                        "writer": movie.condition(),
                    }),
                );
                Err(movie.error())
            };
        }
        // SAFETY: the input is ready and belongs to a writer that's writing, the buffer is of
        // the input's media type, and this is the only thread using the writer.
        if !unsafe { input.appendSampleBuffer(sample) } {
            telemetry.note(
                "write_failed",
                json!({ "track": name, "doing": "appending", "writer": movie.condition() }),
            );
            return Err(movie.error());
        }
        track.appended += 1;
        track.last = Some(time);
        // SAFETY: `sample` is a live buffer, and its picture is retained before it's kept.
        if screen && let Some(picture) = unsafe { sample.image_buffer() } {
            movie.last = Some((picture, time));
        }
        Ok(())
    }
}

/// One recording, from the request to the closed movie.
struct Session {
    /// The engine's events.
    events: Arc<Mutex<Vec<EngineEvent>>>,
    /// Called after each event is queued.
    wake: Arc<dyn Fn() + Send + Sync>,
    /// The serial queue the stream delivers on, and the only place the writer is used.
    queue: DispatchRetained<DispatchQueue>,
    /// The stream and the writer.
    state: Mutex<State>,
    /// Whether the session's last event ([`EngineEvent::Failed`] or [`EngineEvent::Ended`]) was
    /// reported.
    over: Mutex<bool>,
    /// Signalled when `over` becomes true.
    settled: Condvar,
    /// The movie, whose size the telemetry notes once it's closed.
    path: PathBuf,
    /// The notes of what happened while recording, kept beside the movie.
    telemetry: Telemetry,
    /// The serial queue the audio devices are read on for the telemetry. It isn't the stream's
    /// queue, since Core Audio can take its time while a device connects, and a buffer mustn't
    /// wait for that.
    devices_queue: DispatchRetained<DispatchQueue>,
}

impl Session {
    /// A session that has done nothing yet but open its telemetry beside the movie at `path`,
    /// whose folder is there by now if it can be.
    fn new(
        events: Arc<Mutex<Vec<EngineEvent>>>,
        wake: Arc<dyn Fn() + Send + Sync>,
        path: &Path,
    ) -> Arc<Self> {
        Arc::new(Self {
            events,
            wake,
            queue: DispatchQueue::new("exo.recording", None),
            state: Mutex::new(State {
                stream: None,
                output: None,
                movie: None,
                recording: false,
                heard_computer: false,
                heard_microphone: false,
                closed: false,
                began: None,
                stats: Stats::default(),
                devices: None,
            }),
            over: Mutex::new(false),
            settled: Condvar::new(),
            path: path.to_owned(),
            telemetry: Telemetry::beside(path),
            devices_queue: DispatchQueue::new("exo.recording.devices", None),
        })
    }

    /// Notes what was asked for, and the app and the macOS it was asked of.
    fn note_start(&self, start: &Start) {
        let encoding = start.encoding;
        self.telemetry.note(
            "start",
            json!({
                "display": start.display,
                "encoding": {
                    "max_width": encoding.max_width,
                    "fps": encoding.fps,
                    "video_bitrate": encoding.video_bitrate,
                    "audio_bitrate": encoding.audio_bitrate,
                },
                "app_version": env!("CARGO_PKG_VERSION"),
                "macos": NSProcessInfo::processInfo()
                    .operatingSystemVersionString()
                    .to_string(),
            }),
        );
    }

    /// Notes that the recording was asked to stop, and by whom. A session that's over was asked
    /// nothing.
    fn note_stop(&self, by: &str) {
        if !self.over() {
            self.telemetry.note("stop_requested", json!({ "by": by }));
        }
    }

    /// Reads the default microphone and speakers off the stream's queue, and notes them: the
    /// first time as they are, and after that only one that isn't the device it was, or runs at
    /// another rate.
    fn check_devices(self: &Arc<Self>) {
        let session = Arc::clone(self);
        self.devices_queue.exec_async(move || {
            let now = AudioDevice::defaults();
            let before = session.state().devices.replace(now.clone());
            let Some(before) = before else {
                session.telemetry.note(
                    "audio_devices",
                    json!({
                        "input": AudioDevice::fields(now.input.as_ref()),
                        "output": AudioDevice::fields(now.output.as_ref()),
                    }),
                );
                return;
            };
            for (which, old, new) in [
                ("input", before.input.as_ref(), now.input.as_ref()),
                ("output", before.output.as_ref(), now.output.as_ref()),
            ] {
                if AudioDevice::changed(old, new) {
                    session.telemetry.note(
                        "audio_device_changed",
                        json!({
                            "which": which,
                            "from": AudioDevice::fields(old),
                            "to": AudioDevice::fields(new),
                        }),
                    );
                }
            }
        });
    }

    /// Notes the recording's counts in [`STATS_EVERY`], and again that long after each time,
    /// until the recording ends.
    fn schedule_stats(self: &Arc<Self>) {
        let Ok(when) = DispatchTime::try_from(STATS_EVERY) else {
            return;
        };
        let session = Arc::clone(self);
        if self
            .queue
            .after(when, move || session.note_stats())
            .is_err()
        {
            log::warn!("couldn't schedule the recording's telemetry");
        }
    }

    /// Notes what each track was given so far and how the writer is, has the audio devices read
    /// again, and schedules the next time. Does nothing once the recording is ending, which is
    /// what stops it. The Mac sleeping shows as two of these lines further apart than
    /// [`STATS_EVERY`] by the clock. On the session's queue.
    fn note_stats(self: &Arc<Self>) {
        let (stats, writer) = {
            let state = self.state();
            if state.closed {
                return;
            }
            (state.stats, state.movie.as_ref().map(Movie::condition))
        };
        self.telemetry.note(
            "stats",
            json!({ "tracks": stats.tracks(), "frames": stats.frames(), "writer": writer }),
        );
        self.check_devices();
        self.schedule_stats();
    }

    /// Notes how the recording ended: the writer's last status and error (`None` when no movie
    /// was begun), the movie's size on disk, what each track was given, how long it recorded, and
    /// why it ended when nobody stopped it.
    fn note_finished(
        &self,
        writer: Option<&AVAssetWriter>,
        stats: &Stats,
        began: Option<Instant>,
        reason: Option<&str>,
    ) {
        self.telemetry.note(
            "finished",
            json!({
                "writer": writer.map(writer_condition),
                "bytes": std::fs::metadata(&self.path).ok().map(|file| file.len()),
                "tracks": stats.tracks(),
                "frames": stats.frames(),
                "seconds": began.map(|began| thousandths(began.elapsed().as_secs_f64())),
                "reason": reason,
            }),
        );
    }

    /// The stream and the writer, locked.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the session's last event was reported.
    fn over(&self) -> bool {
        *self.over.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until the session is over, for `limit` at most.
    fn wait(&self, limit: Duration) {
        let over = self.over.lock().unwrap_or_else(PoisonError::into_inner);
        drop(self.settled.wait_timeout_while(over, limit, |over| !*over));
    }

    /// Queues an event and wakes whoever polls.
    fn report(&self, event: EngineEvent) {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event);
        (self.wake)();
    }

    /// Reports the session's last event. The session is over before the event is queued, so
    /// whoever the event wakes can start the next recording at once.
    fn settle(&self, event: EngineEvent) {
        *self.over.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.settled.notify_all();
        self.report(event);
    }

    /// Asks macOS for the displays, then starts capturing the one `start` names.
    fn find_display(self: &Arc<Self>, start: Start) {
        let session = Arc::clone(self);
        let found = RcBlock::new(
            move |content: *mut SCShareableContent, error: *mut NSError| {
                // SAFETY: each is nil or valid for the block's call.
                let (content, error) = unsafe { (content.as_ref(), error.as_ref()) };
                match (content, error) {
                    (Some(content), _) => session.begin(content, &start),
                    (None, Some(error)) => session.fail_for(failure(error), Some(error)),
                    (None, None) => {
                        session.fail(Failure::Other("macOS didn't list the displays".to_owned()));
                    }
                }
            },
        );
        // SAFETY: ScreenCaptureKit copies the block, which owns all it captures.
        unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&found) };
    }

    /// Picks the display out of `content` and starts capturing it: the one `start` names, or the
    /// main one when it names none or names one that isn't there any more.
    fn begin(self: &Arc<Self>, content: &SCShareableContent, start: &Start) {
        // SAFETY: `content` is live for the block's call, and so are its displays.
        let displays = unsafe { content.displays() }.to_vec();
        // SAFETY: `displayID` only reads the display.
        let has = |id: u32| {
            displays
                .iter()
                .find(|display| unsafe { display.displayID() } == id)
        };
        // A chosen display that's gone (unplugged, say) gives way to the main one.
        let display = start
            .display
            .and_then(&has)
            // SAFETY: takes no arguments and only reads the display list.
            .or_else(|| has(unsafe { CGMainDisplayID() }))
            .or(displays.first());
        // SAFETY: each only reads a live display, or the display list.
        let (listed, chosen, main) = unsafe {
            (
                displays
                    .iter()
                    .map(|display| {
                        json!({
                            "id": display.displayID(),
                            "width": display.width(),
                            "height": display.height(),
                        })
                    })
                    .collect::<Vec<Value>>(),
                display.map(|display| display.displayID()),
                CGMainDisplayID(),
            )
        };
        self.telemetry.note(
            "displays",
            json!({
                "displays": listed,
                "requested": start.display,
                "main": main,
                "chosen": chosen,
                "fell_back": start.display.is_some() && chosen != start.display,
            }),
        );
        let Some(display) = display else {
            self.fail(Failure::NoDisplay);
            return;
        };
        if let Err(message) = self.capture(display, start) {
            self.fail(Failure::Other(message));
        }
    }

    /// Makes the stream and the movie for `display` and asks the stream to start.
    fn capture(self: &Arc<Self>, display: &SCDisplay, start: &Start) -> Result<(), String> {
        // SAFETY: `display` is live, and an empty list leaves every window in.
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                display,
                &NSArray::new(),
            )
        };
        // SAFETY: the filter and the display are live and only read.
        let (rect, scale, points) = unsafe {
            (
                filter.contentRect(),
                f64::from(filter.pointPixelScale()),
                (display.width(), display.height()),
            )
        };
        let pixels = |length: f64| (length * scale).round().max(0.0) as u32;
        let (mut width, mut height) = (pixels(rect.size.width), pixels(rect.size.height));
        if width == 0 || height == 0 {
            width = u32::try_from(points.0).unwrap_or(0);
            height = u32::try_from(points.1).unwrap_or(0);
        }
        let (width, height) = frame_size(width, height, start.encoding.max_width);
        self.telemetry.note(
            "stream_configured",
            json!({
                "width": width,
                "height": height,
                "fps": start.encoding.fps.max(1),
                "display_points": [points.0, points.1],
                "content_points": [rect.size.width, rect.size.height],
                "scale": scale,
                "pixel_format": four_chars(PIXEL_FORMAT),
                "queue_depth": QUEUE_DEPTH,
                "audio": {
                    "sample_rate": SAMPLE_RATE,
                    "channels": COMPUTER_CHANNELS,
                    "excludes_exo": true,
                    "microphone": true,
                },
                "movie": {
                    "video": "hevc",
                    "video_bitrate": start.encoding.video_bitrate,
                    "audio": four_chars(AAC),
                    "audio_bitrate": start.encoding.audio_bitrate,
                    "computer_channels": COMPUTER_CHANNELS,
                    "microphone_channels": MICROPHONE_CHANNELS,
                },
            }),
        );
        if width == 0 || height == 0 {
            return Err("The display has no size".to_owned());
        }

        let movie = Movie::new(&start.path, width, height, start.encoding)?;
        let output = Output::new(Arc::downgrade(self));
        // SAFETY: the filter and the configuration are live, and the delegate, which the stream
        // doesn't retain, is kept in the session's state for as long as the stream.
        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &configuration(width, height, start.encoding),
                Some(ProtocolObject::from_ref(&*output)),
            )
        };
        for kind in [
            SCStreamOutputType::Screen,
            SCStreamOutputType::Audio,
            SCStreamOutputType::Microphone,
        ] {
            // SAFETY: the output implements `SCStreamOutput` and outlives the stream, and the
            // queue is serial.
            let added = unsafe {
                stream.addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    kind,
                    Some(&*self.queue),
                )
            };
            added.map_err(|error| {
                self.telemetry.note(
                    "start_error",
                    json!({
                        "doing": "adding an output to the stream",
                        "error": error_fields(&error),
                    }),
                );
                describe(&error)
            })?;
        }
        // SAFETY: the writer has its inputs and hasn't started. Nothing else uses it yet.
        if !unsafe { movie.writer.startWriting() } {
            self.telemetry.note(
                "write_failed",
                json!({ "doing": "starting the movie", "writer": movie.condition() }),
            );
            return Err(movie.error());
        }
        {
            let mut state = self.state();
            if state.closed {
                // Stopped while starting, so there's nothing to keep.
                drop(state);
                // SAFETY: the writer is writing and nothing else uses it. Cancelling removes
                // its file.
                unsafe { movie.writer.cancelWriting() };
                return Ok(());
            }
            state.stream = Some(stream.clone());
            state.output = Some(output);
            state.movie = Some(movie);
        }

        let session = Arc::clone(self);
        let started = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: nil or valid for the block's call.
            match unsafe { error.as_ref() } {
                Some(error) => session.fail_for(failure(error), Some(error)),
                None => session.started(),
            }
        });
        // SAFETY: ScreenCaptureKit copies the block, which owns all it captures.
        unsafe { stream.startCaptureWithCompletionHandler(Some(&*started)) };
        Ok(())
    }

    /// The stream is capturing: reports it, and checks in [`SILENCE`] that the computer's sound
    /// came.
    fn started(self: &Arc<Self>) {
        let session = Arc::clone(self);
        self.queue.exec_async(move || {
            {
                let mut state = session.state();
                if state.closed {
                    return;
                }
                state.recording = true;
                state.began = Some(Instant::now());
            }
            session.telemetry.note("capture_started", Value::Null);
            session.schedule_stats();
            session.report(EngineEvent::Started);
            let Ok(when) = DispatchTime::try_from(SILENCE) else {
                return;
            };
            let watched = Arc::clone(&session);
            if session
                .queue
                .after(when, move || watched.check_sound())
                .is_err()
            {
                log::warn!("couldn't schedule the check for sound");
            }
        });
    }

    /// Ends the recording if the computer's audio has delivered nothing. A microphone that has
    /// delivered nothing yet is only logged: one on Bluetooth can take longer than this to wake,
    /// and its track fills from when it does. On the session's queue.
    fn check_sound(self: &Arc<Self>) {
        let heard_microphone = {
            let state = self.state();
            if state.closed {
                return;
            }
            if state.heard_computer {
                if !state.heard_microphone {
                    log::warn!("no sound from the microphone yet");
                    self.telemetry.note(
                        "no_sound",
                        json!({ "track": MICROPHONE, "ends_recording": false }),
                    );
                }
                return;
            }
            state.heard_microphone
        };
        self.telemetry.note(
            "no_sound",
            json!({
                "track": COMPUTER,
                "ends_recording": true,
                "microphone_heard": heard_microphone,
            }),
        );
        self.close(Some("no sound from the computer".to_owned()));
    }

    /// Writes a buffer the stream delivered. On the session's queue.
    fn sample(self: &Arc<Self>, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
        let written = {
            let mut state = self.state();
            if state.closed {
                return;
            }
            state.write(sample, kind, &self.telemetry)
        };
        if let Err(error) = written {
            self.close(Some(error));
        }
    }

    /// Ends the session before it recorded anything, for `failure`. Its movie, if one was begun,
    /// is removed. Does nothing once the session is ending.
    fn fail(self: &Arc<Self>, failure: Failure) {
        self.fail_for(failure, None);
    }

    /// [`Session::fail`], for the `error` of macOS's that `failure` was made of, which the
    /// telemetry notes with it.
    fn fail_for(self: &Arc<Self>, failure: Failure, error: Option<&NSError>) {
        self.telemetry.note(
            "start_failed",
            json!({ "failure": failure.message(), "error": error.map(error_fields) }),
        );
        let session = Arc::clone(self);
        self.queue.exec_async(move || {
            let (stream, output, movie) = {
                let mut state = session.state();
                if state.closed {
                    return;
                }
                state.closed = true;
                (state.stream.take(), state.output.take(), state.movie.take())
            };
            if let Some(stream) = stream {
                halt(stream, output);
            }
            if let Some(movie) = movie {
                // SAFETY: on the session's queue, where nothing else uses the writer. Cancelling
                // removes its file.
                unsafe { movie.writer.cancelWriting() };
            }
            session.settle(EngineEvent::Failed(failure));
        });
    }

    /// Ends the recording, for `error` when nobody stopped it. From any thread, any number of
    /// times: the first call wins.
    fn finish(self: &Arc<Self>, error: Option<String>) {
        let session = Arc::clone(self);
        self.queue.exec_async(move || session.close(error));
    }

    /// What every ending goes through, once: stops the stream, writes the last frame once more
    /// if sound came after it, finishes the movie's tracks, closes the movie and then reports
    /// that the recording is over. On the session's queue.
    fn close(self: &Arc<Self>, error: Option<String>) {
        let (stream, output, movie, recording, stats, began) = {
            let mut state = self.state();
            if state.closed {
                return;
            }
            state.closed = true;
            (
                state.stream.take(),
                state.output.take(),
                state.movie.take(),
                state.recording,
                state.stats,
                state.began,
            )
        };
        if let Some(stream) = stream {
            halt(stream, output);
        }
        let Some(movie) = movie else {
            self.note_finished(None, &stats, began, error.as_deref());
            self.settle(outcome(recording, false, error));
            return;
        };
        if !movie.writing() {
            let error = error.unwrap_or_else(|| movie.error());
            self.note_finished(Some(&*movie.writer), &stats, began, Some(error.as_str()));
            self.settle(outcome(recording, true, Some(error)));
            return;
        }
        if movie.began.is_none() {
            // No frame came, so the movie would be empty.
            // SAFETY: the writer is writing and nothing else uses it. Cancelling removes its
            // file.
            unsafe { movie.writer.cancelWriting() };
            self.note_finished(Some(&*movie.writer), &stats, began, error.as_deref());
            self.settle(outcome(recording, false, error));
            return;
        }
        let repeat = movie.repeat_last_frame();
        self.telemetry
            .note("last_frame_repeated", movie.repeat_fields(repeat));
        if matches!(repeat, Repeat::Failed) && !movie.writing() {
            // The writer failed on the repeated frame, and a writer that isn't writing can't be
            // finished.
            let error = error.unwrap_or_else(|| movie.error());
            self.note_finished(Some(&*movie.writer), &stats, began, Some(error.as_str()));
            self.settle(outcome(recording, true, Some(error)));
            return;
        }
        let session = Arc::clone(self);
        let writer = movie.writer.clone();
        let written = RcBlock::new(move || {
            // SAFETY: reading the writer's status and error is allowed at any time.
            let failed = unsafe {
                (writer.status() != AVAssetWriterStatus::Completed)
                    .then(|| writer.error().map(|error| describe(&error)))
            };
            let error = error.clone().or_else(|| {
                failed
                    .map(|error| error.unwrap_or_else(|| "The movie couldn't be closed".to_owned()))
            });
            session.note_finished(Some(&*writer), &stats, began, error.as_deref());
            session.settle(outcome(recording, true, error));
        });
        // SAFETY: the writer is writing with a session started, its inputs are its own, and
        // nothing else uses it. AVFoundation copies the block, which owns all it captures.
        unsafe {
            movie.video.markAsFinished();
            movie.computer.markAsFinished();
            movie.microphone.markAsFinished();
            movie.writer.finishWritingWithCompletionHandler(&written);
        }
    }
}

/// Stops `stream`, keeping it and its output alive until macOS says it has stopped.
fn halt(stream: Retained<SCStream>, output: Option<Retained<Output>>) {
    let kept = (stream.clone(), output);
    let stopped = RcBlock::new(move |_error: *mut NSError| {
        let _ = &kept;
    });
    // SAFETY: ScreenCaptureKit copies the block, which owns all it captures. Stopping a stream
    // that already stopped only hands the block an error.
    unsafe { stream.stopCaptureWithCompletionHandler(Some(&*stopped)) };
}

/// The session's last event: whether it had started (`recording`), whether its movie holds
/// anything (`wrote`), and why it ended when nobody stopped it.
fn outcome(recording: bool, wrote: bool, error: Option<String>) -> EngineEvent {
    match (recording, error) {
        (false, Some(error)) => EngineEvent::Failed(Failure::Other(error)),
        (false, None) => EngineEvent::Ended { error: None },
        (true, error) => EngineEvent::Ended {
            error: error.or_else(|| (!wrote).then(|| "nothing was recorded".to_owned())),
        },
    }
}

/// How the stream captures: frames `width` by `height` at the encoding's rate, with the cursor,
/// the computer's audio (without Exo's own) and the microphone.
fn configuration(width: u32, height: u32, encoding: Encoding) -> Retained<SCStreamConfiguration> {
    let fps = i32::try_from(encoding.fps.max(1)).unwrap_or(30);
    // SAFETY: a new configuration that nothing else uses yet, set to values ScreenCaptureKit
    // documents. `CMTimeMake` only builds a value.
    unsafe {
        let configuration = SCStreamConfiguration::new();
        configuration.setWidth(width as usize);
        configuration.setHeight(height as usize);
        configuration.setMinimumFrameInterval(CMTime::new(1, fps));
        configuration.setPixelFormat(PIXEL_FORMAT);
        configuration.setQueueDepth(QUEUE_DEPTH);
        configuration.setShowsCursor(true);
        configuration.setCapturesAudio(true);
        configuration.setSampleRate(SAMPLE_RATE as isize);
        configuration.setChannelCount(COMPUTER_CHANNELS as isize);
        configuration.setExcludesCurrentProcessAudio(true);
        configuration.setCaptureMicrophone(true);
        configuration
    }
}

/// A track of `writer` for `media`, encoded as `settings` say and fed in real time.
fn input(
    writer: &AVAssetWriter,
    media: &NSString,
    settings: &NSDictionary<NSString, AnyObject>,
) -> Result<Retained<AVAssetWriterInput>, String> {
    // SAFETY: the writer hasn't started, which is when inputs are added, and the settings are
    // checked before an input is made from them (AVFoundation throws on ones it can't apply).
    unsafe {
        if !writer.canApplyOutputSettings_forMediaType(Some(settings), media) {
            return Err(format!("This Mac can't encode the movie's {media} track"));
        }
        let input =
            AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(media, Some(settings));
        input.setExpectsMediaDataInRealTime(true);
        if !writer.canAddInput(&input) {
            return Err(format!("The movie can't have a {media} track"));
        }
        writer.addInput(&input);
        Ok(input)
    }
}

/// The settings of an AAC track with `channels` channels at `bitrate` bits a second.
fn sound(channels: u32, bitrate: u32) -> Retained<NSDictionary<NSString, AnyObject>> {
    // SAFETY: AVFAudio's constants, which are only read.
    let (format, rate, count, bits) =
        unsafe { (FORMAT_KEY, SAMPLE_RATE_KEY, CHANNELS_KEY, BIT_RATE_KEY) };
    settings(vec![
        (format, number(AAC)),
        (rate, number(SAMPLE_RATE)),
        (count, number(channels)),
        (bits, number(bitrate)),
    ])
}

/// A settings dictionary of `entries`.
fn settings(
    entries: Vec<(&NSString, Retained<AnyObject>)>,
) -> Retained<NSDictionary<NSString, AnyObject>> {
    let (keys, values): (Vec<&NSString>, Vec<Retained<AnyObject>>) = entries.into_iter().unzip();
    NSDictionary::from_retained_objects(&keys, &values)
}

/// `value` as a setting.
fn number(value: u32) -> Retained<AnyObject> {
    any(NSNumber::new_u32(value))
}

/// `object` as a setting's value.
fn any<T: Message>(object: Retained<T>) -> Retained<AnyObject> {
    // SAFETY: every Objective-C object is an `AnyObject`.
    unsafe { Retained::cast_unchecked(object) }
}

/// A screen buffer's `SCFrameStatus`, which its `SCStreamFrameInfo` says: whether it's a whole new
/// frame ([`SCFrameStatus::Complete`]), or one that carries no picture (idle, blank, suspended).
/// `None` when the buffer doesn't say.
fn frame_status(sample: &CMSampleBuffer) -> Option<isize> {
    // SAFETY: `sample` is a live buffer, and its attachments aren't made if it has none.
    let attachments = unsafe { sample.sample_attachments_array(false) }?;
    // SAFETY: a `CFArray` is an `NSArray`, and ScreenCaptureKit attaches one dictionary of
    // `SCStreamFrameInfo` keys per sample. `attachments` outlives the reference.
    let frames: &NSArray<NSDictionary<NSString, AnyObject>> =
        unsafe { &*ptr::from_ref(&*attachments).cast() };
    let frame = frames.firstObject()?;
    // SAFETY: ScreenCaptureKit's constant, which is only read.
    let status = frame.objectForKey(unsafe { SCStreamFrameInfoStatus })?;
    status
        .downcast_ref::<NSNumber>()
        .map(|status| status.integerValue())
}

/// Why a stream didn't start: a refused permission, or anything else in macOS's words.
fn failure(error: &NSError) -> Failure {
    // SAFETY: ScreenCaptureKit's constant, which is only read.
    let domain = unsafe { SCStreamErrorDomain };
    if error.code() == SCStreamErrorCode::UserDeclined.0 && error.domain().isEqualToString(domain) {
        Failure::Screen
    } else {
        Failure::Other(describe(error))
    }
}

/// An error in macOS's words.
fn describe(error: &NSError) -> String {
    error.localizedDescription().to_string()
}

/// What the telemetry says of an error of macOS's: its domain, its code and its words.
fn error_fields(error: &NSError) -> Value {
    json!({
        "domain": error.domain().to_string(),
        "code": error.code(),
        "text": describe(error),
    })
}

/// What the telemetry says of a writer: its status, and its error when it has one.
fn writer_condition(writer: &AVAssetWriter) -> Value {
    // SAFETY: reading the writer's status and error is allowed at any time, from any thread.
    let (status, error) = unsafe { (writer.status(), writer.error()) };
    let status = if status == AVAssetWriterStatus::Writing {
        "writing"
    } else if status == AVAssetWriterStatus::Completed {
        "completed"
    } else if status == AVAssetWriterStatus::Failed {
        "failed"
    } else if status == AVAssetWriterStatus::Cancelled {
        "cancelled"
    } else {
        "unknown"
    };
    json!({ "status": status, "error": error.as_deref().map(error_fields) })
}

/// A time of the stream's in seconds, to the thousandth. A time that isn't a number is `NaN`,
/// which the telemetry writes as `null`.
fn seconds(time: CMTime) -> f64 {
    // SAFETY: `CMTimeGetSeconds` only reads its value.
    thousandths(unsafe { time.seconds() })
}

/// `value` to the thousandth.
fn thousandths(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// A four-char code (`lpcm`, `blue`) as its four characters, or as a number when they aren't
/// ones to print.
fn four_chars(code: u32) -> String {
    let bytes = code.to_be_bytes();
    if bytes
        .iter()
        .all(|byte| byte.is_ascii_graphic() || *byte == b' ')
    {
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        format!("{code:#010x}")
    }
}

/// The frame for a display `width` by `height` pixels: scaled down, its shape kept, when it's
/// wider than `max_width`, and even both ways, as the encoder needs.
fn frame_size(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    if width == 0 || width <= max_width {
        return (width & !1, height & !1);
    }
    let scaled = u64::from(height) * u64::from(max_width) / u64::from(width);
    (
        max_width & !1,
        u32::try_from(scaled).unwrap_or(u32::MAX) & !1,
    )
}

/// Makes sure the folder the movie at `path` goes in is there, creating it if need be.
fn make_folder(path: &Path) -> Result<(), Failure> {
    let folder = path.parent().unwrap_or(Path::new(""));
    match std::fs::create_dir_all(folder) {
        Ok(()) if folder.is_dir() => Ok(()),
        _ => Err(Failure::Folder(folder.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new empty folder for one test, under the system's temporary folder.
    fn scratch(test: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("exo-capture-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("a scratch folder");
        folder
    }

    #[test]
    fn the_frame_is_scaled_to_2560_wide_and_even() {
        assert_eq!(frame_size(3456, 2234, 2560), (2560, 1654));
        assert_eq!(frame_size(1920, 1080, 2560), (1920, 1080));
        assert_eq!(frame_size(5120, 2880, 2560), (2560, 1440));
        assert_eq!(
            frame_size(1367, 769, 2560),
            (1366, 768),
            "odd sizes are cut"
        );
    }

    #[test]
    fn a_missing_folder_is_created() {
        let scratch = scratch("missing");
        let folder = scratch.join("Movies").join("Exo Recordings");

        assert_eq!(
            make_folder(&folder.join("2026-11-17 09.00 Recording.mov")),
            Ok(())
        );

        assert!(folder.is_dir());
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_folder_that_cant_be_made_fails_naming_it() {
        let scratch = scratch("blocked");
        let file = scratch.join("not a folder");
        std::fs::write(&file, b"in the way").expect("a file in the way");
        let folder = file.join("Exo Recordings");

        assert_eq!(
            make_folder(&folder.join("2026-11-17 09.00 Recording.mov")),
            Err(Failure::Folder(folder))
        );

        let _ = std::fs::remove_dir_all(&scratch);
    }

    /// The lines of the telemetry beside `movie`, each read as JSON.
    fn noted(movie: &Path) -> Vec<Value> {
        let file = movie.with_file_name("Recording.telemetry.jsonl");
        std::fs::read_to_string(file)
            .expect("the telemetry file")
            .lines()
            .map(|line| serde_json::from_str(line).expect("a line of JSON"))
            .collect()
    }

    #[test]
    fn a_tracks_first_buffer_and_each_new_format_are_noted_and_nothing_else() {
        let scratch = scratch("formats");
        let movie = scratch.join("Recording.mov");
        let telemetry = Telemetry::beside(&movie);
        // SAFETY: `CMTimeMake` only builds a value.
        let time = unsafe { CMTime::new(3, 1) };
        let sound = |rate| {
            Some(Format::Sound {
                rate,
                channels: 1,
                format: u32::from_be_bytes(*b"lpcm"),
                bits: 32,
            })
        };

        let mut track = Track::default();
        track.arrived(MICROPHONE, time, sound(48_000.0), &telemetry);
        track.arrived(MICROPHONE, time, sound(48_000.0), &telemetry);
        track.arrived(MICROPHONE, time, None, &telemetry);
        track.arrived(MICROPHONE, time, sound(24_000.0), &telemetry);
        track.arrived(MICROPHONE, time, sound(24_000.0), &telemetry);

        let noted = noted(&movie);
        assert_eq!(noted.len(), 2, "{noted:?}");
        assert_eq!(noted[0]["event"], "first_sample");
        assert_eq!(noted[0]["track"], "microphone");
        assert_eq!(noted[0]["time"], 3.0);
        assert_eq!(
            noted[0]["format"],
            json!({ "sample_rate": 48_000.0, "channels": 1, "format": "lpcm", "bits": 32 })
        );
        assert_eq!(noted[1]["event"], "format_changed");
        assert_eq!(noted[1]["buffer"], 4);
        assert_eq!(noted[1]["from"]["sample_rate"], 48_000.0);
        assert_eq!(noted[1]["to"]["sample_rate"], 24_000.0);
        assert_eq!((track.received, track.changes), (5, 1));
        assert_eq!(track.fields()["format_changes"], 1);
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_format_that_keeps_changing_is_noted_a_hundred_times_and_then_only_counted() {
        let scratch = scratch("flapping");
        let movie = scratch.join("Recording.mov");
        let telemetry = Telemetry::beside(&movie);
        // SAFETY: `CMTimeMake` only builds a value.
        let time = unsafe { CMTime::new(3, 1) };
        let picture = |width| {
            Some(Format::Picture {
                width,
                height: 1080,
            })
        };

        let mut track = Track::default();
        for buffer in 0..300 {
            track.arrived(SCREEN, time, picture(1920 + buffer % 2), &telemetry);
        }

        assert_eq!(track.changes, 299);
        assert_eq!(noted(&movie).len(), 101, "the first buffer and 100 changes");
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn screen_buffers_are_counted_by_their_status() {
        let mut stats = Stats::default();
        for status in [
            Some(SCFrameStatus::Complete.0),
            Some(SCFrameStatus::Idle.0),
            Some(SCFrameStatus::Idle.0),
            Some(SCFrameStatus::Blank.0),
            None,
        ] {
            stats.frame(status);
        }
        assert_eq!(
            stats.frames(),
            json!({ "complete": 1, "idle": 2, "other": 2 })
        );
    }

    #[test]
    fn a_device_is_another_when_its_id_or_its_rate_is() {
        let device = |id, rate| AudioDevice {
            id,
            name: Some("AirPods Pro".to_owned()),
            rate: Some(rate),
            transport: Some(u32::from_be_bytes(*b"blue")),
        };
        let was = device(71, 48_000.0);
        assert!(!AudioDevice::changed(
            Some(&was),
            Some(&device(71, 48_000.0))
        ));
        assert!(AudioDevice::changed(
            Some(&was),
            Some(&device(71, 24_000.0))
        ));
        assert!(AudioDevice::changed(
            Some(&was),
            Some(&device(88, 48_000.0))
        ));
        assert!(AudioDevice::changed(Some(&was), None));
        assert!(AudioDevice::changed(None, Some(&was)));
        assert!(!AudioDevice::changed(None, None));
        assert_eq!(
            AudioDevice::fields(Some(&was)),
            json!({
                "id": 71,
                "name": "AirPods Pro",
                "sample_rate": 48_000.0,
                "transport": "blue",
            })
        );
        assert_eq!(AudioDevice::fields(None), Value::Null);
    }

    #[test]
    fn the_default_audio_devices_are_read_whether_or_not_this_mac_has_any() {
        let devices = AudioDevice::defaults();
        for device in [devices.input, devices.output].into_iter().flatten() {
            assert_ne!(device.id, 0);
            assert!(
                device.rate.is_none_or(|rate| rate >= 0.0),
                "{:?} samples a second",
                device.rate
            );
        }
    }

    #[test]
    fn a_four_char_code_is_told_by_its_characters() {
        assert_eq!(four_chars(AUDIO_TRANSPORT), "tran");
        assert_eq!(four_chars(DEFAULT_INPUT), "dIn ");
        assert_eq!(four_chars(0), "0x00000000");
        assert_eq!(four_chars(0x0001_0203), "0x00010203");
        // The codes Core Audio's headers give for what's read here.
        assert_eq!(DEFAULT_INPUT, 0x6449_6E20);
        assert_eq!(DEFAULT_OUTPUT, 0x644F_7574);
        assert_eq!(AUDIO_NAME, 0x6C6E_616D);
        assert_eq!(AUDIO_RATE, 0x6E73_7274);
        assert_eq!(AUDIO_TRANSPORT, 0x7472_616E);
        assert_eq!(AUDIO_GLOBAL, 0x676C_6F62);
    }

    #[test]
    fn a_recording_that_never_started_fails_and_one_that_did_ends() {
        let why = || Some("the display was unplugged".to_owned());
        assert_eq!(
            outcome(false, false, why()),
            EngineEvent::Failed(Failure::Other("the display was unplugged".to_owned()))
        );
        assert_eq!(
            outcome(false, false, None),
            EngineEvent::Ended { error: None }
        );
        assert_eq!(
            outcome(true, true, None),
            EngineEvent::Ended { error: None }
        );
        assert_eq!(
            outcome(true, true, why()),
            EngineEvent::Ended { error: why() }
        );
        assert_eq!(
            outcome(true, false, None),
            EngineEvent::Ended {
                error: Some("nothing was recorded".to_owned())
            }
        );
    }
}
