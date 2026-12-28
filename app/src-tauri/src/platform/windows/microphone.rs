//! Native Windows WASAPI microphone backend (zero CPAL dependency on Windows).
//!
//! Architecture:
//! - A persistent COM MTA worker (`sambler-wasapi-mta`) owns a single
//!   `IMMDeviceEnumerator` + `IMMNotificationClient` callback, caching active
//!   capture endpoint metadata, `WAVEFORMATEX` mix formats, and Bluetooth
//!   classification (`BTHENUM` / `BTHHFENUM` / HFP heuristics).
//! - All `inputs()` and endpoint resolution run on the dedicated MTA worker so
//!   Tokio blocking threads never suffer `RPC_E_CHANGED_MODE` collisions.
//! - Capture streams run on dedicated MMCSS `"Capture"` MTA threads using
//!   `IAudioClient2::SetClientProperties` (`AudioCategory_Speech` by default
//!   for hardware beamforming/AGC/noise suppression, or `AUDCLNT_STREAMOPTIONS_RAW`
//!   for studio USB/XLR microphones), initialized at the driver's native shared
//!   engine period via `IAudioClient::Initialize` (10 ms on Intel Smart Sound —
//!   zero mid-stream discontinuities) and 100% event-driven
//!   `WaitForMultipleObjectsEx` on `[control, audio]`.
//! - Supports `OnDemand`, `WarmAfterUse` (20 s quiet warm hold after normal
//!   `End::Finish` for < 1 ms chained attach), and `PreRoll` (300 ms zeroized
//!   RAM circular ring buffer, auto-suspended on Bluetooth endpoints).

use super::pcm::Converter;
use crate::{
    model::MicChoice,
    ports::{
        FaultCallback, MicError, MicInfo, MicStream, Microphone, PcmRate, PcmSink, SinkFactory,
    },
};
use std::{
    collections::HashMap,
    fmt,
    mem::{align_of, size_of},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering},
        mpsc::{self, Receiver, Sender, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Devices::FunctionDiscovery::{
            PKEY_Device_DeviceDesc, PKEY_Device_EnumeratorName, PKEY_Device_FriendlyName,
            PKEY_Device_InstanceId,
        },
        Foundation::{
            CloseHandle, E_ACCESSDENIED, E_NOINTERFACE, ERROR_NOT_FOUND, HANDLE, PROPERTYKEY,
            S_FALSE, S_OK, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Media::{
            Audio::{
                AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
                AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_ENDPOINT_CREATE_FAILED,
                AUDCLNT_E_RESOURCES_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING,
                AUDCLNT_E_UNSUPPORTED_FORMAT, AUDCLNT_E_WRONG_ENDPOINT_TYPE,
                AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                AUDCLNT_STREAMOPTIONS_NONE, AUDCLNT_STREAMOPTIONS_RAW, AudioCategory_Other,
                AudioCategory_Speech, AudioClientProperties, DEVICE_STATE, DEVICE_STATE_ACTIVE,
                EDataFlow, ERole, IAudioCaptureClient, IAudioClient, IAudioClient2, IMMDevice,
                IMMDeviceEnumerator, IMMEndpoint, IMMNotificationClient,
                IMMNotificationClient_Vtbl, MMDeviceEnumerator, PKEY_AudioEngine_DeviceFormat,
                WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eCommunications,
                eConsole,
            },
            KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE},
            Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT},
        },
        System::{
            Com::{
                CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
                CoUninitialize, STGM_READ,
                StructuredStorage::{PROPVARIANT, PropVariantClear, PropVariantToStringAlloc},
            },
            Threading::{
                AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
                INFINITE, ResetEvent, SetEvent, WaitForMultipleObjectsEx,
            },
        },
        UI::Shell::PropertiesSystem::IPropertyStore,
    },
    core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, PWSTR, w},
};
use zeroize::{Zeroize, Zeroizing};

const OPEN_TIMEOUT: Duration = Duration::from_secs(3);
const OPEN_CANCEL_SLICE: Duration = Duration::from_millis(10);
const LATE_OPEN_JOIN_BUDGET: Duration = Duration::from_millis(2_500);
const LATE_OPEN_JOIN_POLL: Duration = Duration::from_millis(20);
/// Longest wait for the first packet of a prepared stream, usually 25 ms.
const PREPARED_FIRST_PACKET: Duration = Duration::from_millis(500);
/// How long capture goes on after a normal stop. Windows voice processing
/// delivers sound late (185 to 190 ms measured on an Intel Smart Sound array,
/// `examples/mic_delay_probe.rs`): stopping sooner cuts the last word.
const SPEECH_TAIL_GRACE: Duration = Duration::from_millis(300);
const RAW_TAIL_GRACE: Duration = Duration::from_millis(120);
const TAIL_CHECK_SLICE: Duration = Duration::from_millis(15);
const PRIMING_WINDOW: Duration = Duration::from_millis(120);
const PRIMING_PACKETS: u32 = 6;
const CONSECUTIVE_DISCONTINUITY_LIMIT: u32 = 4;
const ROLLING_DISCONTINUITY_LIMIT: u32 = 8;
const ROLLING_DISCONTINUITY_WINDOW: Duration = Duration::from_secs(1);

/// How long `MicWarmMode::WarmAfterUse` keeps the WASAPI stream quietly running
/// after a normal `End::Finish` so back-to-back dictations attach in < 1 ms.
pub const WARM_AFTER_USE_TTL: Duration = Duration::from_secs(20);
/// Circular pre-roll capacity in RAM when `MicWarmMode::PreRoll` is armed.
pub const PRE_ROLL_CAPACITY_MS: usize = 300;
/// Maximum pre-roll history flushed into a newly attached dictation sink.
pub const PRE_ROLL_FLUSH_MS: usize = 220;

/// Sample representation reported by WASAPI `GetMixFormat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureSampleFormat {
    F32,
    I32,
    I24,
    I16,
    U16,
}

impl CaptureSampleFormat {
    fn bytes_per_sample(self) -> usize {
        match self {
            Self::F32 | Self::I32 => 4,
            Self::I24 => 3,
            Self::I16 | Self::U16 => 2,
        }
    }
}

impl fmt::Display for CaptureSampleFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::F32 => "f32",
            Self::I32 => "i32",
            Self::I24 => "i24",
            Self::I16 => "i16",
            Self::U16 => "u16",
        })
    }
}

/// Audio format only, for the local diagnostic harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: CaptureSampleFormat,
    pub output_rate: PcmRate,
}

/// Privacy-safe opt-in standby mode for faster microphone attachment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MicWarmMode {
    /// Zero capture when idle (endpoint & format metadata remain cached).
    #[default]
    OnDemand,
    /// After a normal `End::Finish` (never after Abort/Lock/Protected), keep
    /// the WASAPI stream running quietly (discarding packets) for 20 seconds so
    /// chained dictations (especially Bluetooth HFP) attach in < 1 ms.
    WarmAfterUse,
    /// While armed (`consent && enabled`) on a non-Bluetooth device, keep a
    /// 300 ms zeroized RAM circular ring buffer and flush up to ~220 ms into
    /// each newly attached take in < 1 ms. Auto-suspended on Bluetooth devices.
    PreRoll,
}

/// WASAPI audio processing mode applied via `IAudioClient2::SetClientProperties`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MicAudioMode {
    /// Windows speech capture (`AudioCategory_Speech`): enables hardware
    /// beamforming, AGC and noise suppression on laptop microphone arrays.
    #[default]
    Speech,
    /// Unprocessed signal (`AUDCLNT_STREAMOPTIONS_RAW`): bypasses Windows APOs
    /// for studio USB/XLR microphones with dedicated hardware gain.
    Raw,
}

impl MicAudioMode {
    fn to_u8(self) -> u8 {
        match self {
            Self::Speech => 0,
            Self::Raw => 1,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Raw,
            _ => Self::Speech,
        }
    }
}

/// Live standby state reported for UI honesty.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StandbyStatus {
    #[default]
    Off,
    Active,
    SuspendedBluetooth,
}

impl StandbyStatus {
    fn to_u8(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Active => 1,
            Self::SuspendedBluetooth => 2,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Active,
            2 => Self::SuspendedBluetooth,
            _ => Self::Off,
        }
    }
}

pub struct WasapiMicrophone {
    // Lazily started persistent COM MTA worker holding IMMDeviceEnumerator
    // + IMMNotificationClient + endpoint metadata cache.
    mta: Mutex<Option<MtaHandle>>,
    // Coordinated WarmAfterUse / PreRoll standby owner (lock never held across waits).
    standby: Arc<StandbyCoordinator>,
}

impl Default for WasapiMicrophone {
    fn default() -> Self {
        Self::new()
    }
}

impl WasapiMicrophone {
    pub fn new() -> Self {
        Self {
            mta: Mutex::new(None),
            standby: Arc::new(StandbyCoordinator::default()),
        }
    }

    /// Join any detached workers from earlier timed-out or cancelled opens and
    /// disarm standby cleanly (used during application shutdown). Bounded so a
    /// genuinely wedged USB/Bluetooth audio driver cannot hang shutdown forever.
    pub(crate) fn join_late_open(&self) {
        self.disarm_standby();
        self.standby.join_late_opens(LATE_OPEN_JOIN_BUDGET);
    }

    /// Update the WASAPI audio processing mode (`Speech` vs `Raw`) immediately
    /// (also used by `start_mic_test` even before consent/standby is armed).
    pub fn set_audio_mode(&self, audio_mode: MicAudioMode) {
        if let Some(worker) = self.standby.set_audio_mode(audio_mode) {
            self.standby.retire(worker);
        }
    }

    /// Configure standby warm mode (`OnDemand`, `WarmAfterUse`, or `PreRoll`)
    /// and WASAPI audio processing mode (`Speech` or `Raw`).
    /// Safe to call from any thread; returns quickly without blocking on audio I/O.
    pub fn configure_standby(
        &self,
        mode: MicWarmMode,
        audio_mode: MicAudioMode,
        choice: MicChoice,
        allowed: bool,
    ) {
        let (old_worker, expected_epoch, expected_seq) =
            self.standby
                .update_config(mode, audio_mode, choice.clone(), allowed);
        if let Some(worker) = old_worker {
            // Non-blocking: a slow audio driver never delays disarming.
            self.standby.retire(worker);
        }
        if !allowed || mode == MicWarmMode::OnDemand {
            self.standby.clear_status_if_idle();
            return;
        }
        if mode == MicWarmMode::WarmAfterUse {
            self.standby.clear_status_if_idle();
        }
        // PreRoll listens from now on; WarmAfterUse only prepares the stream.
        self.arm_standby_for(&choice, audio_mode, expected_epoch, expected_seq);
    }

    /// Immediately disallow standby, signal any active standby capture worker
    /// to stop & zeroize its pre-roll ring buffer, and defer thread join off
    /// the critical Lock / Suspend / Protected / Consent-revoked path.
    pub fn disarm_standby(&self) {
        if let Some(worker) = self.standby.disarm() {
            self.standby.retire(worker);
        }
        self.standby.reap_finished_late_opens();
    }

    /// Current standby status (`Off`, `Active`, or `SuspendedBluetooth`).
    pub fn standby_status(&self) -> StandbyStatus {
        self.standby.status()
    }

    /// Returns `true` if the resolved capture endpoint is a Bluetooth device
    /// (detected via `PKEY_Device_EnumeratorName` / instance ID / HFP heuristics).
    pub fn is_device_bluetooth(&self, choice: &MicChoice) -> bool {
        let Ok(mta) = self.ensure_mta() else {
            return false;
        };
        mta.resolve_meta(choice)
            .map(|ep| ep.is_bluetooth)
            .unwrap_or(false)
    }

    /// Open a microphone stream with cooperative cancellation via `live`.
    /// When `live` becomes `false` during a slow open (e.g. Bluetooth SCO),
    /// returns `Err(MicError::OpenTimeout)` within ~10 ms while safely unwinding
    /// the background open thread.
    pub fn open_cancellable(
        &self,
        choice: &MicChoice,
        sink_for: SinkFactory,
        on_fault: FaultCallback,
        live: Arc<AtomicBool>,
    ) -> Result<Box<dyn MicStream>, MicError> {
        self.open_with_format_cancellable(choice, sink_for, on_fault, live)
            .map(|(stream, _)| stream)
    }

    pub fn open_with_format(
        &self,
        choice: &MicChoice,
        sink_for: SinkFactory,
        on_fault: FaultCallback,
    ) -> Result<(Box<dyn MicStream>, CaptureFormat), MicError> {
        self.open_with_format_cancellable(
            choice,
            sink_for,
            on_fault,
            Arc::new(AtomicBool::new(true)),
        )
    }

    pub fn open_with_format_cancellable(
        &self,
        choice: &MicChoice,
        sink_for: SinkFactory,
        on_fault: FaultCallback,
        live: Arc<AtomicBool>,
    ) -> Result<(Box<dyn MicStream>, CaptureFormat), MicError> {
        self.standby.reap_finished_late_opens();
        if !live.load(Ordering::Acquire) {
            return Err(MicError::OpenTimeout);
        }
        let mta = self.ensure_mta()?;
        // Resolve endpoint metadata only so IMMDevice never leaves an MTA thread.
        let meta = mta.resolve_meta(choice)?;
        if !live.load(Ordering::Acquire) {
            return Err(MicError::OpenTimeout);
        }

        let open_epoch = self.standby.disarm_epoch();
        let audio_mode = self.standby.audio_mode();
        // Fast path (< 1 ms): attach directly to an already-running standby stream
        // if it matches the target endpoint and WASAPI processing mode.
        let mut sink_for = Some(sink_for);
        let mut on_fault = Some(on_fault);
        if let Some(worker) = self.standby.take_worker_for(&meta.id, audio_mode) {
            let callbacks: AttachCallbacks = Arc::new(Mutex::new(Some((
                sink_for.take().unwrap(),
                on_fault.take().unwrap(),
            ))));
            let (attached_tx, attached_rx) = mpsc::sync_channel(1);
            let sent = worker.cmd_tx.send(WorkerCmd::Attach {
                callbacks: callbacks.clone(),
                live: live.clone(),
                open_epoch,
                attached_tx,
            });
            if sent.is_ok() {
                worker.control_event.signal();
                let deadline = Instant::now() + OPEN_TIMEOUT;
                match wait_cancellable(&attached_rx, &live, deadline) {
                    WaitResult::Value(Ok(format)) => {
                        return Ok((
                            Box::new(Running {
                                worker: Some(worker),
                                standby: self.standby.clone(),
                                open_epoch,
                            }),
                            format,
                        ));
                    }
                    // The worker may have refused the attachment and gone on in
                    // standby (cancelled take): tell it to stop, or this join
                    // would never return.
                    WaitResult::Value(Err(AttachError::StreamError(err))) => {
                        self.standby.stop_worker(worker);
                        return Err(err);
                    }
                    WaitResult::Value(Err(AttachError::StaleFallback)) => {
                        self.standby.stop_worker(worker);
                        if let Some((sf, of)) =
                            callbacks.lock().unwrap_or_else(|e| e.into_inner()).take()
                        {
                            sink_for = Some(sf);
                            on_fault = Some(of);
                        }
                    }
                    WaitResult::Cancelled => {
                        let _ = callbacks.lock().unwrap_or_else(|e| e.into_inner()).take();
                        let _ = worker.cmd_tx.send(WorkerCmd::CancelOpen);
                        worker.control_event.signal();
                        self.standby.push_late_open(worker.thread);
                        return Err(MicError::OpenTimeout);
                    }
                    WaitResult::Disconnected => {
                        // Warm worker expired concurrently before processing Attach:
                        // recover callbacks and fall through seamlessly to cold open.
                        worker.join_only();
                        if let Some((sf, of)) =
                            callbacks.lock().unwrap_or_else(|e| e.into_inner()).take()
                        {
                            sink_for = Some(sf);
                            on_fault = Some(of);
                        } else {
                            return Err(MicError::Disconnected);
                        }
                    }
                }
            } else {
                // Worker already exited before receiving Attach: recover callbacks!
                worker.join_only();
                if let Some((sf, of)) = callbacks.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    sink_for = Some(sf);
                    on_fault = Some(of);
                }
            }
        } else if let Some(other_worker) = self.standby.take_any_worker() {
            // Avoid contending with a standby stream on a different endpoint.
            self.standby.stop_worker(other_worker);
        }

