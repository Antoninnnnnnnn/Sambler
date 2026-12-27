//! Native Windows dialog, sleep inhibition and local Media Foundation reader.
//! All COM objects are created, used and released on dedicated OS threads,
//! never on Tokio's reused `spawn_blocking` thread pool.

use super::decode::AudioError;
use crate::i18n::{Locale, t};
use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};
use windows::{
    Win32::{
        Foundation::{
            E_ACCESSDENIED, E_FAIL, ERROR_ACCESS_DENIED, ERROR_CANCELLED, HWND, RPC_E_CHANGED_MODE,
            S_FALSE, S_OK, STG_E_ACCESSDENIED,
        },
        Media::MediaFoundation::*,
        System::{
            Com::{
                StructuredStorage::{PropVariantClear, PropVariantToUInt64},
                *,
            },
            LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
        },
        UI::Shell::{Common::COMDLG_FILTERSPEC, *},
    },
    core::{HSTRING, Interface, PCWSTR, w},
};

pub(super) struct Apartment {
    initialized: bool,
}

impl Apartment {
    pub(super) fn open(mode: COINIT) -> windows::core::Result<Self> {
        let hr = unsafe { CoInitializeEx(None, mode) };
        if hr == S_OK || hr == S_FALSE {
            // Both S_OK and S_FALSE incremented the thread COM refcount and
            // require a matching CoUninitialize on this thread.
            Ok(Self { initialized: true })
        } else if hr == RPC_E_CHANGED_MODE {
            // COM was already initialized in another apartment mode on this
            // thread: do not increment refcount and never call CoUninitialize.
            Ok(Self { initialized: false })
        } else {
            hr.ok()?;
            Ok(Self { initialized: true })
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

/// Prevents automatic Windows system sleep (without keeping the display awake)
/// for the lifetime of a transcription job. Uses a dedicated OS thread so
/// `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)` and the
/// restoring `SetThreadExecutionState(ES_CONTINUOUS)` always execute on the
/// exact same OS thread even across async task migrations.
pub(super) struct SleepInhibitor {
    stop: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl SleepInhibitor {
    pub(super) fn acquire() -> Self {
        let (tx, rx) = mpsc::channel::<()>();
        let worker = thread::Builder::new()
            .name("sambler-keep-awake".into())
            .spawn(move || {
                // SAFETY: SetThreadExecutionState only affects this thread's
                // system-idle timer; restored before the thread exits.
                unsafe {
                    let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
                }
                let _ = rx.recv();
                unsafe {
                    let _ = SetThreadExecutionState(ES_CONTINUOUS);
                }
            })
            .ok();
        Self {
            stop: Some(tx),
            worker,
        }
    }
}

impl Drop for SleepInhibitor {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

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

/// Open the modal Windows file picker on a dedicated STA OS thread. Concurrent
/// calls (e.g. double-clicking "Choisir un fichier") return `Ok(None)` instead
/// of opening two simultaneous dialogs.
pub(super) fn pick(owner: isize, locale: Locale) -> windows::core::Result<Option<PathBuf>> {
    let Some(_guard) = PickerGuard::try_acquire() else {
        return Ok(None);
    };
    let handle = thread::Builder::new()
        .name("sambler-file-picker".into())
        .spawn(move || pick_on_sta_thread(owner, locale))
        .map_err(|_| windows::core::Error::from_hresult(E_FAIL))?;
    handle
        .join()
        .map_err(|_| windows::core::Error::from_hresult(E_FAIL))?
}

fn pick_on_sta_thread(owner: isize, locale: Locale) -> windows::core::Result<Option<PathBuf>> {
    let _apartment = Apartment::open(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)?;
    let title = HSTRING::from(t(
        locale,
        "Choisir un fichier audio",
        "Choose an audio file",
    ));
    let filter_name = HSTRING::from(t(locale, "Fichiers audio", "Audio files"));
    let filter = HSTRING::from(super::decode::file_filter());
    // SAFETY: the COM apartment and filter strings outlive the dialog; HWND is
    // the borrowed owner supplied by Tauri. GetDisplayName allocates with CoTaskMem.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            dialog.GetOptions()?
                | FOS_FORCEFILESYSTEM
                | FOS_FILEMUSTEXIST
                | FOS_PATHMUSTEXIST
                | FOS_DONTADDTORECENT,
        )?;
        dialog.SetTitle(PCWSTR(title.as_ptr()))?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: PCWSTR(filter_name.as_ptr()),
            pszSpec: PCWSTR(filter.as_ptr()),
        }])?;
        match dialog.Show(Some(HWND(owner as *mut _))) {
            Ok(()) => (),
            Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            Err(error) => return Err(error),
        }
        let result = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = OsString::from_wide(result.as_wide());
        CoTaskMemFree(Some(result.0.cast()));
        Ok(Some(PathBuf::from(path)))
    }
}

