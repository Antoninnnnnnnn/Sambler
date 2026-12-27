//! Pure-Rust Symphonia audio file decoder and native file picker (via rfd: XDG
//! desktop portal or AppKit) for Linux and macOS, and logind sleep inhibition.

use super::decode::{AudioError, sample};
use crate::i18n::{Locale, t};
use std::{
    fs::File,
    io,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};
#[cfg(target_os = "linux")]
use std::{sync::mpsc, thread, time::Duration};
use symphonia::core::{
    audio::SampleBuffer,
    codecs::{CODEC_TYPE_NULL, Decoder as SymphoniaDecoder, DecoderOptions},
    errors::Error as SymphoniaError,
    formats::{FormatOptions, FormatReader},
    io::MediaSourceStream,
    meta::MetadataOptions,
    probe::Hint,
};

const AUDIO_EXTENSIONS: &[&str] = &[
    "wav", "wave", "ogg", "opus", "oga", "mp3", "m4a", "aac", "flac",
];
const MAX_CONSECUTIVE_DECODE_ERRORS: usize = 16;

static PICKER_OPEN: AtomicBool = AtomicBool::new(false);

struct PickerGuard;

impl PickerGuard {
    fn try_acquire() -> Option<Self> {
        PICKER_OPEN
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for PickerGuard {
    fn drop(&mut self) {
        PICKER_OPEN.store(false, Ordering::Release);
    }
}

/// Open the native XDG Desktop Portal audio file picker. Concurrent calls
/// return `None` instead of opening two simultaneous dialogs.
#[cfg(target_os = "linux")]
#[allow(dead_code)]
pub(super) fn pick(locale: Locale) -> Option<PathBuf> {
    let _guard = PickerGuard::try_acquire()?;
    let title = t(locale, "Choisir un fichier audio", "Choose an audio file");
    let filter_name = t(locale, "Fichiers audio", "Audio files");

    let run_dialog = || {
        rfd::FileDialog::new()
            .set_title(title)
            .add_filter(filter_name, AUDIO_EXTENSIONS)
            .pick_file()
    };

    if tokio::runtime::Handle::try_current().is_ok() {
        run_dialog()
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()
            .and_then(|rt| {
                let _enter = rt.enter();
                run_dialog()
            })
    }
}

/// Open the native macOS audio file picker as a sheet of `window`, without
/// blocking any thread. Concurrent calls return `None` instead of opening two
/// dialogs, `Err` means that it could not open.
///
/// AppKit is only touched on the main thread: `rfd` reads the application and
/// its windows on the thread that calls `pick_file`. Only the answer is awaited
/// here, which must be off the main thread since AppKit gives it there.
#[cfg(target_os = "macos")]
pub(super) async fn pick_macos<R: tauri::Runtime>(
    window: tauri::WebviewWindow<R>,
    locale: Locale,
) -> Result<Option<PathBuf>, ()> {
    let Some(_guard) = PickerGuard::try_acquire() else {
        return Ok(None);
    };
    let (opened, dialog) = tokio::sync::oneshot::channel();
    let parent = window.clone();
    window
        .run_on_main_thread(move || {
            let answer = rfd::AsyncFileDialog::new()
                .set_title(t(
                    locale,
                    "Choisir un fichier audio",
                    "Choose an audio file",
                ))
                .add_filter(t(locale, "Fichiers audio", "Audio files"), AUDIO_EXTENSIONS)
                .set_parent(&parent)
                .pick_file();
            let _ = opened.send(answer);
        })
        .map_err(|_| ())?;
    let answer = dialog.await.map_err(|_| ())?;
    Ok(answer.await.map(|file| file.path().to_path_buf()))
}

/// Longest wait for logind.
#[cfg(target_os = "linux")]
const INHIBIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Keeps the session from being found idle, and thus from sleeping on its own,
/// via `org.freedesktop.login1.Manager::Inhibit` for the lifetime of a
/// transcription job. Closing the lid or asking for sleep still works. Fails
/// silently if system D-Bus or logind is unavailable.
#[cfg(target_os = "linux")]
pub(super) struct SleepInhibitor {
    /// Dropping it releases the inhibitor. The thread is not joined: it may still
    /// be waiting for logind, and nothing depends on its end.
    _stop: mpsc::Sender<()>,
}

#[cfg(target_os = "linux")]
impl SleepInhibitor {
    pub(super) fn acquire() -> Self {
        let (tx, rx) = mpsc::channel::<()>();
        let _ = thread::Builder::new()
            .name("sambler-sleep-inhibit".into())
            .spawn(move || {
                let _fd = acquire_logind_inhibit_fd();
                // Keep the inhibitor fd open until the sender is dropped.
                let _ = rx.recv();
            });
        Self { _stop: tx }
    }
}

#[cfg(target_os = "linux")]
fn acquire_logind_inhibit_fd() -> Option<zbus::zvariant::OwnedFd> {
    let conn = zbus::blocking::connection::Builder::system()
        .ok()?
        .method_timeout(INHIBIT_TIMEOUT)
        .build()
        .ok()?;
    let proxy = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .ok()?;
    proxy
        .call::<_, _, zbus::zvariant::OwnedFd>(
            "Inhibit",
            &("idle", "Sambler", "Transcribing audio file", "block"),
        )
        .ok()
}

#[cfg(target_os = "macos")]
pub(super) struct SleepInhibitor {
    assertion_id: Option<u32>,
}

#[cfg(target_os = "macos")]
impl SleepInhibitor {
    pub(super) fn acquire() -> Self {
        use objc2_core_foundation::CFString;
        type IOPMAssertionID = u32;
        type IOPMAssertionLevel = u32;
        const K_IOPM_ASSERTION_LEVEL_ON: IOPMAssertionLevel = 255;

        #[link(name = "IOKit", kind = "framework")]
        unsafe extern "C" {
            fn IOPMAssertionCreateWithName(
                assertion_type: *const CFString,
                assertion_level: IOPMAssertionLevel,
                assertion_name: *const CFString,
                assertion_id: *mut IOPMAssertionID,
            ) -> i32;
        }

        let assertion_type = CFString::from_static_str("PreventUserIdleSystemSleep");
        let assertion_name = CFString::from_static_str("Sambler audio file transcription");
        let mut id: IOPMAssertionID = 0;
        let ret = unsafe {
            IOPMAssertionCreateWithName(
                &*assertion_type as *const CFString,
                K_IOPM_ASSERTION_LEVEL_ON,
                &*assertion_name as *const CFString,
                &mut id,
            )
        };
        Self {
            assertion_id: (ret == 0).then_some(id),
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for SleepInhibitor {
    fn drop(&mut self) {
        if let Some(id) = self.assertion_id.take() {
            #[link(name = "IOKit", kind = "framework")]
            unsafe extern "C" {
                fn IOPMAssertionRelease(assertion_id: u32) -> i32;
            }
            unsafe {
                let _ = IOPMAssertionRelease(id);
            }
        }
    }
}

pub(super) struct SymphoniaFile {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn SymphoniaDecoder>,
    track_id: u32,
    pub rate: u32,
    pub duration_ms: Option<u64>,
    sample_buf: Option<SampleBuffer<f32>>,
    primed: Vec<f32>,
    has_samples: bool,
    eof: bool,
}

impl SymphoniaFile {
    pub fn open_file(file: File, extension: &str) -> Result<Self, AudioError> {
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if !extension.is_empty() {
            hint.with_extension(extension);
        }

        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(classify_open_error)?;

        let format = probed.format;
        let track = format
            .default_track()
            .filter(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .or_else(|| {
                format
                    .tracks()
                    .iter()
                    .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            })
            .ok_or(AudioError::Empty)?;

        let track_id = track.id;
        let codec_params = track.codec_params.clone();
        let decoder = symphonia::default::get_codecs()
            .make(&codec_params, &DecoderOptions::default())
            .map_err(classify_open_error)?;

        let rate = codec_params.sample_rate.unwrap_or(0);
        let duration_ms = codec_params.n_frames.and_then(|n_frames| {
            let ms = if let Some(tb) = codec_params.time_base
                && tb.numer > 0
                && tb.denom > 0
            {
                let time = tb.calc_time(n_frames);
                time.seconds
                    .saturating_mul(1000)
                    .saturating_add((time.frac * 1000.0).round() as u64)
            } else if rate > 0 {
                n_frames.saturating_mul(1000) / u64::from(rate)
            } else {
                0
            };
            (ms != 0).then_some(ms)
        });

        let mut reader = Self {
            format,
            decoder,
            track_id,
            rate,
            duration_ms,
            sample_buf: None,
            primed: Vec::new(),
            has_samples: false,
            eof: false,
        };

        // Some raw streams (e.g. ADTS AAC) report sample_rate only after
        // decoding the first frame; prime one packet if rate is unknown.
        if reader.rate == 0 {
            let mut first = Vec::new();
            if !reader.decode_next_packet(&mut first)? || reader.rate == 0 {
                return Err(AudioError::Empty);
            }
            reader.primed = first;
            reader.has_samples = false;
        }

        Ok(reader)
    }

    pub fn read(&mut self, mono: &mut Vec<f32>) -> Result<bool, AudioError> {
        if !self.primed.is_empty() {
            mono.append(&mut self.primed);
            self.has_samples = true;
            return Ok(true);
        }
        self.decode_next_packet(mono)
    }

    fn decode_next_packet(&mut self, mono: &mut Vec<f32>) -> Result<bool, AudioError> {
        if self.eof {
            return Ok(false);
        }
        let mut decode_errors = 0usize;
        loop {
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(SymphoniaError::IoError(err)) if err.kind() == io::ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    return Ok(false);
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.eof = true;
                    return Ok(false);
                }
                Err(SymphoniaError::IoError(_)) => return Err(AudioError::Read),
                Err(SymphoniaError::Unsupported(_)) => return Err(AudioError::Unsupported),
                Err(_) => return Err(AudioError::Invalid),
            };

            if packet.track_id() != self.track_id {
                continue;
            }

            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    decode_errors = 0;
                    let frames = decoded.frames();
                    if frames == 0 {
                        continue;
                    }
                    let spec = *decoded.spec();
                    let channels = spec.channels.count();
                    if channels == 0 || spec.rate == 0 {
                        return Err(AudioError::Invalid);
                    }
                    if spec.rate != self.rate {
                        if self.has_samples {
                            return Err(AudioError::Invalid);
                        }
                        self.rate = spec.rate;
                    }

                    let needed_samples = decoded
                        .capacity()
                        .checked_mul(channels)
                        .ok_or(AudioError::Invalid)?;
                    let needs_realloc = self
                        .sample_buf
                        .as_ref()
                        .is_none_or(|buf| buf.capacity() < needed_samples);
                    if needs_realloc {
                        self.sample_buf =
                            Some(SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
                    }

                    let buf = self.sample_buf.as_mut().expect("sample buffer allocated");
                    buf.copy_interleaved_ref(decoded);
                    let samples = buf.samples();

                    if channels == 1 {
                        mono.extend(samples.iter().map(|&s| sample(s)));
                    } else {
                        let inv = 1.0 / channels as f32;
                        mono.extend(
                            samples
                                .chunks_exact(channels)
                                .map(|frame| sample(frame.iter().copied().sum::<f32>() * inv)),
                        );
                    }

                    self.has_samples = true;
                    return Ok(true);
                }
                Err(SymphoniaError::DecodeError(_)) => {
                    decode_errors += 1;
                    if decode_errors > MAX_CONSECUTIVE_DECODE_ERRORS {
                        return Err(AudioError::Invalid);
                    }
                }
                Err(SymphoniaError::IoError(err)) if err.kind() == io::ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    return Ok(false);
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    self.sample_buf = None;
                }
                Err(SymphoniaError::Unsupported(_)) => return Err(AudioError::Unsupported),
                Err(_) => return Err(AudioError::Invalid),
            }
        }
    }
}

fn classify_open_error(err: SymphoniaError) -> AudioError {
    match err {
        SymphoniaError::Unsupported(_) => AudioError::Unsupported,
        SymphoniaError::IoError(io_err) if io_err.kind() == io::ErrorKind::PermissionDenied => {
            AudioError::PermissionDenied
        }
        SymphoniaError::IoError(io_err) if io_err.kind() == io::ErrorKind::UnexpectedEof => {
            AudioError::Invalid
        }
        SymphoniaError::IoError(_) => AudioError::Read,
        _ => AudioError::Invalid,
    }
}