        let Some(sink_for) = sink_for else {
            return Err(MicError::Other);
        };
        let Some(on_fault) = on_fault else {
            return Err(MicError::Other);
        };

        // Cold open path: spawn a dedicated MMCSS MTA capture worker that resolves
        // its own IMMDevice directly on the MTA thread.
        let control_event = Arc::new(EventHandle::new_manual().map_err(|_| MicError::Other)?);
        let exiting = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let deadline = Instant::now() + OPEN_TIMEOUT;
        let worker_event = control_event.clone();
        let worker_exiting = exiting.clone();
        let worker_live = live.clone();
        let worker_standby = self.standby.clone();
        let worker_mta = mta.clone();
        let worker_choice = choice.clone();

        let thread = thread::Builder::new()
            .name("sambler-wasapi-capture".into())
            .spawn(move || {
                run_capture_worker(
                    EndpointTarget::Choice(worker_choice),
                    audio_mode,
                    WorkerStart::Active {
                        sink_for,
                        on_fault,
                        live: worker_live,
                        open_epoch,
                        ready_tx,
                        deadline,
                    },
                    cmd_rx,
                    worker_event,
                    worker_exiting,
                    worker_standby,
                    worker_mta,
                );
            })
            .map_err(|_| MicError::Other)?;

        match wait_cancellable(&ready_rx, &live, deadline) {
            WaitResult::Value(Ok(ready)) => {
                let worker = StandbyWorkerHandle {
                    endpoint_id: ready.endpoint_id,
                    audio_mode,
                    is_bluetooth: ready.is_bluetooth,
                    cmd_tx,
                    control_event,
                    exiting,
                    thread,
                };
                Ok((
                    Box::new(Running {
                        worker: Some(worker),
                        standby: self.standby.clone(),
                        open_epoch,
                    }),
                    ready.format,
                ))
            }
            WaitResult::Value(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            WaitResult::Cancelled => {
                let _ = cmd_tx.send(WorkerCmd::CancelOpen);
                control_event.signal();
                self.standby.push_late_open(thread);
                Err(MicError::OpenTimeout)
            }
            WaitResult::Disconnected => {
                let _ = thread.join();
                Err(MicError::Other)
            }
        }
    }

    fn arm_standby_for(
        &self,
        choice: &MicChoice,
        audio_mode: MicAudioMode,
        expected_epoch: u64,
        expected_seq: u64,
    ) {
        if !self
            .standby
            .is_standby_current(expected_epoch, expected_seq)
        {
            return;
        }
        let Ok(mta) = self.ensure_mta() else {
            self.standby.clear_status_if_idle();
            return;
        };
        let Ok(meta) = mta.resolve_meta(choice) else {
            self.standby.clear_status_if_idle();
            return;
        };
        if !self
            .standby
            .is_standby_current(expected_epoch, expected_seq)
        {
            return;
        }
        self.standby.note_standby_endpoint(&meta.id, expected_seq);
        if meta.is_bluetooth {
            if let Some(old) = self.standby.take_any_worker_if_seq(expected_seq) {
                self.standby.retire(old);
            }
            self.standby.set_status_if_preroll_current(
                expected_epoch,
                expected_seq,
                StandbyStatus::SuspendedBluetooth,
            );
            return;
        }
        if self.standby.has_worker_for(&meta.id, audio_mode) {
            self.standby.set_status_if_preroll_current(
                expected_epoch,
                expected_seq,
                StandbyStatus::Active,
            );
            return;
        }
        if let Some(old) = self.standby.take_any_worker_if_seq(expected_seq) {
            self.standby.retire(old);
        }
        if !self
            .standby
            .is_standby_current(expected_epoch, expected_seq)
        {
            return;
        }
        spawn_standby_worker(
            EndpointTarget::Choice(choice.clone()),
            meta.id,
            audio_mode,
            meta.is_bluetooth,
            self.standby.clone(),
            mta,
            expected_epoch,
            expected_seq,
        );
    }

    fn ensure_mta(&self) -> Result<MtaHandle, MicError> {
        let mut slot = self.mta.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = slot.as_ref() {
            return Ok(handle.clone());
        }
        let handle = MtaHandle::spawn(self.standby.clone())?;
        *slot = Some(handle.clone());
        Ok(handle)
    }
}

impl Drop for WasapiMicrophone {
    fn drop(&mut self) {
        self.join_late_open();
        let mta = self.mta.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = mta {
            handle.shutdown();
        }
    }
}

impl Microphone for WasapiMicrophone {
    fn inputs(&self) -> Result<Vec<MicInfo>, MicError> {
        let mta = self.ensure_mta()?;
        mta.inputs()
    }

    fn open(
        &self,
        choice: &MicChoice,
        sink_for: SinkFactory,
        on_fault: FaultCallback,
    ) -> Result<Box<dyn MicStream>, MicError> {
        self.open_with_format(choice, sink_for, on_fault)
            .map(|(stream, _)| stream)
    }
}

// ---------------------------------------------------------------------------
// Cooperative bounded wait helper
// ---------------------------------------------------------------------------

enum WaitResult<T> {
    Value(T),
    Cancelled,
    Disconnected,
}

fn wait_cancellable<T>(rx: &Receiver<T>, live: &AtomicBool, deadline: Instant) -> WaitResult<T> {
    loop {
        if !live.load(Ordering::Acquire) {
            return WaitResult::Cancelled;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return WaitResult::Cancelled;
        }
        match rx.recv_timeout(remaining.min(OPEN_CANCEL_SLICE)) {
            Ok(val) => return WaitResult::Value(val),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return WaitResult::Disconnected,
        }
    }
}

// ---------------------------------------------------------------------------
// RAII Win32 helpers
// ---------------------------------------------------------------------------

struct ComMtaGuard {
    should_uninit: bool,
}

impl ComMtaGuard {
    fn enter() -> Result<Self, HRESULT> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else {
            Err(hr)
        }
    }
}

impl Drop for ComMtaGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

struct MmcssGuard(Option<HANDLE>);

impl MmcssGuard {
    fn promote_capture() -> Self {
        let mut task_index = 0u32;
        let handle = unsafe { AvSetMmThreadCharacteristicsW(w!("Capture"), &mut task_index).ok() };
        Self(handle)
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(handle);
            }
        }
    }
}

struct EventHandle(HANDLE);

// SAFETY: Win32 event HANDLEs are thread-safe kernel objects; closing happens
// exclusively when the owning Arc<EventHandle> drops after all users finish.
unsafe impl Send for EventHandle {}
unsafe impl Sync for EventHandle {}

impl EventHandle {
    fn new_auto() -> windows::core::Result<Self> {
        let h = unsafe { CreateEventW(None, false, false, PCWSTR::null())? };
        Ok(Self(h))
    }

    fn new_manual() -> windows::core::Result<Self> {
        let h = unsafe { CreateEventW(None, true, false, PCWSTR::null())? };
        Ok(Self(h))
    }

    fn raw(&self) -> HANDLE {
        self.0
    }

    fn signal(&self) {
        unsafe {
            let _ = SetEvent(self.0);
        }
    }

    fn reset(&self) {
        unsafe {
            let _ = ResetEvent(self.0);
        }
    }
}

impl Drop for EventHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct CoTaskMemPtr<T>(*mut T);

impl<T> CoTaskMemPtr<T> {
    fn as_ptr(&self) -> *const T {
        self.0
    }
}

impl<T> Drop for CoTaskMemPtr<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0.cast())) };
        }
    }
}

struct OwnedPropVariant(PROPVARIANT);

impl Drop for OwnedPropVariant {
    fn drop(&mut self) {
        unsafe {
            let _ = PropVariantClear(&mut self.0);
        }
    }
}

/// Wrapper to transfer an MTA `IMMDevice` directly between COM MTA threads.
/// Never drop on a non-MTA thread unless no COM teardown is in progress.
struct SendImmDevice(IMMDevice);

// SAFETY: All WASAPI threads in this module enter COINIT_MULTITHREADED (the
// single process-wide MTA), where free-threaded COM interfaces require no marshaling.
unsafe impl Send for SendImmDevice {}

// ---------------------------------------------------------------------------
// Persistent MTA Metadata Worker & IMMNotificationClient
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct CachedFormat {
    audio_mode: MicAudioMode,
    raw_bytes: Vec<u8>,
    parsed: CaptureFormat,
}

#[derive(Clone)]
struct CachedEndpoint {
    name: String,
    is_bluetooth: bool,
    format: Option<CachedFormat>,
}

#[derive(Clone, Debug)]
struct ResolvedMeta {
    id: String,
    #[allow(dead_code)]
    format: Option<CaptureFormat>,
    is_bluetooth: bool,
}

struct ResolvedEndpoint {
    id: String,
    device: SendImmDevice,
    is_bluetooth: bool,
    cached_format: Option<CachedFormat>,
    missing_error: MicError,
}

enum EndpointTarget {
    Resolved(ResolvedEndpoint),
    Choice(MicChoice),
}

#[derive(Clone)]
struct MtaHandle {
    tx: Sender<MtaCmd>,
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}

enum MtaCmd {
    ListInputs(SyncSender<Result<Vec<MicInfo>, MicError>>),
    ResolveMeta {
        choice: MicChoice,
        reply: SyncSender<Result<ResolvedMeta, MicError>>,
    },
    Resolve {
        choice: MicChoice,
        reply: SyncSender<Result<ResolvedEndpoint, MicError>>,
    },
    UpdateCachedFormat {
        id: String,
        format: CachedFormat,
    },
    EndpointNotification {
        default_capture_changed: bool,
        device_id: Option<String>,
        invalidate_all: bool,
        /// The user picked another sample rate for this device: Windows
        /// invalidates the streams that run on it.
        format_changed: bool,
    },
    Shutdown,
}

impl MtaHandle {
    fn spawn(standby: Arc<StandbyCoordinator>) -> Result<Self, MicError> {
        let (tx, rx) = mpsc::channel::<MtaCmd>();
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), MicError>>(1);
        let notify_tx = tx.clone();
        let thread = thread::Builder::new()
            .name("sambler-wasapi-mta".into())
            .spawn(move || {
                run_mta_worker(rx, notify_tx, standby, init_tx);
            })
            .map_err(|_| MicError::Other)?;
        match init_rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                tx,
                thread: Arc::new(Mutex::new(Some(thread))),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = tx.send(MtaCmd::Shutdown);
                let _ = thread.join();
                Err(MicError::Other)
            }
        }
    }

    fn inputs(&self) -> Result<Vec<MicInfo>, MicError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(MtaCmd::ListInputs(tx))
            .map_err(|_| MicError::Other)?;
        rx.recv_timeout(OPEN_TIMEOUT)
            .map_err(|_| MicError::OpenTimeout)?
    }

    fn resolve_meta(&self, choice: &MicChoice) -> Result<ResolvedMeta, MicError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(MtaCmd::ResolveMeta {
                choice: choice.clone(),
                reply: tx,
            })
            .map_err(|_| MicError::Other)?;
        rx.recv_timeout(OPEN_TIMEOUT)
            .map_err(|_| MicError::OpenTimeout)?
    }

    fn resolve(&self, choice: &MicChoice) -> Result<ResolvedEndpoint, MicError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(MtaCmd::Resolve {
                choice: choice.clone(),
                reply: tx,
            })
            .map_err(|_| MicError::Other)?;
        rx.recv_timeout(OPEN_TIMEOUT)
            .map_err(|_| MicError::OpenTimeout)?
    }

    fn update_cached_format(&self, id: String, format: CachedFormat) {
        let _ = self.tx.send(MtaCmd::UpdateCachedFormat { id, format });
    }

    fn shutdown(&self) {
        let _ = self.tx.send(MtaCmd::Shutdown);
        let handle = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

#[repr(C)]
struct EndpointNotifierCom {
    vtbl: *const IMMNotificationClient_Vtbl,
    ref_count: AtomicU32,
    tx: Sender<MtaCmd>,
}

impl EndpointNotifierCom {
    const VTBL: IMMNotificationClient_Vtbl = IMMNotificationClient_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: Self::query_interface,
            AddRef: Self::add_ref,
            Release: Self::release,
        },
        OnDeviceStateChanged: Self::on_device_state_changed,
        OnDeviceAdded: Self::on_device_added,
        OnDeviceRemoved: Self::on_device_removed,
        OnDefaultDeviceChanged: Self::on_default_device_changed,
        OnPropertyValueChanged: Self::on_property_value_changed,
    };

    fn into_interface(tx: Sender<MtaCmd>) -> IMMNotificationClient {
        let boxed = Box::new(Self {
            vtbl: &Self::VTBL,
            ref_count: AtomicU32::new(1),
            tx,
        });
        unsafe { IMMNotificationClient::from_raw(Box::into_raw(boxed).cast()) }
    }

    fn pwstr_to_string(ptr: PCWSTR) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        unsafe { ptr.to_string().ok() }
    }

    unsafe extern "system" fn query_interface(
        this: *mut core::ffi::c_void,
        iid: *const GUID,
        ppv: *mut *mut core::ffi::c_void,
    ) -> HRESULT {
        if ppv.is_null() {
            return E_NOINTERFACE;
        }
        if !iid.is_null() {
            let requested = unsafe { *iid };
            if requested == IUnknown::IID || requested == IMMNotificationClient::IID {
                unsafe {
                    Self::add_ref(this);
                    *ppv = this;
                }
                return S_OK;
            }
        }
        unsafe { *ppv = ptr::null_mut() };
        E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut core::ffi::c_void) -> u32 {
        let me = unsafe { &*(this.cast::<Self>()) };
        me.ref_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut core::ffi::c_void) -> u32 {
        let me = unsafe { &*(this.cast::<Self>()) };
        let prev = me.ref_count.fetch_sub(1, Ordering::Release);
        if prev == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            unsafe {
                drop(Box::from_raw(this.cast::<Self>()));
            }
        }
        prev - 1
    }

    unsafe extern "system" fn on_device_state_changed(
        this: *mut core::ffi::c_void,
        pwstrdeviceid: PCWSTR,
        _dwnewstate: DEVICE_STATE,
    ) -> HRESULT {
        let me = unsafe { &*(this.cast::<Self>()) };
        let _ = me.tx.send(MtaCmd::EndpointNotification {
            default_capture_changed: false,
            device_id: Self::pwstr_to_string(pwstrdeviceid),
            invalidate_all: true,
            format_changed: false,
        });
        S_OK
    }

    unsafe extern "system" fn on_device_added(
        this: *mut core::ffi::c_void,
        pwstrdeviceid: PCWSTR,
    ) -> HRESULT {
        let me = unsafe { &*(this.cast::<Self>()) };
        let _ = me.tx.send(MtaCmd::EndpointNotification {
            default_capture_changed: false,
            device_id: Self::pwstr_to_string(pwstrdeviceid),
            invalidate_all: true,
            format_changed: false,
        });
        S_OK
    }

    unsafe extern "system" fn on_device_removed(
        this: *mut core::ffi::c_void,
        pwstrdeviceid: PCWSTR,
    ) -> HRESULT {
        let me = unsafe { &*(this.cast::<Self>()) };
        let _ = me.tx.send(MtaCmd::EndpointNotification {
            default_capture_changed: false,
            device_id: Self::pwstr_to_string(pwstrdeviceid),
            invalidate_all: true,
            format_changed: false,
        });
        S_OK
    }

    unsafe extern "system" fn on_default_device_changed(
        this: *mut core::ffi::c_void,
        flow: EDataFlow,
        role: ERole,
        pwstrdefaultdeviceid: PCWSTR,
    ) -> HRESULT {
        if flow == eCapture && (role == eConsole || role == eCommunications) {
            let me = unsafe { &*(this.cast::<Self>()) };
            let _ = me.tx.send(MtaCmd::EndpointNotification {
                default_capture_changed: true,
                device_id: Self::pwstr_to_string(pwstrdefaultdeviceid),
                invalidate_all: true,
                format_changed: false,
            });
        }
        S_OK
    }

    unsafe extern "system" fn on_property_value_changed(
        this: *mut core::ffi::c_void,
        pwstrdeviceid: PCWSTR,
        key: PROPERTYKEY,
    ) -> HRESULT {
        let format_changed = key == PKEY_AudioEngine_DeviceFormat;
        let relevant = format_changed
            || key == PKEY_Device_FriendlyName
            || key == PKEY_Device_DeviceDesc
            || key == PKEY_Device_EnumeratorName;
        if relevant {
            let me = unsafe { &*(this.cast::<Self>()) };
            let _ = me.tx.send(MtaCmd::EndpointNotification {
                default_capture_changed: false,
                device_id: Self::pwstr_to_string(pwstrdeviceid),
                // As a topology change: pre-roll has to start again.
                invalidate_all: format_changed,
                format_changed,
            });
        }
        S_OK
    }
}