/// Encode `path` as NUL-terminated UTF-16 for Win32 Shell APIs, adding the
/// `\\?\` (or `\\?\UNC\`) extended-length prefix for paths of 240+ code units.
pub(super) fn wide_path_for_win32(path: &Path) -> Vec<u16> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    const LONG_THRESHOLD: usize = 240;
    const SLASH: u16 = b'/' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    const COLON: u16 = b':' as u16;
    const QMARK: u16 = b'?' as u16;
    const DOT: u16 = b'.' as u16;

    let already_prefixed = wide.len() >= 4
        && wide[0] == BACKSLASH
        && wide[1] == BACKSLASH
        && (wide[2] == QMARK || wide[2] == DOT)
        && wide[3] == BACKSLASH;

    if wide.len() >= LONG_THRESHOLD && !already_prefixed {
        for unit in &mut wide {
            if *unit == SLASH {
                *unit = BACKSLASH;
            }
        }
        if wide.len() >= 2 && wide[0] == BACKSLASH && wide[1] == BACKSLASH {
            let mut prefixed: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
            prefixed.extend_from_slice(&wide[2..]);
            wide = prefixed;
        } else if wide.len() >= 2 && wide[1] == COLON {
            let mut prefixed: Vec<u16> = r"\\?\".encode_utf16().collect();
            prefixed.extend_from_slice(&wide);
            wide = prefixed;
        }
    }
    wide.push(0);
    wide
}

fn classify_stream_error(error: &windows::core::Error) -> AudioError {
    let code = error.code();
    if code == E_ACCESSDENIED
        || code == STG_E_ACCESSDENIED
        || code == ERROR_ACCESS_DENIED.to_hresult()
    {
        AudioError::PermissionDenied
    } else {
        // Includes missing file/path errors (STG_E_FILENOTFOUND, STG_E_PATHNOTFOUND,
        // ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND) and other stream I/O errors.
        AudioError::Read
    }
}

fn classify_mf_error(error: &windows::core::Error) -> AudioError {
    let code = error.code();
    if code == MF_E_INVALID_FILE_FORMAT
        || code == MF_E_INVALID_STREAM_DATA
        || code == MF_E_END_OF_STREAM
    {
        AudioError::Invalid
    } else if code == MF_E_INVALIDSTREAMNUMBER {
        AudioError::Empty
    } else {
        // Includes MF_E_UNSUPPORTED_BYTESTREAM_TYPE, MF_E_TOPO_CODEC_NOT_FOUND,
        // MF_E_INVALIDMEDIATYPE, MF_E_NO_MORE_TYPES, and other codec/format errors.
        AudioError::Unsupported
    }
}

/// Media Foundation is absent from the "N" and "KN" editions of Windows without
/// the Media Feature Pack. Both DLLs are delay-loaded (see `build.rs`) so that
/// Sambler starts there; calling into a missing one would crash the process.
/// The handles are kept: Media Foundation stays in use for the process lifetime.
fn media_foundation_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        [w!("mfplat.dll"), w!("mfreadwrite.dll")]
            .into_iter()
            .all(system_library_loads)
    })
}

fn system_library_loads(name: PCWSTR) -> bool {
    unsafe { LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_ok()
}

struct Foundation;
impl Foundation {
    fn start() -> windows::core::Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        }
        Ok(Self)
    }
}
impl Drop for Foundation {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}

const AUDIO_STREAM: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const MAX_BUFFER_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct MediaFile {
    reader: IMFSourceReader,
    pub rate: u32,
    channels: usize,
    has_samples: bool,
    eof: bool,
    pub duration_ms: Option<u64>,
    // Field order releases the reader before MFShutdown and CoUninitialize.
    _foundation: Foundation,
    _apartment: Apartment,
}