#[derive(Default)]
struct MtaCache {
    default_id: Option<Option<String>>,
    default_device: Option<IMMDevice>,
    devices: HashMap<String, IMMDevice>,
    meta: HashMap<String, CachedEndpoint>,
    inputs_snapshot: Option<Vec<MicInfo>>,
}

impl MtaCache {
    fn invalidate_all(&mut self) {
        self.default_id = None;
        self.default_device = None;
        self.devices.clear();
        self.meta.clear();
        self.inputs_snapshot = None;
    }

    fn invalidate_device(&mut self, id: &str) {
        if self.default_id.as_ref().and_then(|opt| opt.as_deref()) == Some(id) {
            self.default_id = None;
            self.default_device = None;
        }
        self.devices.remove(id);
        self.meta.remove(id);
        self.inputs_snapshot = None;
    }
}

fn run_mta_worker(
    rx: Receiver<MtaCmd>,
    notify_tx: Sender<MtaCmd>,
    standby: Arc<StandbyCoordinator>,
    init_tx: SyncSender<Result<(), MicError>>,
) {
    let Ok(_com) = ComMtaGuard::enter() else {
        let _ = init_tx.send(Err(MicError::Other));
        return;
    };
    let enumerator: IMMDeviceEnumerator =
        match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(e) => e,
            Err(err) => {
                let _ = init_tx.send(Err(map_hresult(err.code(), MicError::NoInput, None)));
                return;
            }
        };
    let notifier: IMMNotificationClient = EndpointNotifierCom::into_interface(notify_tx.clone());
    let register = || unsafe { enumerator.RegisterEndpointNotificationCallback(&notifier) }.is_ok();
    let mut registered = register();
    let _ = init_tx.send(Ok(()));

    let mut cache = MtaCache::default();
    let self_handle = MtaHandle {
        tx: notify_tx,
        thread: Arc::new(Mutex::new(None)),
    };

    while let Ok(cmd) = rx.recv() {
        if !registered {
            // Nobody reports device changes: trust nothing cached so far.
            registered = register();
            cache.invalidate_all();
        }
        match cmd {
            MtaCmd::ListInputs(reply) => {
                let result = list_capture_inputs(&enumerator, &mut cache);
                let _ = reply.send(result);
            }
            MtaCmd::ResolveMeta { choice, reply } => {
                let result = resolve_endpoint_meta(&enumerator, &mut cache, &choice);
                let _ = reply.send(result);
            }
            MtaCmd::Resolve { choice, reply } => {
                let result = resolve_endpoint(&enumerator, &mut cache, &choice);
                let _ = reply.send(result);
            }
            MtaCmd::UpdateCachedFormat { id, format } => {
                if let Some(entry) = cache.meta.get_mut(&id) {
                    entry.format = Some(format);
                }
            }
            MtaCmd::EndpointNotification {
                default_capture_changed,
                device_id,
                invalidate_all,
                format_changed,
            } => {
                if format_changed
                    && let Some(worker) = device_id
                        .as_deref()
                        .and_then(|id| standby.take_worker_on(id))
                {
                    // Its stream is dead or about to be, whatever it says.
                    standby.retire(worker);
                    standby.clear_status_if_idle();
                }
                if invalidate_all {
                    cache.invalidate_all();
                } else if let Some(id) = device_id.as_deref() {
                    cache.invalidate_device(id);
                }
                if default_capture_changed || invalidate_all {
                    refresh_standby_on_topology_change(
                        &enumerator,
                        &mut cache,
                        &standby,
                        &self_handle,
                    );
                }
            }
            MtaCmd::Shutdown => break,
        }
    }

    // Drop all cached COM objects before unregistering and calling CoUninitialize.
    cache.invalidate_all();
    if registered {
        unsafe {
            let _ = enumerator.UnregisterEndpointNotificationCallback(&notifier);
        }
    }
    drop(notifier);
    drop(enumerator);
}

/// Runs on the MTA thread, on which capture workers wait for their endpoint: it
/// must never wait for them in turn.
fn refresh_standby_on_topology_change(
    enumerator: &IMMDeviceEnumerator,
    cache: &mut MtaCache,
    standby: &Arc<StandbyCoordinator>,
    mta: &MtaHandle,
) {
    let Some((mode, audio_mode, choice, expected_epoch, expected_seq)) =
        standby.active_config_if_allowed()
    else {
        return;
    };
    match mode {
        MicWarmMode::OnDemand => {}
        MicWarmMode::WarmAfterUse => {
            if matches!(choice, MicChoice::SystemDefault) {
                if let Some(worker) = standby.take_any_worker_if_seq(expected_seq) {
                    standby.retire(worker);
                }
                standby.clear_status_if_idle();
            }
            let resolved = resolve_endpoint(enumerator, cache, &choice).ok();
            if let Some(resolved) = &resolved {
                standby.note_standby_endpoint(&resolved.id, expected_seq);
            }
            if let Some(resolved) = resolved
                && !resolved.is_bluetooth
                && !standby.has_worker_for(&resolved.id, audio_mode)
            {
                let endpoint_id = resolved.id.clone();
                spawn_standby_worker(
                    EndpointTarget::Resolved(resolved),
                    endpoint_id,
                    audio_mode,
                    false,
                    standby.clone(),
                    mta.clone(),
                    expected_epoch,
                    expected_seq,
                );
            }
        }
        MicWarmMode::PreRoll => match resolve_endpoint(enumerator, cache, &choice) {
            Ok(resolved) => {
                if !standby.is_preroll_current(expected_epoch, expected_seq) {
                    drop(resolved);
                    return;
                }
                standby.note_standby_endpoint(&resolved.id, expected_seq);
                if resolved.is_bluetooth {
                    drop(resolved);
                    if let Some(worker) = standby.take_any_worker_if_seq(expected_seq) {
                        standby.retire(worker);
                    }
                    standby.set_status_if_preroll_current(
                        expected_epoch,
                        expected_seq,
                        StandbyStatus::SuspendedBluetooth,
                    );
                } else if !standby.has_worker_for(&resolved.id, audio_mode) {
                    if let Some(worker) = standby.take_any_worker_if_seq(expected_seq) {
                        standby.retire(worker);
                    }
                    if !standby.is_preroll_current(expected_epoch, expected_seq) {
                        drop(resolved);
                        return;
                    }
                    let endpoint_id = resolved.id.clone();
                    let is_bluetooth = resolved.is_bluetooth;
                    spawn_standby_worker(
                        EndpointTarget::Resolved(resolved),
                        endpoint_id,
                        audio_mode,
                        is_bluetooth,
                        standby.clone(),
                        mta.clone(),
                        expected_epoch,
                        expected_seq,
                    );
                } else {
                    drop(resolved);
                    standby.set_status_if_preroll_current(
                        expected_epoch,
                        expected_seq,
                        StandbyStatus::Active,
                    );
                }
            }
            Err(_) => {
                if standby.is_preroll_current(expected_epoch, expected_seq) {
                    if let Some(worker) = standby.take_any_worker_if_seq(expected_seq) {
                        standby.retire(worker);
                    }
                    standby.clear_status_if_idle();
                }
            }
        },
    }
}

fn device_id_string(device: &IMMDevice) -> Result<String, MicError> {
    let raw: PWSTR =
        unsafe { device.GetId() }.map_err(|e| map_hresult(e.code(), MicError::Other, None))?;
    let _guard = CoTaskMemPtr(raw.0);
    unsafe { raw.to_string() }.map_err(|_| MicError::Other)
}

fn read_prop_string(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    let val = OwnedPropVariant(unsafe { store.GetValue(key) }.ok()?);
    let raw = unsafe { PropVariantToStringAlloc(&val.0) }.ok()?;
    let _guard = CoTaskMemPtr(raw.0);
    let text = unsafe { raw.to_string() }.ok()?;
    if text.is_empty() { None } else { Some(text) }
}

fn inspect_device_meta(device: &IMMDevice, fallback_id: &str) -> CachedEndpoint {
    let (friendly, desc, enumerator, instance_id) =
        match unsafe { device.OpenPropertyStore(STGM_READ) } {
            Ok(store) => (
                read_prop_string(&store, &PKEY_Device_FriendlyName),
                read_prop_string(&store, &PKEY_Device_DeviceDesc),
                read_prop_string(&store, &PKEY_Device_EnumeratorName),
                read_prop_string(&store, &PKEY_Device_InstanceId),
            ),
            Err(_) => (None, None, None, None),
        };
    let name = friendly
        .or_else(|| desc.clone())
        .unwrap_or_else(|| fallback_id.to_owned());
    let is_bluetooth = detect_bluetooth(
        enumerator.as_deref(),
        instance_id.as_deref(),
        &name,
        desc.as_deref(),
    );
    CachedEndpoint {
        name,
        is_bluetooth,
        format: None,
    }
}

/// Detect Bluetooth audio endpoints (especially HFP/Hands-Free) from Windows
/// property-store metadata with friendly-name fallback heuristics.
fn detect_bluetooth(
    enumerator: Option<&str>,
    instance_id: Option<&str>,
    friendly_name: &str,
    device_desc: Option<&str>,
) -> bool {
    if let Some(en) = enumerator {
        let upper = en.trim().to_ascii_uppercase();
        if upper == "BTH" || upper.starts_with("BTH") {
            return true;
        }
    }
    if let Some(inst) = instance_id {
        let upper = inst.to_ascii_uppercase();
        if upper.contains("BTHENUM") || upper.contains("BTHHFENUM") || upper.contains("BTH\\") {
            return true;
        }
    }
    let check_name = |text: &str| {
        let lower = text.to_ascii_lowercase();
        lower.contains("hands-free")
            || lower.contains("hands free")
            || lower.contains("mains libres")
            || lower.contains("ag audio")
            || lower.contains("hf audio")
            || lower.contains("bluetooth")
            || lower.contains("bthhfenum")
            || lower.contains("(hfp)")
            || lower.contains(" hfp")
    };
    check_name(friendly_name) || device_desc.is_some_and(check_name)
}

fn list_capture_inputs(
    enumerator: &IMMDeviceEnumerator,
    cache: &mut MtaCache,
) -> Result<Vec<MicInfo>, MicError> {
    if let Some(snapshot) = &cache.inputs_snapshot {
        return Ok(snapshot.clone());
    }
    let default_id = match &cache.default_id {
        Some(cached) => cached.clone(),
        None => {
            let def = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
                .ok()
                .and_then(|dev| {
                    let id = device_id_string(&dev).ok()?;
                    cache.default_device = Some(dev);
                    Some(id)
                });
            cache.default_id = Some(def.clone());
            def
        }
    };
    let collection = unsafe { enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) }
        .map_err(|e| map_hresult(e.code(), MicError::NoInput, None))?;
    let count = unsafe { collection.GetCount() }
        .map_err(|e| map_hresult(e.code(), MicError::NoInput, None))?;
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let Ok(device) = (unsafe { collection.Item(idx) }) else {
            continue;
        };
        let Ok(id) = device_id_string(&device) else {
            continue;
        };
        let meta = cache
            .meta
            .entry(id.clone())
            .or_insert_with(|| inspect_device_meta(&device, &id));
        let name = meta.name.clone();
        cache.devices.entry(id.clone()).or_insert(device);
        out.push(MicInfo {
            is_default: default_id.as_deref() == Some(id.as_str()),
            id,
            name,
        });
    }
    cache.inputs_snapshot = Some(out.clone());
    Ok(out)
}

fn verify_active_capture_endpoint(device: &IMMDevice, missing: MicError) -> Result<(), MicError> {
    let endpoint: IMMEndpoint = device
        .cast()
        .map_err(|e| map_hresult(e.code(), missing.clone(), None))?;
    let flow = unsafe { endpoint.GetDataFlow() }
        .map_err(|e| map_hresult(e.code(), missing.clone(), None))?;
    if flow != eCapture {
        return Err(missing);
    }
    let state =
        unsafe { device.GetState() }.map_err(|e| map_hresult(e.code(), missing.clone(), None))?;
    if state != DEVICE_STATE_ACTIVE {
        return Err(missing);
    }
    Ok(())
}

fn resolve_endpoint_meta(
    enumerator: &IMMDeviceEnumerator,
    cache: &mut MtaCache,
    choice: &MicChoice,
) -> Result<ResolvedMeta, MicError> {
    let resolved = resolve_endpoint(enumerator, cache, choice)?;
    Ok(ResolvedMeta {
        id: resolved.id,
        format: resolved.cached_format.map(|cf| cf.parsed),
        is_bluetooth: resolved.is_bluetooth,
    })
    // `resolved.device` drops immediately on the MTA thread.
}

fn resolve_endpoint(
    enumerator: &IMMDeviceEnumerator,
    cache: &mut MtaCache,
    choice: &MicChoice,
) -> Result<ResolvedEndpoint, MicError> {
    let (id, device, missing_error) = match choice {
        MicChoice::SystemDefault => {
            if let (Some(Some(id)), Some(dev)) = (&cache.default_id, &cache.default_device) {
                (id.clone(), dev.clone(), MicError::NoInput)
            } else {
                let dev = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
                    .map_err(|e| map_hresult(e.code(), MicError::NoInput, None))?;
                let id = device_id_string(&dev)?;
                cache.default_id = Some(Some(id.clone()));
                cache.default_device = Some(dev.clone());
                cache.devices.insert(id.clone(), dev.clone());
                (id, dev, MicError::NoInput)
            }
        }
        MicChoice::Named { id, .. } => {
            if let Some(dev) = cache.devices.get(id) {
                (id.clone(), dev.clone(), MicError::NotFound)
            } else {
                let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
                let dev = unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) }
                    .map_err(|e| map_hresult(e.code(), MicError::NotFound, None))?;
                verify_active_capture_endpoint(&dev, MicError::NotFound)?;
                cache.devices.insert(id.clone(), dev.clone());
                (id.clone(), dev, MicError::NotFound)
            }
        }
    };

    let meta = cache
        .meta
        .entry(id.clone())
        .or_insert_with(|| inspect_device_meta(&device, &id));

    Ok(ResolvedEndpoint {
        id,
        device: SendImmDevice(device),
        is_bluetooth: meta.is_bluetooth,
        cached_format: meta.format.clone(),
        missing_error,
    })
}

// ---------------------------------------------------------------------------
// WAVEFORMATEX / WAVEFORMATEXTENSIBLE parsing & IAudioClient2 properties
// ---------------------------------------------------------------------------

fn copy_wave_format_bytes(wf: *const WAVEFORMATEX) -> Result<Vec<u8>, MicError> {
    if wf.is_null() {
        return Err(MicError::UnsupportedFormat {
            format: "null mix format".into(),
        });
    }
    let header = unsafe { ptr::read_unaligned(wf) };
    let total = size_of::<WAVEFORMATEX>() + usize::from(header.cbSize);
    let slice = unsafe { std::slice::from_raw_parts(wf.cast::<u8>(), total) };
    Ok(slice.to_vec())
}

fn parse_wave_format(raw: &[u8]) -> Result<CaptureFormat, MicError> {
    if raw.len() < size_of::<WAVEFORMATEX>() {
        return Err(MicError::UnsupportedFormat {
            format: "truncated WAVEFORMATEX".into(),
        });
    }
    let wf = unsafe { ptr::read_unaligned(raw.as_ptr().cast::<WAVEFORMATEX>()) };
    let tag = wf.wFormatTag;
    let channels = wf.nChannels;
    let sample_rate = wf.nSamplesPerSec;
    let bits = wf.wBitsPerSample;
    let block_align = wf.nBlockAlign;
    let cb_size = wf.cbSize;

    let describe = |label: &str| format!("{sample_rate} Hz, {channels} ch, {bits}-bit {label}");

    if channels == 0 || !(4_000..=384_000).contains(&sample_rate) || bits == 0 || bits % 8 != 0 {
        return Err(MicError::UnsupportedFormat {
            format: describe("invalid"),
        });
    }
    let expected_align = usize::from(channels) * usize::from(bits / 8);
    if usize::from(block_align) != expected_align {
        return Err(MicError::UnsupportedFormat {
            format: describe("misaligned"),
        });
    }

    let sample_format = match u32::from(tag) {
        WAVE_FORMAT_PCM => match bits {
            16 => CaptureSampleFormat::I16,
            24 => CaptureSampleFormat::I24,
            32 => CaptureSampleFormat::I32,
            _ => {
                return Err(MicError::UnsupportedFormat {
                    format: describe("pcm"),
                });
            }
        },
        WAVE_FORMAT_IEEE_FLOAT => match bits {
            32 => CaptureSampleFormat::F32,
            _ => {
                return Err(MicError::UnsupportedFormat {
                    format: describe("float"),
                });
            }
        },
        WAVE_FORMAT_EXTENSIBLE => {
            if usize::from(cb_size) < 22 || raw.len() < size_of::<WAVEFORMATEXTENSIBLE>() {
                return Err(MicError::UnsupportedFormat {
                    format: describe("extensible (truncated)"),
                });
            }
            let ext = unsafe { ptr::read_unaligned(raw.as_ptr().cast::<WAVEFORMATEXTENSIBLE>()) };
            let sub = ext.SubFormat;
            let valid_bits = unsafe { ext.Samples.wValidBitsPerSample };
            if valid_bits > bits {
                return Err(MicError::UnsupportedFormat {
                    format: describe("extensible (invalid valid-bits)"),
                });
            }
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
                CaptureSampleFormat::F32
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
                match bits {
                    16 => CaptureSampleFormat::I16,
                    24 => CaptureSampleFormat::I24,
                    32 => CaptureSampleFormat::I32,
                    _ => {
                        return Err(MicError::UnsupportedFormat {
                            format: describe("extensible pcm"),
                        });
                    }
                }
            } else {
                return Err(MicError::UnsupportedFormat {
                    format: describe("extensible"),
                });
            }
        }
        _ => {
            return Err(MicError::UnsupportedFormat {
                format: describe(&format!("tag 0x{tag:04x}")),
            });
        }
    };

    let output_rate = if sample_rate == 48_000 {
        PcmRate::Hz48000
    } else {
        PcmRate::Hz16000
    };

    Ok(CaptureFormat {
        sample_rate,
        channels,
        sample_format,
        output_rate,
    })
}

/// Build the `AudioClientProperties` passed to `IAudioClient2::SetClientProperties`
/// before `GetMixFormat` and `Initialize`.
fn build_client_properties(mode: MicAudioMode) -> AudioClientProperties {
    let (category, options) = match mode {
        MicAudioMode::Speech => (AudioCategory_Speech, AUDCLNT_STREAMOPTIONS_NONE),
        MicAudioMode::Raw => (AudioCategory_Other, AUDCLNT_STREAMOPTIONS_RAW),
    };
    AudioClientProperties {
        cbSize: size_of::<AudioClientProperties>() as u32,
        bIsOffload: false.into(),
        eCategory: category,
        Options: options,
    }
}

fn apply_client_properties(client: &IAudioClient, mode: MicAudioMode) -> bool {
    let Ok(client2) = client.cast::<IAudioClient2>() else {
        return false;
    };
    let props = build_client_properties(mode);
    unsafe { client2.SetClientProperties(&props) }.is_ok()
}

fn map_hresult(code: HRESULT, missing: MicError, format: Option<CaptureFormat>) -> MicError {
    if code == E_ACCESSDENIED {
        return MicError::AccessDenied;
    }
    if code == ERROR_NOT_FOUND.to_hresult() || code == AUDCLNT_E_WRONG_ENDPOINT_TYPE {
        return missing;
    }
    if code == AUDCLNT_E_DEVICE_INVALIDATED
        || code == AUDCLNT_E_RESOURCES_INVALIDATED
        || code == AUDCLNT_E_ENDPOINT_CREATE_FAILED
        || code == AUDCLNT_E_SERVICE_NOT_RUNNING
    {
        return MicError::Disconnected;
    }
    if code == AUDCLNT_E_UNSUPPORTED_FORMAT {
        return MicError::UnsupportedFormat {
            format: format.map_or_else(
                || "no shared capture format".into(),
                |f| {
                    format!(
                        "{} Hz, {} ch, {}",
                        f.sample_rate, f.channels, f.sample_format
                    )
                },
            ),
        };
    }
    MicError::Other
}

// ---------------------------------------------------------------------------
// Priming-window discontinuity tracker
// ---------------------------------------------------------------------------

struct DiscontinuityTracker {
    started_at: Instant,
    packets_seen: u32,
    consecutive: u32,
    window_start: Instant,
    window_count: u32,
}

impl DiscontinuityTracker {
    fn new(now: Instant) -> Self {
        Self {
            started_at: now,
            packets_seen: 0,
            consecutive: 0,
            window_start: now,
            window_count: 0,
        }
    }

    /// Record a packet. Returns `true` ONLY when sustained discontinuities
    /// outside the startup priming window indicate a broken stream.
    fn on_packet(&mut self, now: Instant, discontinuous: bool) -> bool {
        self.packets_seen = self.packets_seen.saturating_add(1);
        if !discontinuous {
            self.consecutive = 0;
            return false;
        }
        // Ignore startup APO/driver glitches during the priming window.
        if now.saturating_duration_since(self.started_at) < PRIMING_WINDOW
            || self.packets_seen <= PRIMING_PACKETS
        {
            return false;
        }
        self.consecutive = self.consecutive.saturating_add(1);
        if now.saturating_duration_since(self.window_start) >= ROLLING_DISCONTINUITY_WINDOW {
            self.window_start = now;
            self.window_count = 1;
        } else {
            self.window_count = self.window_count.saturating_add(1);
        }
        self.consecutive >= CONSECUTIVE_DISCONTINUITY_LIMIT
            || self.window_count >= ROLLING_DISCONTINUITY_LIMIT
    }
}

// ---------------------------------------------------------------------------
// Zeroized circular pre-roll ring buffer
// ---------------------------------------------------------------------------

struct PreRollRing {
    buf: Zeroizing<Vec<i16>>,
    write_pos: usize,
    len: usize,
}

impl PreRollRing {
    fn new(capacity_samples: usize) -> Self {
        Self {
            buf: Zeroizing::new(vec![0i16; capacity_samples]),
            write_pos: 0,
            len: 0,
        }
    }

    fn for_rate(rate: PcmRate) -> Self {
        let cap = rate.hz() as usize * PRE_ROLL_CAPACITY_MS / 1000;
        Self::new(cap)
    }

    fn push(&mut self, samples: &[i16]) {
        let cap = self.buf.len();
        if cap == 0 || samples.is_empty() {
            return;
        }
        if samples.len() >= cap {
            let tail = &samples[samples.len() - cap..];
            self.buf.copy_from_slice(tail);
            self.write_pos = 0;
            self.len = cap;
            return;
        }
        let first = (cap - self.write_pos).min(samples.len());
        self.buf[self.write_pos..self.write_pos + first].copy_from_slice(&samples[..first]);
        let rem = samples.len() - first;
        if rem > 0 {
            self.buf[..rem].copy_from_slice(&samples[first..]);
        }
        self.write_pos = (self.write_pos + samples.len()) % cap;
        self.len = (self.len + samples.len()).min(cap);
    }

    /// Emit up to `max_samples` newest samples in chronological order, then
    /// immediately zeroize the entire buffer.
    fn drain_recent(&mut self, max_samples: usize, mut emit: impl FnMut(&[i16])) {
        let cap = self.buf.len();
        let take = self.len.min(max_samples);
        if cap > 0 && take > 0 {
            let start = (self.write_pos + cap - take) % cap;
            let first = (cap - start).min(take);
            emit(&self.buf[start..start + first]);
            let rem = take - first;
            if rem > 0 {
                emit(&self.buf[..rem]);
            }
        }
        self.clear_and_zeroize();
    }

    fn clear_and_zeroize(&mut self) {
        // Zeroize the slice in-place so `buf.len()` (the ring's fixed capacity)
        // is preserved for subsequent pushes instead of calling `Vec::clear()`.
        self.buf.as_mut_slice().zeroize();
        self.write_pos = 0;
        self.len = 0;
    }
}

// ---------------------------------------------------------------------------
// Standby coordination
// ---------------------------------------------------------------------------

struct StandbyConfig {
    mode: MicWarmMode,
    audio_mode: MicAudioMode,
    choice: MicChoice,
    allowed: bool,
}

impl Default for StandbyConfig {
    fn default() -> Self {
        Self {
            mode: MicWarmMode::OnDemand,
            audio_mode: MicAudioMode::Speech,
            choice: MicChoice::SystemDefault,
            allowed: false,
        }
    }
}

struct StandbyWorkerHandle {
    endpoint_id: String,
    audio_mode: MicAudioMode,
    is_bluetooth: bool,
    cmd_tx: Sender<WorkerCmd>,
    control_event: Arc<EventHandle>,
    exiting: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl StandbyWorkerHandle {
    fn is_dead(&self) -> bool {
        self.exiting.load(Ordering::Acquire) || self.thread.is_finished()
    }

    fn signal_shutdown(&self) {
        let _ = self.cmd_tx.send(WorkerCmd::Shutdown);
        self.control_event.signal();
    }

    #[cfg(test)]
    fn shutdown_and_join(self) {
        self.signal_shutdown();
        self.join_only();
    }

    fn join_only(self) {
        if self.thread.thread().id() != thread::current().id() {
            let _ = self.thread.join();
        }
    }
}

#[derive(Default)]
struct StandbyInner {
    config: StandbyConfig,
    live_worker: Option<StandbyWorkerHandle>,
    /// Endpoint that pre-roll last resolved to for the current configuration.
    standby_endpoint: Option<String>,
    disarm_epoch: u64,
    config_seq: u64,
}

#[derive(Default)]
struct StandbyCoordinator {
    inner: Mutex<StandbyInner>,
    allowed: AtomicBool,
    status: AtomicU8,
    audio_mode: AtomicU8,
    /// Threads on their way out: cancelled slow opens and retired standby
    /// workers. The mutex is NEVER held across an open wait or thread join.
    late_opens: Mutex<Vec<JoinHandle<()>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PostTakeAction {
    Stop,
    WarmAfterUse,
    /// Stop listening but keep the stream ready to start.
    Prepare,
    PreRoll,
}

impl StandbyCoordinator {
    /// Tell a worker to stop without waiting for it.
    fn retire(&self, worker: StandbyWorkerHandle) {
        worker.signal_shutdown();
        self.push_late_open(worker.thread);
    }

    /// Stop a worker, waiting for it at most [`STOP_TIMEOUT`]: a driver that
    /// hangs must not keep every later take waiting for the microphone.
    fn stop_worker(&self, worker: StandbyWorkerHandle) {
        worker.signal_shutdown();
        let deadline = Instant::now() + STOP_TIMEOUT;
        while !worker.thread.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        if worker.thread.is_finished() {
            worker.join_only();
        } else {
            self.push_late_open(worker.thread);
        }
    }

    fn push_late_open(&self, handle: JoinHandle<()>) {
        self.reap_finished_late_opens();
        self.late_opens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(handle);
    }

    fn reap_finished_late_opens(&self) {
        let finished: Vec<_> = self
            .late_opens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extract_if(.., |handle| handle.is_finished())
            .collect();
        for handle in finished {
            let _ = handle.join();
        }
    }

    /// Wait for the threads on their way out, at most `budget`.
    fn join_late_opens(&self, budget: Duration) {
        let deadline = Instant::now() + budget;
        loop {
            self.reap_finished_late_opens();
            let remaining = deadline.saturating_duration_since(Instant::now());
            let idle = self
                .late_opens
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty();
            if idle || remaining.is_zero() {
                return;
            }
            thread::sleep(remaining.min(LATE_OPEN_JOIN_POLL));
        }
    }

    fn status(&self) -> StandbyStatus {
        StandbyStatus::from_u8(self.status.load(Ordering::Acquire))
    }

    fn set_status(&self, status: StandbyStatus) {
        self.status.store(status.to_u8(), Ordering::Release);
    }

    fn audio_mode(&self) -> MicAudioMode {
        MicAudioMode::from_u8(self.audio_mode.load(Ordering::Acquire))
    }

    fn set_audio_mode(&self, audio_mode: MicAudioMode) -> Option<StandbyWorkerHandle> {
        self.audio_mode.store(audio_mode.to_u8(), Ordering::Release);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let changed = inner.config.audio_mode != audio_mode;
        inner.config.audio_mode = audio_mode;
        if changed {
            inner.config_seq = inner.config_seq.wrapping_add(1);
            let evicted = inner.live_worker.take();
            if evicted.is_some() {
                self.set_status(StandbyStatus::Off);
            }
            evicted
        } else {
            None
        }
    }

    fn disarm_epoch(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .disarm_epoch
    }

    fn is_allowed(&self) -> bool {
        self.allowed.load(Ordering::Acquire)
    }

    /// What a worker started for the standby of `expected_epoch` should do
    /// now: listen into the pre-roll ring, only prepare the stream, or nothing.
    fn standby_mode(&self, expected_epoch: u64) -> Option<MicWarmMode> {
        if !self.is_allowed() {
            return None;
        }
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (inner.config.allowed
            && inner.config.mode != MicWarmMode::OnDemand
            && inner.disarm_epoch == expected_epoch)
            .then_some(inner.config.mode)
    }

    #[cfg(test)]
    fn is_preroll_armed(&self, expected_epoch: u64) -> bool {
        self.standby_mode(expected_epoch) == Some(MicWarmMode::PreRoll)
    }

    /// The warm microphone has waited long enough: may it stay prepared?
    fn may_stay_prepared(&self, audio_mode: MicAudioMode, is_bluetooth: bool) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        !is_bluetooth
            && self.is_allowed()
            && inner.config.allowed
            && inner.config.mode == MicWarmMode::WarmAfterUse
            && inner.config.audio_mode == audio_mode
    }

    fn is_standby_current(&self, expected_epoch: u64, expected_seq: u64) -> bool {
        self.standby_mode(expected_epoch).is_some()
            && self
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .config_seq
                == expected_seq
    }

    fn is_preroll_current(&self, expected_epoch: u64, expected_seq: u64) -> bool {
        if !self.is_allowed() {
            return false;
        }
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.config.allowed
            && inner.config.mode == MicWarmMode::PreRoll
            && inner.disarm_epoch == expected_epoch
            && inner.config_seq == expected_seq
    }

    fn set_status_if_preroll_armed(&self, expected_epoch: u64, status: StandbyStatus) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.config.allowed
            && inner.config.mode == MicWarmMode::PreRoll
            && inner.disarm_epoch == expected_epoch
        {
            self.set_status(status);
            true
        } else {
            false
        }
    }