impl MediaFile {
    pub fn open(path: &Path, extension: &str) -> Result<Self, AudioError> {
        if !media_foundation_available() {
            return Err(AudioError::Unsupported);
        }
        let apartment = Apartment::open(COINIT_MULTITHREADED).map_err(|_| AudioError::Read)?;
        let foundation = Foundation::start().map_err(|_| AudioError::Unsupported)?;
        let name = wide_path_for_win32(path);
        let hint = HSTRING::from(format!("audio.{extension}"));
        // SAFETY: the paths are NUL terminated, and the COM and MF guards outlive
        // the reader. Hand MF a read-only local IStream, not a resolvable URL.
        unsafe {
            let file = SHCreateStreamOnFileEx(
                PCWSTR(name.as_ptr()),
                (STGM_READ | STGM_SHARE_DENY_WRITE).0,
                0,
                false,
                None::<&IStream>,
            )
            .map_err(|err| classify_stream_error(&err))?;
            let stream =
                MFCreateMFByteStreamOnStream(&file).map_err(|err| classify_mf_error(&err))?;
            stream
                .cast::<IMFAttributes>()
                .and_then(|attrs| attrs.SetString(&MF_BYTESTREAM_ORIGIN_NAME, &hint))
                .map_err(|err| classify_mf_error(&err))?;
            let reader = MFCreateSourceReaderFromByteStream(&stream, None::<&IMFAttributes>)
                .map_err(|err| classify_mf_error(&err))?;
            reader
                .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
                .map_err(|err| classify_mf_error(&err))?;
            reader
                .SetStreamSelection(AUDIO_STREAM, true)
                .map_err(|err| classify_mf_error(&err))?;
            let desired = MFCreateMediaType().map_err(|err| classify_mf_error(&err))?;
            desired
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(|err| classify_mf_error(&err))?;
            desired
                .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
                .map_err(|err| classify_mf_error(&err))?;
            desired
                .SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                .map_err(|err| classify_mf_error(&err))?;
            reader
                .SetCurrentMediaType(AUDIO_STREAM, None, &desired)
                .map_err(|err| classify_mf_error(&err))?;
            let (rate, channels) = Self::format(&reader).map_err(|err| classify_mf_error(&err))?;
            let duration_ms = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|mut value| {
                    let duration = PropVariantToUInt64(&value).ok().map(|ticks| ticks / 10_000);
                    let _ = PropVariantClear(&mut value);
                    duration.filter(|&ms| ms != 0)
                });
            Ok(Self {
                reader,
                rate,
                channels,
                has_samples: false,
                eof: false,
                duration_ms,
                _foundation: foundation,
                _apartment: apartment,
            })
        }
    }

    fn format(reader: &IMFSourceReader) -> windows::core::Result<(u32, usize)> {
        // SAFETY: all interfaces are owned and the calling COM thread is live.
        unsafe {
            let actual = reader.GetCurrentMediaType(AUDIO_STREAM)?;
            let rate = actual.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
            let channels = actual.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?;
            if rate == 0
                || channels == 0
                || channels > u32::from(u16::MAX)
                || actual.GetGUID(&MF_MT_SUBTYPE)? != MFAudioFormat_PCM
                || actual.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)? != 16
            {
                return Err(windows::core::Error::from_hresult(E_FAIL));
            }
            Ok((rate, channels as usize))
        }
    }

    pub fn read(&mut self, mono: &mut Vec<f32>) -> Result<bool, AudioError> {
        if self.eof {
            return Ok(false);
        }
        // SAFETY: these are synchronous MF calls on the creating COM thread.
        unsafe {
            let mut flags = 0;
            let mut sample = None;
            self.reader
                .ReadSample(
                    AUDIO_STREAM,
                    0,
                    None,
                    Some(&mut flags),
                    None,
                    Some(&mut sample),
                )
                .map_err(|_| AudioError::Read)?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(AudioError::Read);
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                let (new_rate, new_channels) =
                    Self::format(&self.reader).map_err(|_| AudioError::Invalid)?;
                if (new_rate, new_channels) != (self.rate, self.channels) {
                    if self.has_samples {
                        return Err(AudioError::Invalid);
                    }
                    // HE-AAC (SBR/PS) and VBR MP3 commonly refine their final
                    // sample rate / channel count before the first decoded sample.
                    self.rate = new_rate;
                    self.channels = new_channels;
                }
            }
            self.eof = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
            let Some(sample) = sample else {
                return Ok(!self.eof);
            };
            if sample.GetTotalLength().map_err(|_| AudioError::Read)? as usize > MAX_BUFFER_BYTES {
                return Err(AudioError::Invalid);
            }
            let buffer = sample
                .ConvertToContiguousBuffer()
                .map_err(|_| AudioError::Read)?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0;
            buffer
                .Lock(&mut ptr, None, Some(&mut len))
                .map_err(|_| AudioError::Read)?;
            let lock = BufferLock(&buffer);
            let frame = self.channels * 2;
            if len as usize > MAX_BUFFER_BYTES
                || !(len as usize).is_multiple_of(frame)
                || (ptr.is_null() && len != 0)
            {
                return Err(AudioError::Invalid);
            }
            if len != 0 {
                self.has_samples = true;
                // Lock guarantees `len` readable bytes for the life of this borrow.
                let bytes = std::slice::from_raw_parts(ptr, len as usize);
                let scale = 32768.0 * self.channels as f32;
                mono.extend(bytes.chunks_exact(frame).map(|frame| {
                    frame
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&pair| f32::from(i16::from_le_bytes(pair)))
                        .sum::<f32>()
                        / scale
                }));
            }
            drop(lock);
            Ok(true)
        }
    }
}

struct BufferLock<'a>(&'a IMFMediaBuffer);
impl Drop for BufferLock<'_> {
    fn drop(&mut self) {
        let _ = unsafe { self.0.Unlock() };
    }
}