    fn set_status_if_preroll_current(
        &self,
        expected_epoch: u64,
        expected_seq: u64,
        status: StandbyStatus,
    ) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.config.allowed
            && inner.config.mode == MicWarmMode::PreRoll
            && inner.disarm_epoch == expected_epoch
            && inner.config_seq == expected_seq
        {
            self.set_status(status);
            true
        } else {
            false
        }
    }

    fn active_config_if_allowed(&self) -> Option<(MicWarmMode, MicAudioMode, MicChoice, u64, u64)> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.config.allowed && inner.config.mode != MicWarmMode::OnDemand {
            Some((
                inner.config.mode,
                inner.config.audio_mode,
                inner.config.choice.clone(),
                inner.disarm_epoch,
                inner.config_seq,
            ))
        } else {
            None
        }
    }

    fn update_config(
        &self,
        mode: MicWarmMode,
        audio_mode: MicAudioMode,
        choice: MicChoice,
        allowed: bool,
    ) -> (Option<StandbyWorkerHandle>, u64, u64) {
        self.audio_mode.store(audio_mode.to_u8(), Ordering::Release);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.allowed.store(allowed, Ordering::Release);
        let choice_changed = inner.config.choice != choice;
        let mode_changed = inner.config.mode != mode;
        let audio_mode_changed = inner.config.audio_mode != audio_mode;
        inner.config_seq = inner.config_seq.wrapping_add(1);
        inner.standby_endpoint = None;
        inner.config = StandbyConfig {
            mode,
            audio_mode,
            choice,
            allowed,
        };
        let evicted = if !allowed || mode == MicWarmMode::OnDemand {
            inner.disarm_epoch = inner.disarm_epoch.wrapping_add(1);
            self.set_status(StandbyStatus::Off);
            inner.live_worker.take()
        } else if choice_changed || mode_changed || audio_mode_changed {
            inner.live_worker.take()
        } else {
            None
        };
        (evicted, inner.disarm_epoch, inner.config_seq)
    }

    fn disarm(&self) -> Option<StandbyWorkerHandle> {
        self.allowed.store(false, Ordering::Release);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.config.allowed = false;
        inner.disarm_epoch = inner.disarm_epoch.wrapping_add(1);
        inner.config_seq = inner.config_seq.wrapping_add(1);
        self.set_status(StandbyStatus::Off);
        inner.live_worker.take()
    }

    fn has_worker_for(&self, endpoint_id: &str, audio_mode: MicAudioMode) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.live_worker.as_ref().is_some_and(|w| {
            w.endpoint_id == endpoint_id && w.audio_mode == audio_mode && !w.is_dead()
        })
    }

    fn take_worker_for(
        &self,
        endpoint_id: &str,
        audio_mode: MicAudioMode,
    ) -> Option<StandbyWorkerHandle> {
        let (result, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner
                .live_worker
                .as_ref()
                .is_some_and(StandbyWorkerHandle::is_dead)
            {
                let dead = inner.live_worker.take();
                if !(inner.config.allowed
                    && inner.config.mode == MicWarmMode::PreRoll
                    && self.status() == StandbyStatus::SuspendedBluetooth)
                {
                    self.set_status(StandbyStatus::Off);
                }
                (None, dead)
            } else if inner
                .live_worker
                .as_ref()
                .is_some_and(|w| w.endpoint_id == endpoint_id && w.audio_mode == audio_mode)
            {
                (inner.live_worker.take(), None)
            } else {
                (None, None)
            }
        };
        if let Some(worker) = dead
            && worker.thread.is_finished()
        {
            worker.join_only();
        }
        result
    }

    fn note_standby_endpoint(&self, endpoint_id: &str, expected_seq: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.config_seq == expected_seq {
            inner.standby_endpoint = Some(endpoint_id.into());
        }
    }

    fn take_worker_on(&self, endpoint_id: &str) -> Option<StandbyWorkerHandle> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .live_worker
            .take_if(|worker| worker.endpoint_id == endpoint_id)
    }

    fn take_any_worker(&self) -> Option<StandbyWorkerHandle> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .live_worker
            .take()
    }

    fn take_any_worker_if_seq(&self, expected_seq: u64) -> Option<StandbyWorkerHandle> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.config_seq == expected_seq {
            inner.live_worker.take()
        } else {
            None
        }
    }

    /// Decide whether a worker finishing a take may stay warm in standby.
    fn post_take_action(
        &self,
        end: End,
        audio_mode: MicAudioMode,
        is_bluetooth: bool,
        open_epoch: u64,
        had_fault: bool,
    ) -> PostTakeAction {
        if had_fault {
            return PostTakeAction::Stop;
        }
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.config.allowed
            || inner.disarm_epoch != open_epoch
            || inner.config.audio_mode != audio_mode
        {
            return PostTakeAction::Stop;
        }
        match (end, inner.config.mode) {
            (End::Finish, MicWarmMode::WarmAfterUse) => PostTakeAction::WarmAfterUse,
            (End::Finish, MicWarmMode::PreRoll) if !is_bluetooth => PostTakeAction::PreRoll,
            // WarmAfterUse NEVER listens after Abort. PreRoll zeroizes its
            // ring buffer on Abort and remains armed only while still allowed.
            (End::Abort, MicWarmMode::PreRoll) if !is_bluetooth => PostTakeAction::PreRoll,
            (End::Abort, MicWarmMode::WarmAfterUse) if !is_bluetooth => PostTakeAction::Prepare,
            _ => PostTakeAction::Stop,
        }
    }

    /// Park a running standby worker back into the coordinator. Returns `Some(worker)`
    /// (to be shut down immediately) if standby was disarmed concurrently, or if the
    /// default microphone changed during the take: pre-roll was then re-armed on
    /// the new device, which must not be replaced by the old one.
    fn park_worker(
        &self,
        worker: StandbyWorkerHandle,
        open_epoch: u64,
    ) -> Option<StandbyWorkerHandle> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let still_allowed = !worker.is_dead()
            && inner.config.allowed
            && inner.disarm_epoch == open_epoch
            && inner.config.audio_mode == worker.audio_mode
            && inner.config.mode != MicWarmMode::OnDemand
            && !(inner.config.mode == MicWarmMode::PreRoll && worker.is_bluetooth)
            && inner
                .standby_endpoint
                .as_ref()
                .is_none_or(|current| *current == worker.endpoint_id);
        if !still_allowed {
            return Some(worker);
        }
        let replaced = inner.live_worker.replace(worker);
        self.set_status(StandbyStatus::Active);
        replaced
    }

    fn install_standby_worker(
        &self,
        worker: StandbyWorkerHandle,
        expected_epoch: u64,
        expected_seq: u64,
    ) {
        let evicted = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !worker.is_dead()
                && inner.config.allowed
                && inner.config.mode != MicWarmMode::OnDemand
                && inner.config.audio_mode == worker.audio_mode
                && inner.disarm_epoch == expected_epoch
                && inner.config_seq == expected_seq
                && !worker.is_bluetooth
            {
                inner.live_worker.replace(worker)
            } else {
                Some(worker)
            }
        };
        if let Some(old) = evicted {
            // Possibly on the MTA thread: never wait here.
            self.retire(old);
        }
    }

    fn clear_status_if_idle(&self) {
        let reaped = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner
                .live_worker
                .as_ref()
                .is_none_or(StandbyWorkerHandle::is_dead)
            {
                let reaped = inner.live_worker.take();
                if inner.config.allowed && inner.config.mode == MicWarmMode::PreRoll {
                    // Keep SuspendedBluetooth if currently suspended; otherwise Off.
                    if self.status() != StandbyStatus::SuspendedBluetooth {
                        self.set_status(StandbyStatus::Off);
                    }
                } else {
                    self.set_status(StandbyStatus::Off);
                }
                reaped
            } else {
                None
            }
        };
        if let Some(worker) = reaped
            && worker.thread.is_finished()
        {
            worker.join_only();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_standby_worker(
    target: EndpointTarget,
    endpoint_id: String,
    audio_mode: MicAudioMode,
    is_bluetooth: bool,
    standby: Arc<StandbyCoordinator>,
    mta: MtaHandle,
    expected_epoch: u64,
    expected_seq: u64,
) {
    if !standby.is_standby_current(expected_epoch, expected_seq) {
        return;
    }
    let Ok(control_event) = EventHandle::new_manual() else {
        standby.clear_status_if_idle();
        return;
    };
    let control_event = Arc::new(control_event);
    let exiting = Arc::new(AtomicBool::new(false));
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let worker_event = control_event.clone();
    let worker_exiting = exiting.clone();
    let worker_standby = standby.clone();

    let Ok(thread) = thread::Builder::new()
        .name("sambler-wasapi-standby".into())
        .spawn(move || {
            run_capture_worker(
                target,
                audio_mode,
                WorkerStart::Standby { expected_epoch },
                cmd_rx,
                worker_event,
                worker_exiting,
                worker_standby,
                mta,
            );
        })
    else {
        standby.clear_status_if_idle();
        return;
    };

    standby.install_standby_worker(
        StandbyWorkerHandle {
            endpoint_id,
            audio_mode,
            is_bluetooth,
            cmd_tx,
            control_event,
            exiting,
            thread,
        },
        expected_epoch,
        expected_seq,
    );
}

// ---------------------------------------------------------------------------
// Running MicStream handle
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Finish,
    Abort,
}

enum StopOutcome {
    Exited,
    /// Still listening (warm or pre-roll).
    ParkedInStandby,
    /// Stopped, ready to start again.
    ParkedPrepared,
}

type AttachCallbacks = Arc<Mutex<Option<(SinkFactory, FaultCallback)>>>;

enum AttachError {
    StreamError(MicError),
    StaleFallback,
}

enum WorkerCmd {
    Stop {
        end: End,
        done: SyncSender<StopOutcome>,
    },
    Attach {
        callbacks: AttachCallbacks,
        live: Arc<AtomicBool>,
        open_epoch: u64,
        attached_tx: SyncSender<Result<CaptureFormat, AttachError>>,
    },
    CancelOpen,
    Shutdown,
}

/// Longest wait for the audio driver to stop. It normally takes milliseconds,
/// after the 300 ms left for the end of the last word.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

struct Running {
    worker: Option<StandbyWorkerHandle>,
    standby: Arc<StandbyCoordinator>,
    open_epoch: u64,
}

impl Running {
    fn shutdown(&mut self, end: End) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let sent = worker.cmd_tx.send(WorkerCmd::Stop { end, done: done_tx });
        worker.control_event.signal();
        let outcome = sent.ok().map(|()| done_rx.recv_timeout(STOP_TIMEOUT));
        if let Some(Err(mpsc::RecvTimeoutError::Timeout)) = outcome {
            self.standby.retire(worker);
            return;
        }
        if let Some(Ok(outcome @ (StopOutcome::ParkedInStandby | StopOutcome::ParkedPrepared))) =
            outcome
        {
            if let Some(evicted) = self.standby.park_worker(worker, self.open_epoch) {
                self.standby.stop_worker(evicted);
            }
            if matches!(outcome, StopOutcome::ParkedPrepared) {
                self.standby.set_status(StandbyStatus::Off);
            }
            return;
        }
        self.standby.stop_worker(worker);
    }
}

impl MicStream for Running {
    fn stop(mut self: Box<Self>) {
        self.shutdown(End::Finish);
    }

    fn abort(mut self: Box<Self>) {
        self.shutdown(End::Abort);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.shutdown(End::Abort);
    }
}

// ---------------------------------------------------------------------------
// Capture Worker (100% Event-Driven WASAPI + MMCSS)
// ---------------------------------------------------------------------------

struct ActiveReady {
    format: CaptureFormat,
    endpoint_id: String,
    is_bluetooth: bool,
}

enum WorkerStart {
    Active {
        sink_for: SinkFactory,
        on_fault: FaultCallback,
        live: Arc<AtomicBool>,
        open_epoch: u64,
        ready_tx: SyncSender<Result<ActiveReady, MicError>>,
        deadline: Instant,
    },
    /// Pre-roll, or a stream prepared without listening, as configured.
    Standby { expected_epoch: u64 },
}

struct ActiveTake {
    endpoint_id: String,
    is_bluetooth: bool,
    converter: Converter,
    sink: Option<Box<dyn PcmSink>>,
    on_fault: Option<FaultCallback>,
    live: Arc<AtomicBool>,
    open_epoch: u64,
    first_frames_ack: Option<SyncSender<Result<ActiveReady, MicError>>>,
    open_deadline: Option<Instant>,
    stopping_tail: Option<TailStop>,
    discontinuity: DiscontinuityTracker,
}

impl ActiveTake {
    fn finish_sink(&mut self) {
        if let Some(mut sink) = self.sink.take() {
            self.converter.finish(|part| sink.push(part));
            sink.finish();
        }
    }

    fn abort_sink(&mut self) {
        if let Some(sink) = self.sink.take() {
            sink.abort();
        }
    }

    fn report_fault(&mut self, error: MicError) {
        if let Some(ack) = self.first_frames_ack.take() {
            let _ = ack.send(Err(error));
            self.on_fault = None;
        } else if let Some(cb) = self.on_fault.take() {
            cb(error);
        }
    }
}

impl Drop for ActiveTake {
    fn drop(&mut self) {
        self.abort_sink();
    }
}

struct TailStop {
    deadline: Instant,
    done: SyncSender<StopOutcome>,
}

enum WorkerMode {
    Active(ActiveTake),
    WarmIdle {
        expires: Instant,
    },
    /// Initialized but not started: Windows captures nothing and shows no
    /// microphone in use. Initializing takes 150 to 650 ms, starting about 25
    /// (`examples/mic_prepared_probe.rs`).
    Prepared,
    PreRoll {
        converter: Converter,
        ring: PreRollRing,
    },
}

struct OpenedWasapi {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    audio_event: EventHandle,
    format: CaptureFormat,
}

fn open_wasapi_client(
    device: &IMMDevice,
    endpoint_id: &str,
    audio_mode: MicAudioMode,
    cached_format: Option<CachedFormat>,
    missing: MicError,
    mta: &MtaHandle,
) -> Result<OpenedWasapi, MicError> {
    let mut client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|e| map_hresult(e.code(), missing.clone(), None))?;
    let mut props_applied = apply_client_properties(&client, audio_mode);

    let matching_cache = cached_format.filter(|cf| cf.audio_mode == audio_mode);
    let (mut format_bytes, mut format, mut from_cache) = match matching_cache {
        Some(cf) => (cf.raw_bytes, cf.parsed, true),
        None => match query_mix_format(&client, audio_mode, missing.clone()) {
            Ok(cf) => {
                mta.update_cached_format(endpoint_id.to_owned(), cf.clone());
                (cf.raw_bytes, cf.parsed, false)
            }
            Err(_) if props_applied => {
                // Defensive fallback for older Windows 10 audio drivers that accept
                // SetClientProperties (Speech/Raw) but then reject GetMixFormat:
                // re-activate a clean IAudioClient with default properties.
                client = unsafe { device.Activate(CLSCTX_ALL, None) }
                    .map_err(|e| map_hresult(e.code(), missing.clone(), None))?;
                props_applied = false;
                let cf = query_mix_format(&client, audio_mode, missing.clone())?;
                mta.update_cached_format(endpoint_id.to_owned(), cf.clone());
                (cf.raw_bytes, cf.parsed, false)
            }
            Err(err) => return Err(err),
        },
    };

    let mut init_res = initialize_audio_client(&client, &format_bytes, format, missing.clone());
    if let Err(err) = &init_res
        && from_cache
        && matches!(err, MicError::UnsupportedFormat { .. })
    {
        // Driver mix format changed; re-activate, re-apply properties, and refresh once.
        client = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|e| map_hresult(e.code(), missing.clone(), None))?;
        props_applied = apply_client_properties(&client, audio_mode);
        let cf = query_mix_format(&client, audio_mode, missing.clone())?;
        mta.update_cached_format(endpoint_id.to_owned(), cf.clone());
        format_bytes = cf.raw_bytes;
        format = cf.parsed;
        from_cache = false;
        init_res = initialize_audio_client(&client, &format_bytes, format, missing.clone());
    }
    if init_res.is_err() && props_applied {
        // Defensive fallback: if a driver accepted SetClientProperties (e.g. RAW or
        // Speech) but rejected Initialize, retry cleanly with default properties.
        client = unsafe { device.Activate(CLSCTX_ALL, None) }
            .map_err(|e| map_hresult(e.code(), missing.clone(), None))?;
        let cf = query_mix_format(&client, audio_mode, missing.clone())?;
        mta.update_cached_format(endpoint_id.to_owned(), cf.clone());
        format_bytes = cf.raw_bytes;
        format = cf.parsed;
        init_res = initialize_audio_client(&client, &format_bytes, format, missing.clone());
    }
    init_res?;
    let _ = from_cache;

    let audio_event = EventHandle::new_auto().map_err(|_| MicError::Other)?;
    unsafe { client.SetEventHandle(audio_event.raw()) }
        .map_err(|e| map_hresult(e.code(), missing.clone(), Some(format)))?;
    let capture: IAudioCaptureClient =
        unsafe { client.GetService() }.map_err(|e| map_hresult(e.code(), missing, Some(format)))?;

    Ok(OpenedWasapi {
        client,
        capture,
        audio_event,
        format,
    })
}

fn query_mix_format(
    client: &IAudioClient,
    audio_mode: MicAudioMode,
    missing: MicError,
) -> Result<CachedFormat, MicError> {
    let raw_ptr =
        unsafe { client.GetMixFormat() }.map_err(|e| map_hresult(e.code(), missing, None))?;
    let guard = CoTaskMemPtr(raw_ptr);
    let raw_bytes = copy_wave_format_bytes(guard.as_ptr())?;
    let parsed = parse_wave_format(&raw_bytes)?;
    Ok(CachedFormat {
        audio_mode,
        raw_bytes,
        parsed,
    })
}

fn initialize_audio_client(
    client: &IAudioClient,
    format_bytes: &[u8],
    format: CaptureFormat,
    missing: MicError,
) -> Result<(), MicError> {
    let wf_ptr = format_bytes.as_ptr().cast::<WAVEFORMATEX>();
    // Always initialize at the driver's native shared engine period (typically
    // 10 ms / 480 frames at 48 kHz) rather than forcing a smaller AudioClient3
    // period, which causes hardware APO frame-alignment dropouts on Intel Smart Sound.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            0,
            0,
            wf_ptr,
            None,
        )
    }
    .map_err(|e| map_hresult(e.code(), missing, Some(format)))
}

struct WorkerExitGuard {
    exiting: Arc<AtomicBool>,
    standby: Arc<StandbyCoordinator>,
}

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        self.exiting.store(true, Ordering::Release);
        self.standby.clear_status_if_idle();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_capture_worker(
    target: EndpointTarget,
    audio_mode: MicAudioMode,
    start: WorkerStart,
    cmd_rx: Receiver<WorkerCmd>,
    control_event: Arc<EventHandle>,
    exiting: Arc<AtomicBool>,
    standby: Arc<StandbyCoordinator>,
    mta: MtaHandle,
) {
    // Enter COM MTA FIRST so every COM object declared below drops strictly
    // before CoUninitialize runs.
    let Ok(_com) = ComMtaGuard::enter() else {
        exiting.store(true, Ordering::Release);
        standby.clear_status_if_idle();
        if let WorkerStart::Active { ready_tx, .. } = start {
            let _ = ready_tx.send(Err(MicError::Other));
        }
        return;
    };
    let _mmcss = MmcssGuard::promote_capture();
    let _exit_guard = WorkerExitGuard {
        exiting: exiting.clone(),
        standby: standby.clone(),
    };

    // Early cooperative cancellation / disarm check before resolving or activating WASAPI.
    match &start {
        WorkerStart::Active { live, deadline, .. } => {
            if !live.load(Ordering::Acquire) || Instant::now() >= *deadline {
                if let WorkerStart::Active { ready_tx, .. } = start {
                    let _ = ready_tx.send(Err(MicError::OpenTimeout));
                }
                return;
            }
        }
        WorkerStart::Standby { expected_epoch } => {
            if standby.standby_mode(*expected_epoch).is_none() {
                return;
            }
        }
    }

    let resolved = match target {
        EndpointTarget::Resolved(resolved) => resolved,
        EndpointTarget::Choice(choice) => match mta.resolve(&choice) {
            Ok(resolved) => resolved,
            Err(err) => {
                if let WorkerStart::Active { ready_tx, .. } = start {
                    let _ = ready_tx.send(Err(err));
                }
                return;
            }
        },
    };

    let ResolvedEndpoint {
        id: endpoint_id,
        device,
        is_bluetooth,
        cached_format,
        missing_error,
    } = resolved;

    if let WorkerStart::Standby { expected_epoch } = start {
        if standby.standby_mode(expected_epoch).is_none() {
            drop(device);
            return;
        }
        if is_bluetooth {
            drop(device);
            standby.set_status_if_preroll_armed(expected_epoch, StandbyStatus::SuspendedBluetooth);
            return;
        }
    }

    let wasapi = match open_wasapi_client(
        &device.0,
        &endpoint_id,
        audio_mode,
        cached_format,
        missing_error.clone(),
        &mta,
    ) {
        Ok(opened) => opened,
        Err(err) => {
            if let WorkerStart::Active { ready_tx, .. } = start {
                let _ = ready_tx.send(Err(err));
            }
            drop(device);
            return;
        }
    };
    // We no longer need IMMDevice once IAudioClient + IAudioCaptureClient exist.
    drop(device);

    let format = wasapi.format;

    let mut mode: Option<WorkerMode> = Some(match start {
        WorkerStart::Active {
            sink_for,
            on_fault,
            live,
            open_epoch,
            ready_tx,
            deadline,
        } => {
            if !live.load(Ordering::Acquire) || Instant::now() >= deadline {
                let _ = ready_tx.send(Err(MicError::OpenTimeout));
                return;
            }
            let converter = Converter::new(format.channels, format.sample_rate, format.output_rate);
            let sink = sink_for(format.output_rate);
            if let Err(err) = unsafe { wasapi.client.Start() } {
                sink.abort();
                let _ = ready_tx.send(Err(map_hresult(
                    err.code(),
                    missing_error.clone(),
                    Some(format),
                )));
                return;
            }
            WorkerMode::Active(ActiveTake {
                endpoint_id: endpoint_id.clone(),
                is_bluetooth,
                converter,
                sink: Some(sink),
                on_fault: Some(on_fault),
                live,
                open_epoch,
                first_frames_ack: Some(ready_tx),
                open_deadline: Some(deadline),
                stopping_tail: None,
                discontinuity: DiscontinuityTracker::new(Instant::now()),
            })
        }
        WorkerStart::Standby { expected_epoch }
            if standby.standby_mode(expected_epoch) == Some(MicWarmMode::WarmAfterUse) =>
        {
            WorkerMode::Prepared
        }
        WorkerStart::Standby { expected_epoch } => {
            if standby.standby_mode(expected_epoch).is_none() {
                return;
            }
            if unsafe { wasapi.client.Start() }.is_err() {
                return;
            }
            if !standby.set_status_if_preroll_armed(expected_epoch, StandbyStatus::Active) {
                let _ = unsafe { wasapi.client.Stop() };
                return;
            }
            WorkerMode::PreRoll {
                converter: Converter::new(format.channels, format.sample_rate, format.output_rate),
                ring: PreRollRing::for_rate(format.output_rate),
            }
        }
    });

    let handles = [control_event.raw(), wasapi.audio_event.raw()];
    let mut should_exit = false;

    while !should_exit {
        // Compute exact event-driven wait timeout (zero polling during steady capture!).
        let timeout_ms: u32 = match mode.as_ref() {
            Some(WorkerMode::Active(take)) => {
                if let Some(tail) = &take.stopping_tail {
                    if !take.live.load(Ordering::Acquire) {
                        0
                    } else {
                        tail.deadline
                            .saturating_duration_since(Instant::now())
                            .min(TAIL_CHECK_SLICE)
                            .as_millis() as u32
                    }
                } else if let Some(deadline) = take.open_deadline {
                    if !take.live.load(Ordering::Acquire) {
                        0
                    } else {
                        deadline
                            .saturating_duration_since(Instant::now())
                            .min(OPEN_CANCEL_SLICE)
                            .as_millis() as u32
                    }
                } else {
                    INFINITE
                }
            }
            Some(WorkerMode::WarmIdle { expires }) => expires
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(u128::from(u32::MAX - 1))
                as u32,
            Some(WorkerMode::PreRoll { .. } | WorkerMode::Prepared) => INFINITE,
            None => break,
        };

        let waited = unsafe { WaitForMultipleObjectsEx(&handles, false, timeout_ms, false) };

        if waited == WAIT_OBJECT_0 {
            control_event.reset();
        } else if waited != WAIT_EVENT(WAIT_OBJECT_0.0 + 1) && waited != WAIT_TIMEOUT {
            // Unexpected wait failure: fail cleanly.
            exiting.store(true, Ordering::Release);
            match mode.take() {
                Some(WorkerMode::Active(mut take)) => {
                    take.abort_sink();
                    take.report_fault(MicError::Other);
                }
                Some(WorkerMode::PreRoll { mut ring, .. }) => {
                    ring.clear_and_zeroize();
                }
                _ => {}
            }
            let _ = unsafe { wasapi.client.Stop() };
            break;
        }

        // 1. Drain incoming audio packets first when audio_event fired (or on tail check).
        let is_stopping_tail =
            matches!(mode.as_ref(), Some(WorkerMode::Active(t)) if t.stopping_tail.is_some());
        if waited == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) || is_stopping_tail {
            let drain_res = match mode.as_mut() {
                Some(WorkerMode::Active(take)) => {
                    if !take.live.load(Ordering::Acquire) {
                        Ok(())
                    } else {
                        drain_to_active(&wasapi.capture, format, take, &missing_error)
                    }
                }
                Some(WorkerMode::WarmIdle { .. }) => drain_and_discard(&wasapi.capture),
                Some(WorkerMode::PreRoll { converter, ring }) => {
                    if !standby.is_allowed() {
                        ring.clear_and_zeroize();
                        drain_and_discard(&wasapi.capture)
                    } else {
                        drain_to_preroll(&wasapi.capture, format, converter, ring)
                    }
                }
                Some(WorkerMode::Prepared) | None => Ok(()),
            };
            if let Err(err) = drain_res {
                exiting.store(true, Ordering::Release);
                let _ = unsafe { wasapi.client.Stop() };
                match mode.take() {
                    Some(WorkerMode::Active(mut take)) => {
                        take.abort_sink();
                        if let Some(tail) = take.stopping_tail.take() {
                            let _ = tail.done.send(StopOutcome::Exited);
                        }
                        take.report_fault(err);
                    }
                    Some(WorkerMode::PreRoll { mut ring, .. }) => {
                        ring.clear_and_zeroize();
                    }
                    _ => {}
                }
                break;
            }
        }

        // 2. Check open timeout / cancellation or tail-grace completion.
        let mut finalize_tail: Option<End> = None;
        match mode.as_mut() {
            Some(WorkerMode::Active(take)) => {
                if take.first_frames_ack.is_some() {
                    let timed_out = take.open_deadline.is_some_and(|d| Instant::now() >= d);
                    if !take.live.load(Ordering::Acquire) || timed_out {
                        exiting.store(true, Ordering::Release);
                        let _ = unsafe { wasapi.client.Stop() };
                        take.abort_sink();
                        if let Some(ack) = take.first_frames_ack.take() {
                            let _ = ack.send(Err(MicError::OpenTimeout));
                        }
                        break;
                    }
                }
                if let Some(tail) = &take.stopping_tail {
                    if !take.live.load(Ordering::Acquire) {
                        finalize_tail = Some(End::Abort);
                    } else if Instant::now() >= tail.deadline {
                        finalize_tail = Some(End::Finish);
                    }
                }
            }
            Some(WorkerMode::WarmIdle { expires }) => {
                if Instant::now() >= *expires {
                    if standby.may_stay_prepared(audio_mode, is_bluetooth)
                        && stop_and_prepare(&wasapi.client)
                    {
                        standby.set_status(StandbyStatus::Off);
                        mode = Some(WorkerMode::Prepared);
                    } else {
                        exiting.store(true, Ordering::Release);
                        let _ = unsafe { wasapi.client.Stop() };
                        break;
                    }
                }
            }
            Some(WorkerMode::PreRoll { .. } | WorkerMode::Prepared) | None => {}
        }

        if let Some(end) = finalize_tail
            && let Some(current) = mode.take()
        {
            mode = complete_active_take(
                &wasapi,
                format,
                &missing_error,
                current,
                end,
                audio_mode,
                is_bluetooth,
                &standby,
            );
            if mode.is_none() {
                exiting.store(true, Ordering::Release);
                break;
            }
        }

        // 3. Process all queued control commands.
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                WorkerCmd::CancelOpen | WorkerCmd::Shutdown => {
                    exiting.store(true, Ordering::Release);
                    let _ = unsafe { wasapi.client.Stop() };
                    match mode.take() {
                        Some(WorkerMode::Active(mut take)) => {
                            take.abort_sink();
                            if let Some(tail) = take.stopping_tail.take() {
                                let _ = tail.done.send(StopOutcome::Exited);
                            }
                            if let Some(ack) = take.first_frames_ack.take() {
                                let _ = ack.send(Err(MicError::OpenTimeout));
                            }
                        }
                        Some(WorkerMode::PreRoll { mut ring, .. }) => ring.clear_and_zeroize(),
                        _ => {}
                    }
                    should_exit = true;
                    break;
                }
                WorkerCmd::Stop { end, done } => {
                    let is_active = matches!(mode.as_ref(), Some(WorkerMode::Active(_)));
                    if !is_active {
                        let _ = done.send(StopOutcome::Exited);
                        continue;
                    }
                    let should_grace = matches!(
                        mode.as_ref(),
                        Some(WorkerMode::Active(take)) if end == End::Finish && take.live.load(Ordering::Acquire)
                    );
                    if should_grace {
                        if let Some(WorkerMode::Active(take)) = mode.as_mut() {
                            take.stopping_tail = Some(TailStop {
                                deadline: Instant::now() + tail_grace(audio_mode),
                                done,
                            });
                        }
                    } else {
                        // End::Abort or cancelled: 0 ms tail grace!
                        if let Some(WorkerMode::Active(take)) = mode.as_mut() {
                            take.stopping_tail = Some(TailStop {
                                deadline: Instant::now(),
                                done,
                            });
                        }
                        if let Some(current) = mode.take() {
                            mode = complete_active_take(
                                &wasapi,
                                format,
                                &missing_error,
                                current,
                                End::Abort,
                                audio_mode,
                                is_bluetooth,
                                &standby,
                            );
                            if mode.is_none() {
                                exiting.store(true, Ordering::Release);
                                should_exit = true;
                                break;
                            }
                        }
                    }
                }
                WorkerCmd::Attach {
                    callbacks,
                    live,
                    open_epoch,
                    attached_tx,
                } => {
                    if !live.load(Ordering::Acquire) {
                        let _ =
                            attached_tx.send(Err(AttachError::StreamError(MicError::OpenTimeout)));
                        continue;
                    }
                    match mode.take() {
                        Some(WorkerMode::PreRoll {
                            mut converter,
                            mut ring,
                        }) => {
                            // Top up pre-roll with any packet that arrived just now.
                            if drain_to_preroll(&wasapi.capture, format, &mut converter, &mut ring)
                                .is_err()
                            {
                                exiting.store(true, Ordering::Release);
                                ring.clear_and_zeroize();
                                let _ = unsafe { wasapi.client.Stop() };
                                let _ = attached_tx.send(Err(AttachError::StaleFallback));
                                should_exit = true;
                                break;
                            }
                            let Some((sink_for, on_fault)) =
                                callbacks.lock().unwrap_or_else(|e| e.into_inner()).take()
                            else {
                                mode = Some(WorkerMode::PreRoll { converter, ring });
                                let _ = attached_tx
                                    .send(Err(AttachError::StreamError(MicError::OpenTimeout)));
                                continue;
                            };
                            let mut sink = sink_for(format.output_rate);
                            let flush_samples =
                                format.output_rate.hz() as usize * PRE_ROLL_FLUSH_MS / 1000;
                            ring.drain_recent(flush_samples, |part| sink.push(part));
                            mode = Some(WorkerMode::Active(ActiveTake {
                                endpoint_id: endpoint_id.clone(),
                                is_bluetooth,
                                converter,
                                sink: Some(sink),
                                on_fault: Some(on_fault),
                                live,
                                open_epoch,
                                first_frames_ack: None,
                                open_deadline: None,
                                stopping_tail: None,
                                discontinuity: DiscontinuityTracker::new(Instant::now()),
                            }));
                            let _ = attached_tx.send(Ok(format));
                        }
                        Some(waiting @ (WorkerMode::WarmIdle { .. } | WorkerMode::Prepared)) => {
                            // A prepared stream may be stale (device gone, audio
                            // service restarted): the caller then opens afresh.
                            let ready = match waiting {
                                WorkerMode::Prepared => start_prepared(&wasapi, &live),
                                _ => drain_and_discard(&wasapi.capture).is_ok(),
                            };
                            if !ready {
                                exiting.store(true, Ordering::Release);
                                let _ = unsafe { wasapi.client.Stop() };
                                let _ = attached_tx.send(Err(AttachError::StaleFallback));
                                should_exit = true;
                                break;
                            }
                            let Some((sink_for, on_fault)) =
                                callbacks.lock().unwrap_or_else(|e| e.into_inner()).take()
                            else {
                                // Cancelled meanwhile: listen no longer than needed.
                                mode = Some(match waiting {
                                    WorkerMode::Prepared => WorkerMode::WarmIdle {
                                        expires: Instant::now(),
                                    },
                                    waiting => waiting,
                                });
                                let _ = attached_tx
                                    .send(Err(AttachError::StreamError(MicError::OpenTimeout)));
                                continue;
                            };
                            let converter = Converter::new(
                                format.channels,
                                format.sample_rate,
                                format.output_rate,
                            );
                            let sink = sink_for(format.output_rate);
                            mode = Some(WorkerMode::Active(ActiveTake {
                                endpoint_id: endpoint_id.clone(),
                                is_bluetooth,
                                converter,
                                sink: Some(sink),
                                on_fault: Some(on_fault),
                                live,
                                open_epoch,
                                first_frames_ack: None,
                                open_deadline: None,
                                stopping_tail: None,
                                discontinuity: DiscontinuityTracker::new(Instant::now()),
                            }));
                            let _ = attached_tx.send(Ok(format));
                        }
                        Some(WorkerMode::Active(existing)) => {
                            mode = Some(WorkerMode::Active(existing));
                            let _ = attached_tx.send(Err(AttachError::StaleFallback));
                        }
                        None => {
                            exiting.store(true, Ordering::Release);
                            let _ = attached_tx.send(Err(AttachError::StaleFallback));
                            should_exit = true;
                            break;
                        }
                    }
                }
            }
        }
    }

    // Ensure ring buffer is zeroized and stream stopped on exit.
    exiting.store(true, Ordering::Release);
    if let Some(WorkerMode::PreRoll { mut ring, .. }) = mode.take() {
        ring.clear_and_zeroize();
    }
    let _ = unsafe { wasapi.client.Stop() };
}

/// Starts a prepared stream, and waits for its first packet: after a sleep or a
/// driver reset, `Start` can succeed on a stream that stays silent for good.
fn start_prepared(wasapi: &OpenedWasapi, live: &AtomicBool) -> bool {
    if unsafe { wasapi.client.Start() }.is_err() {
        return false;
    }
    let deadline = Instant::now() + PREPARED_FIRST_PACKET;
    while live.load(Ordering::Acquire) {
        match unsafe { wasapi.capture.GetNextPacketSize() } {
            Ok(0) if Instant::now() < deadline => thread::sleep(Duration::from_millis(3)),
            Ok(frames) => return frames != 0,
            Err(_) => return false,
        }
    }
    // Cancelled: the caller sees to it.
    true
}

/// Stops listening and empties the stream, ready for another `Start`.
fn stop_and_prepare(client: &IAudioClient) -> bool {
    unsafe { client.Stop() }.is_ok() && unsafe { client.Reset() }.is_ok()
}

fn tail_grace(audio_mode: MicAudioMode) -> Duration {
    match audio_mode {
        MicAudioMode::Speech => SPEECH_TAIL_GRACE,
        MicAudioMode::Raw => RAW_TAIL_GRACE,
    }
}

#[allow(clippy::too_many_arguments)]
fn complete_active_take(
    wasapi: &OpenedWasapi,
    format: CaptureFormat,
    missing: &MicError,
    mode: WorkerMode,
    end: End,
    audio_mode: MicAudioMode,
    is_bluetooth: bool,
    standby: &Arc<StandbyCoordinator>,
) -> Option<WorkerMode> {
    let WorkerMode::Active(mut take) = mode else {
        return Some(mode);
    };
    let done = take.stopping_tail.take().map(|t| t.done);
    let action = standby.post_take_action(end, audio_mode, is_bluetooth, take.open_epoch, false);

    match (end, action) {
        (End::Finish, PostTakeAction::Stop | PostTakeAction::Prepare) => {
            let _ = unsafe { wasapi.client.Stop() };
            // Final drain after Stop() captures the last hardware packet cleanly.
            let _ = drain_to_active(&wasapi.capture, format, &mut take, missing);
            take.finish_sink();
            if let Some(tx) = done {
                let _ = tx.send(StopOutcome::Exited);
            }
            None
        }
        (End::Finish, PostTakeAction::WarmAfterUse) => {
            let _ = drain_to_active(&wasapi.capture, format, &mut take, missing);
            take.finish_sink();
            if let Some(tx) = done {
                let _ = tx.send(StopOutcome::ParkedInStandby);
            }
            Some(WorkerMode::WarmIdle {
                expires: Instant::now() + WARM_AFTER_USE_TTL,
            })
        }
        (End::Finish, PostTakeAction::PreRoll) => {
            let _ = drain_to_active(&wasapi.capture, format, &mut take, missing);
            take.finish_sink();
            if let Some(tx) = done {
                let _ = tx.send(StopOutcome::ParkedInStandby);
            }
            Some(WorkerMode::PreRoll {
                converter: Converter::new(format.channels, format.sample_rate, format.output_rate),
                ring: PreRollRing::for_rate(format.output_rate),
            })
        }
        (End::Abort, PostTakeAction::PreRoll) => {
            take.abort_sink();
            if let Some(tx) = done {
                let _ = tx.send(StopOutcome::ParkedInStandby);
            }
            Some(WorkerMode::PreRoll {
                converter: Converter::new(format.channels, format.sample_rate, format.output_rate),
                ring: PreRollRing::for_rate(format.output_rate),
            })
        }
        (End::Abort, PostTakeAction::Prepare) if stop_and_prepare(&wasapi.client) => {
            take.abort_sink();
            if let Some(tx) = done {
                let _ = tx.send(StopOutcome::ParkedPrepared);
            }
            Some(WorkerMode::Prepared)
        }
        (End::Abort, _) => {
            let _ = unsafe { wasapi.client.Stop() };
            take.abort_sink();
            if let Some(tx) = done {
                let _ = tx.send(StopOutcome::Exited);
            }
            None
        }
    }
}

fn drain_to_active(
    capture: &IAudioCaptureClient,
    format: CaptureFormat,
    take: &mut ActiveTake,
    missing: &MicError,
) -> Result<(), MicError> {
    let fault_missing = if take.first_frames_ack.is_some() {
        missing.clone()
    } else {
        MicError::Disconnected
    };
    loop {
        let next_frames = unsafe { capture.GetNextPacketSize() }
            .map_err(|e| map_hresult(e.code(), fault_missing.clone(), Some(format)))?;
        if next_frames == 0 {
            break;
        }
        let mut data_ptr: *mut u8 = ptr::null_mut();
        let mut num_frames: u32 = 0;
        let mut flags: u32 = 0;
        unsafe { capture.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None) }
            .map_err(|e| map_hresult(e.code(), fault_missing.clone(), Some(format)))?;

        let discontinuous = (flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32) != 0;
        let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null();
        let sustained_fault = take.discontinuity.on_packet(Instant::now(), discontinuous);

        if num_frames > 0 && !sustained_fault && take.live.load(Ordering::Acquire) {
            if let Some(sink) = take.sink.as_mut() {
                if silent {
                    take.converter
                        .push_silence(num_frames as usize, |part| sink.push(part));
                } else {
                    feed_raw_packet(
                        &mut take.converter,
                        data_ptr,
                        num_frames as usize,
                        format,
                        |part| sink.push(part),
                    );
                }
            }
            if let Some(ack) = take.first_frames_ack.take() {
                take.open_deadline = None;
                let _ = ack.send(Ok(ActiveReady {
                    format,
                    endpoint_id: take.endpoint_id.clone(),
                    is_bluetooth: take.is_bluetooth,
                }));
            }
        }

        let release_res = unsafe { capture.ReleaseBuffer(num_frames) }
            .map_err(|e| map_hresult(e.code(), fault_missing.clone(), Some(format)));
        release_res?;

        if sustained_fault {
            return Err(MicError::Other);
        }
    }
    Ok(())
}

fn drain_to_preroll(
    capture: &IAudioCaptureClient,
    format: CaptureFormat,
    converter: &mut Converter,
    ring: &mut PreRollRing,
) -> Result<(), MicError> {
    loop {
        let next_frames = unsafe { capture.GetNextPacketSize() }
            .map_err(|e| map_hresult(e.code(), MicError::Disconnected, Some(format)))?;
        if next_frames == 0 {
            break;
        }
        let mut data_ptr: *mut u8 = ptr::null_mut();
        let mut num_frames: u32 = 0;
        let mut flags: u32 = 0;
        unsafe { capture.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None) }
            .map_err(|e| map_hresult(e.code(), MicError::Disconnected, Some(format)))?;

        let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null();
        if num_frames > 0 {
            if silent {
                converter.push_silence(num_frames as usize, |part| ring.push(part));
            } else {
                feed_raw_packet(converter, data_ptr, num_frames as usize, format, |part| {
                    ring.push(part)
                });
            }
        }
        unsafe { capture.ReleaseBuffer(num_frames) }
            .map_err(|e| map_hresult(e.code(), MicError::Disconnected, Some(format)))?;
    }
    Ok(())
}

fn drain_and_discard(capture: &IAudioCaptureClient) -> Result<(), MicError> {
    loop {
        let next_frames = unsafe { capture.GetNextPacketSize() }
            .map_err(|e| map_hresult(e.code(), MicError::Disconnected, None))?;
        if next_frames == 0 {
            break;
        }
        let mut data_ptr: *mut u8 = ptr::null_mut();
        let mut num_frames: u32 = 0;
        let mut flags: u32 = 0;
        unsafe { capture.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None) }
            .map_err(|e| map_hresult(e.code(), MicError::Disconnected, None))?;
        unsafe { capture.ReleaseBuffer(num_frames) }
            .map_err(|e| map_hresult(e.code(), MicError::Disconnected, None))?;
    }
    Ok(())
}

/// Convert a raw non-silent WASAPI packet buffer safely without alignment UB
/// or heap allocations.
fn feed_raw_packet(
    converter: &mut Converter,
    data_ptr: *const u8,
    num_frames: usize,
    format: CaptureFormat,
    mut emit: impl FnMut(&[i16]),
) {
    let total_samples = num_frames.saturating_mul(usize::from(format.channels));
    let total_bytes = total_samples.saturating_mul(format.sample_format.bytes_per_sample());
    if total_bytes == 0 {
        return;
    }
    let bytes = unsafe { std::slice::from_raw_parts(data_ptr, total_bytes) };

    macro_rules! push_typed {
        ($ty:ty, $width:expr, $decode:expr) => {{
            if data_ptr.align_offset(align_of::<$ty>()) == 0 {
                let slice =
                    unsafe { std::slice::from_raw_parts(data_ptr.cast::<$ty>(), total_samples) };
                converter.push(slice, &mut emit);
            } else {
                // Alignment-safe fallback for non-aligned buffers (keeps whole frames intact).
                let ch = usize::from(format.channels);
                let mut scratch = [<$ty>::default(); 512];
                let usable = (scratch.len() / ch).max(1) * ch;
                let mut chunks = bytes.chunks_exact($width);
                loop {
                    let mut filled = 0;
                    while filled < usable {
                        let Some(raw) = chunks.next() else {
                            break;
                        };
                        scratch[filled] = $decode(raw);
                        filled += 1;
                    }
                    if filled == 0 {
                        break;
                    }
                    converter.push(&scratch[..filled], &mut emit);
                }
            }
        }};
    }

    match format.sample_format {
        CaptureSampleFormat::F32 => {
            push_typed!(f32, 4, |b: &[u8]| f32::from_le_bytes([
                b[0], b[1], b[2], b[3]
            ]))
        }
        CaptureSampleFormat::I32 => {
            push_typed!(i32, 4, |b: &[u8]| i32::from_le_bytes([
                b[0], b[1], b[2], b[3]
            ]))
        }
        CaptureSampleFormat::I16 => {
            push_typed!(i16, 2, |b: &[u8]| i16::from_le_bytes([b[0], b[1]]))
        }
        CaptureSampleFormat::U16 => {
            push_typed!(u16, 2, |b: &[u8]| u16::from_le_bytes([b[0], b[1]]))
        }
        CaptureSampleFormat::I24 => converter.push_i24(bytes, emit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bluetooth_detection_matches_enumerators_and_hfp_heuristics_without_false_positives() {
        assert!(detect_bluetooth(Some("BTHENUM"), None, "AirPods", None));
        assert!(detect_bluetooth(Some("BTHHFENUM"), None, "Casque", None));
        assert!(detect_bluetooth(Some("bth"), None, "Device", None));
        assert!(detect_bluetooth(
            Some("SWD"),
            Some(r"BTHENUM\{0000111e-0000-1000-8000-00805f9b34fb}"),
            "WH-1000XM5",
            None
        ));
        assert!(detect_bluetooth(
            Some("SWD"),
            None,
            "AirPods Pro Hands-Free AG Audio",
            None
        ));
        assert!(detect_bluetooth(
            Some("SWD"),
            None,
            "Casque Sony (Mains libres)",
            None
        ));
        assert!(detect_bluetooth(Some("SWD"), None, "Bose QC45 (HFP)", None));

        // Wired USB / onboard devices must NOT be classified as Bluetooth.
        assert!(!detect_bluetooth(
            Some("USB"),
            Some(r"USB\VID_1235&PID_8210"),
            "Focusrite Scarlett 2i2 USB",
            None
        ));
        assert!(!detect_bluetooth(
            Some("HDAUDIO"),
            None,
            "Microphone (Realtek High Definition Audio)",
            None
        ));
        assert!(!detect_bluetooth(
            Some("USB"),
            None,
            "Logitech G Pro USB Headset",
            None
        ));
    }

    #[test]
    fn parse_wave_format_handles_pcm_float_and_extensible_including_i24() {
        // Standard WAVEFORMATEX: 48 kHz stereo 24-bit PCM.
        let wf_i24 = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * 6,
            nBlockAlign: 6,
            wBitsPerSample: 24,
            cbSize: 0,
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&wf_i24 as *const WAVEFORMATEX).cast::<u8>(),
                size_of::<WAVEFORMATEX>(),
            )
        };
        assert_eq!(
            parse_wave_format(bytes).unwrap(),
            CaptureFormat {
                sample_rate: 48_000,
                channels: 2,
                sample_format: CaptureSampleFormat::I24,
                output_rate: PcmRate::Hz48000,
            }
        );

        // WAVEFORMATEXTENSIBLE: 44.1 kHz mono IEEE_FLOAT -> output 16 kHz.
        let mut ext = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                nChannels: 1,
                nSamplesPerSec: 44_100,
                nAvgBytesPerSec: 44_100 * 4,
                nBlockAlign: 4,
                wBitsPerSample: 32,
                cbSize: 22,
            },
            SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
            ..Default::default()
        };
        ext.Samples.wValidBitsPerSample = 32;
        let ext_bytes = unsafe {
            std::slice::from_raw_parts(
                (&ext as *const WAVEFORMATEXTENSIBLE).cast::<u8>(),
                size_of::<WAVEFORMATEXTENSIBLE>(),
            )
        };
        assert_eq!(
            parse_wave_format(ext_bytes).unwrap(),
            CaptureFormat {
                sample_rate: 44_100,
                channels: 1,
                sample_format: CaptureSampleFormat::F32,
                output_rate: PcmRate::Hz16000,
            }
        );

        // WAVEFORMATEXTENSIBLE: 24-in-32 PCM (MSB-aligned in i32 container).
        ext.Samples.wValidBitsPerSample = 24;
        ext.SubFormat = KSDATAFORMAT_SUBTYPE_PCM;
        let ext_bytes = unsafe {
            std::slice::from_raw_parts(
                (&ext as *const WAVEFORMATEXTENSIBLE).cast::<u8>(),
                size_of::<WAVEFORMATEXTENSIBLE>(),
            )
        };
        assert_eq!(
            parse_wave_format(ext_bytes).unwrap().sample_format,
            CaptureSampleFormat::I32
        );
    }

    #[test]
    fn client_properties_select_speech_category_or_raw_mode() {
        let speech = build_client_properties(MicAudioMode::Speech);
        assert_eq!(speech.cbSize, size_of::<AudioClientProperties>() as u32);
        assert!(!speech.bIsOffload.as_bool());
        assert_eq!(speech.eCategory, AudioCategory_Speech);
        assert_eq!(speech.Options, AUDCLNT_STREAMOPTIONS_NONE);

        let raw = build_client_properties(MicAudioMode::Raw);
        assert_eq!(raw.cbSize, size_of::<AudioClientProperties>() as u32);
        assert!(!raw.bIsOffload.as_bool());
        assert_eq!(raw.eCategory, AudioCategory_Other);
        assert_eq!(raw.Options, AUDCLNT_STREAMOPTIONS_RAW);
    }

    #[test]
    fn priming_window_tolerates_startup_and_single_transient_discontinuities() {
        let t0 = Instant::now();
        let mut tracker = DiscontinuityTracker::new(t0);

        // Startup priming glitches (first 6 packets or < 120 ms) never abort.
        for ms in [10, 20, 30, 40, 50, 60] {
            assert!(!tracker.on_packet(t0 + Duration::from_millis(ms), true));
        }

        // After priming: a single isolated glitch does NOT abort a healthy take.
        assert!(!tracker.on_packet(t0 + Duration::from_millis(200), true));
        assert!(!tracker.on_packet(t0 + Duration::from_millis(210), false));
        assert!(!tracker.on_packet(t0 + Duration::from_millis(220), true));
        assert!(!tracker.on_packet(t0 + Duration::from_millis(230), false));

        // Sustained consecutive discontinuities DO abort.
        let mut tripped = false;
        for step in 0..CONSECUTIVE_DISCONTINUITY_LIMIT {
            if tracker.on_packet(t0 + Duration::from_millis(300 + u64::from(step) * 10), true) {
                tripped = true;
            }
        }
        assert!(tripped);
    }

    #[test]
    fn preroll_ring_wraps_chronologically_and_zeroizes_on_drain_and_clear() {
        let mut ring = PreRollRing::new(10);
        // Push 14 samples across wrap boundary -> ring retains [5..=14].
        ring.push(&[1, 2, 3, 4, 5, 6]);
        ring.push(&[7, 8, 9, 10, 11, 12, 13, 14]);
        let mut flushed = Vec::new();
        // Flush newest 7 samples -> [8, 9, 10, 11, 12, 13, 14].
        ring.drain_recent(7, |part| flushed.extend_from_slice(part));
        assert_eq!(flushed, [8, 9, 10, 11, 12, 13, 14]);
        // Buffer is completely zeroized after drain.
        assert!(ring.buf.iter().all(|&s| s == 0));
        assert_eq!(ring.len, 0);

        // Push more than capacity at once -> keeps exact tail, zeroizes cleanly.
        ring.push(&[100, 101, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111]);
        let mut flushed = Vec::new();
        ring.drain_recent(10, |part| flushed.extend_from_slice(part));
        assert_eq!(flushed, [102, 103, 104, 105, 106, 107, 108, 109, 110, 111]);
        assert!(ring.buf.iter().all(|&s| s == 0));

        ring.push(&[42, 43, 44]);
        ring.clear_and_zeroize();
        assert!(ring.buf.iter().all(|&s| s == 0));
        assert_eq!(ring.len, 0);
    }

    #[test]
    fn hresult_mapping_preserves_access_denied_and_disconnected() {
        assert_eq!(
            map_hresult(E_ACCESSDENIED, MicError::NotFound, None),
            MicError::AccessDenied
        );
        assert_eq!(
            map_hresult(ERROR_NOT_FOUND.to_hresult(), MicError::NoInput, None),
            MicError::NoInput
        );
        assert_eq!(
            map_hresult(AUDCLNT_E_DEVICE_INVALIDATED, MicError::NotFound, None),
            MicError::Disconnected
        );
    }

    #[test]
    fn standby_warm_after_use_never_stays_warm_on_abort_or_after_disarm() {
        let coord = StandbyCoordinator::default();
        coord.update_config(
            MicWarmMode::WarmAfterUse,
            MicAudioMode::Speech,
            MicChoice::SystemDefault,
            true,
        );
        let epoch = coord.disarm_epoch();
        assert!(
            coord.post_take_action(End::Finish, MicAudioMode::Speech, true, epoch, false)
                == PostTakeAction::WarmAfterUse
        );
        // Changing audio mode prevents reusing a worker from the previous mode.
        assert!(
            coord.post_take_action(End::Finish, MicAudioMode::Raw, true, epoch, false)
                == PostTakeAction::Stop
        );
        assert!(
            coord.post_take_action(End::Abort, MicAudioMode::Speech, true, epoch, false)
                == PostTakeAction::Stop
        );
        // Without Bluetooth, the stream stays prepared, not listening.
        assert!(
            coord.post_take_action(End::Abort, MicAudioMode::Speech, false, epoch, false)
                == PostTakeAction::Prepare
        );
        assert!(coord.may_stay_prepared(MicAudioMode::Speech, false));
        assert!(!coord.may_stay_prepared(MicAudioMode::Speech, true));
        assert!(!coord.may_stay_prepared(MicAudioMode::Raw, false));
        coord.disarm();
        assert!(!coord.may_stay_prepared(MicAudioMode::Speech, false));
        assert!(coord.standby_mode(epoch).is_none());
        assert!(
            coord.post_take_action(End::Finish, MicAudioMode::Speech, true, epoch, false)
                == PostTakeAction::Stop
        );
    }

    #[test]
    fn preroll_suspends_on_bluetooth_and_stops_after_disarm() {
        let coord = StandbyCoordinator::default();
        let (_, epoch, seq) = coord.update_config(
            MicWarmMode::PreRoll,
            MicAudioMode::Speech,
            MicChoice::SystemDefault,
            true,
        );
        assert!(coord.is_preroll_armed(epoch));
        assert!(coord.is_preroll_current(epoch, seq));
        assert!(
            coord.post_take_action(End::Finish, MicAudioMode::Speech, false, epoch, false)
                == PostTakeAction::PreRoll
        );
        assert!(
            coord.post_take_action(End::Finish, MicAudioMode::Speech, true, epoch, false)
                == PostTakeAction::Stop
        );
        coord.disarm();
        assert_eq!(coord.status(), StandbyStatus::Off);
        assert!(!coord.is_preroll_armed(epoch));
        assert!(!coord.is_preroll_current(epoch, seq));
        assert!(!coord.set_status_if_preroll_armed(epoch, StandbyStatus::Active));
        assert!(!coord.set_status_if_preroll_current(
            epoch,
            seq,
            StandbyStatus::SuspendedBluetooth
        ));
        assert_eq!(coord.status(), StandbyStatus::Off);
        assert!(
            coord.post_take_action(End::Finish, MicAudioMode::Speech, false, epoch, false)
                == PostTakeAction::Stop
        );
    }

    #[test]
    fn is_preroll_armed_rejects_stale_epoch_and_mode_switch() {
        let coord = StandbyCoordinator::default();
        let (_, epoch1, seq1) = coord.update_config(
            MicWarmMode::PreRoll,
            MicAudioMode::Speech,
            MicChoice::SystemDefault,
            true,
        );
        assert!(coord.is_preroll_armed(epoch1));
        assert!(coord.set_status_if_preroll_current(
            epoch1,
            seq1,
            StandbyStatus::SuspendedBluetooth
        ));
        assert_eq!(coord.status(), StandbyStatus::SuspendedBluetooth);

        // Switching to WarmAfterUse invalidates is_preroll_armed immediately even before disarm.
        let (_, epoch2, seq2) = coord.update_config(
            MicWarmMode::WarmAfterUse,
            MicAudioMode::Speech,
            MicChoice::SystemDefault,
            true,
        );
        assert_eq!(epoch2, epoch1);
        assert_ne!(seq2, seq1);
        assert!(!coord.is_preroll_armed(epoch1));
        assert!(!coord.is_preroll_current(epoch1, seq1));

        // Re-arming PreRoll on a new device bumps config_seq; disarming bumps disarm_epoch.
        let (_, epoch3, seq3) = coord.update_config(
            MicWarmMode::PreRoll,
            MicAudioMode::Raw,
            MicChoice::Named {
                id: "mic-2".into(),
                name: "Mic 2".into(),
            },
            true,
        );
        assert!(coord.is_preroll_armed(epoch3));
        assert!(coord.is_preroll_current(epoch3, seq3));
        assert!(!coord.is_preroll_current(epoch3, seq1));

        coord.disarm();
        assert!(!coord.is_preroll_armed(epoch3));
        assert_ne!(coord.disarm_epoch(), epoch3);
    }

    /// A worker in standby: it only leaves on `Shutdown`, like the real one.
    fn standby_worker(endpoint_id: &str) -> StandbyWorkerHandle {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        StandbyWorkerHandle {
            endpoint_id: endpoint_id.into(),
            audio_mode: MicAudioMode::Speech,
            is_bluetooth: false,
            cmd_tx,
            control_event: Arc::new(EventHandle::new_manual().unwrap()),
            exiting: Arc::new(AtomicBool::new(false)),
            thread: thread::spawn(move || {
                while !matches!(cmd_rx.recv(), Ok(WorkerCmd::Shutdown) | Err(_)) {}
            }),
        }
    }

    #[test]
    fn a_worker_still_in_standby_is_told_to_stop_before_being_joined() {
        let (done_tx, done_rx) = mpsc::channel();
        let worker = standby_worker("ep-1");
        thread::spawn(move || {
            worker.shutdown_and_join();
            let _ = done_tx.send(());
        });
        assert!(done_rx.recv_timeout(Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn retiring_a_wedged_worker_never_waits_for_it() {
        let coord = StandbyCoordinator::default();
        let (release, wedged) = mpsc::channel::<()>();
        let mut worker = standby_worker("ep-1");
        // Like a worker waiting for the MTA thread that retires it.
        worker.thread = thread::spawn(move || {
            let _ = wedged.recv();
        });
        let started = Instant::now();
        coord.retire(worker);
        coord.retire(standby_worker("ep-2"));
        assert!(started.elapsed() < Duration::from_secs(1));
        // Only the wedged one is left, and it does not hold up the shutdown.
        coord.join_late_opens(Duration::from_millis(500));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(coord.late_opens.lock().unwrap().len(), 1);
        release.send(()).unwrap();
        coord.join_late_opens(Duration::from_secs(10));
        assert!(coord.late_opens.lock().unwrap().is_empty());
    }

    #[test]
    fn a_new_device_format_restarts_the_standby_of_that_device() {
        let (tx, rx) = mpsc::channel();
        let notifier = EndpointNotifierCom::into_interface(tx);
        for (key, expected) in [
            (PKEY_AudioEngine_DeviceFormat, true),
            (PKEY_Device_FriendlyName, false),
        ] {
            unsafe { notifier.OnPropertyValueChanged(w!("ep-1"), key) }.unwrap();
            let Ok(MtaCmd::EndpointNotification {
                default_capture_changed: false,
                device_id: Some(id),
                invalidate_all,
                format_changed,
            }) = rx.try_recv()
            else {
                panic!("no notification");
            };
            assert_eq!(id, "ep-1");
            assert_eq!((invalidate_all, format_changed), (expected, expected));
        }
        unsafe { notifier.OnPropertyValueChanged(w!("ep-1"), PKEY_Device_InstanceId) }.unwrap();
        assert!(rx.try_recv().is_err());

        let coord = StandbyCoordinator::default();
        let (_, epoch, seq) = coord.update_config(
            MicWarmMode::PreRoll,
            MicAudioMode::Speech,
            MicChoice::SystemDefault,
            true,
        );
        coord.install_standby_worker(standby_worker("ep-1"), epoch, seq);
        assert!(coord.take_worker_on("ep-2").is_none());
        coord.retire(coord.take_worker_on("ep-1").unwrap());
        assert!(!coord.has_worker_for("ep-1", MicAudioMode::Speech));
        coord.join_late_opens(Duration::from_secs(10));
        assert!(coord.late_opens.lock().unwrap().is_empty());
    }

    #[test]
    fn a_default_microphone_changed_during_the_take_keeps_the_new_preroll() {
        let coord = StandbyCoordinator::default();
        let (_, epoch, seq) = coord.update_config(
            MicWarmMode::PreRoll,
            MicAudioMode::Speech,
            MicChoice::SystemDefault,
            true,
        );
        coord.note_standby_endpoint("old", seq);
        // Same device after the take: back to pre-roll.
        assert!(coord.park_worker(standby_worker("old"), epoch).is_none());
        let in_use = coord.take_worker_for("old", MicAudioMode::Speech).unwrap();

        // The default changes during the take; pre-roll restarts on it.
        coord.note_standby_endpoint("new", seq);
        coord.install_standby_worker(standby_worker("new"), epoch, seq);
        let evicted = coord.park_worker(in_use, epoch).unwrap();
        assert_eq!(evicted.endpoint_id, "old");
        evicted.shutdown_and_join();
        assert!(coord.has_worker_for("new", MicAudioMode::Speech));

        // A stale resolution never overrides a newer configuration.
        coord.note_standby_endpoint("stale", seq.wrapping_sub(1));
        let current = coord.take_worker_for("new", MicAudioMode::Speech).unwrap();
        assert!(coord.park_worker(current, epoch).is_none());
        coord.disarm().unwrap().shutdown_and_join();
    }

    #[test]
    fn clear_status_if_idle_and_take_worker_reap_exiting_worker() {
        let coord = StandbyCoordinator::default();
        let (_, epoch, seq) = coord.update_config(
            MicWarmMode::PreRoll,
            MicAudioMode::Speech,
            MicChoice::SystemDefault,
            true,
        );

        let (release_tx, release_rx) = mpsc::channel::<()>();
        let exiting = Arc::new(AtomicBool::new(false));
        let (cmd_tx, _cmd_rx) = mpsc::channel();
        let control_event = Arc::new(EventHandle::new_manual().unwrap());
        let handle = thread::spawn(move || {
            let _ = release_rx.recv();
        });
        coord.install_standby_worker(
            StandbyWorkerHandle {
                endpoint_id: "ep-1".into(),
                audio_mode: MicAudioMode::Speech,
                is_bluetooth: false,
                cmd_tx,
                control_event,
                exiting: exiting.clone(),
                thread: handle,
            },
            epoch,
            seq,
        );
        coord.set_status(StandbyStatus::Active);

        // While worker is still alive (exiting == false), clear_status_if_idle preserves Active.
        coord.clear_status_if_idle();
        assert_eq!(coord.status(), StandbyStatus::Active);
        assert!(coord.has_worker_for("ep-1", MicAudioMode::Speech));
        assert!(!coord.has_worker_for("ep-1", MicAudioMode::Raw));

        // As soon as the worker marks exiting = true (even before the OS thread terminates),
        // clear_status_if_idle clears Active -> Off and reaps the handle without blocking.
        exiting.store(true, Ordering::Release);
        coord.clear_status_if_idle();
        assert_eq!(coord.status(), StandbyStatus::Off);
        assert!(!coord.has_worker_for("ep-1", MicAudioMode::Speech));
        let _ = release_tx.send(());

        // Same for take_worker_for: skips & cleans up an exiting worker instead of handing it out.
        let (release_tx2, release_rx2) = mpsc::channel::<()>();
        let exiting2 = Arc::new(AtomicBool::new(false));
        let (cmd_tx2, _cmd_rx2) = mpsc::channel();
        let control_event2 = Arc::new(EventHandle::new_manual().unwrap());
        let handle2 = thread::spawn(move || {
            let _ = release_rx2.recv();
        });
        coord.install_standby_worker(
            StandbyWorkerHandle {
                endpoint_id: "ep-2".into(),
                audio_mode: MicAudioMode::Speech,
                is_bluetooth: false,
                cmd_tx: cmd_tx2,
                control_event: control_event2,
                exiting: exiting2.clone(),
                thread: handle2,
            },
            epoch,
            seq,
        );
        coord.set_status(StandbyStatus::Active);
        exiting2.store(true, Ordering::Release);
        assert!(
            coord
                .take_worker_for("ep-2", MicAudioMode::Speech)
                .is_none()
        );
        assert_eq!(coord.status(), StandbyStatus::Off);
        let _ = release_tx2.send(());
    }
}
