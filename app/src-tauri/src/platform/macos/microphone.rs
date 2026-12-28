//! macOS CPAL microphone backend (CoreAudio) with a 300 ms zeroized RAM
//! pre-roll, 20 s warm standby and the TCC microphone permission.
//!
//! Capture always runs at the device's current nominal rate: CPAL would
//! otherwise change the clock of the hardware for every application.

use crate::{
    ipc::MicrophonePermission,
    model::MicChoice,
    platform::pcm::Converter,
    ports::{
        FaultCallback, MicError, MicInfo, MicStream, Microphone, PcmRate, PcmSink, SinkFactory,
    },
    settings::MicWarmMode,
};
use cpal::{
    BufferSize, Device, Error as CpalError, ErrorKind, Stream, StreamConfig, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroize;

const OPEN_TIMEOUT: Duration = Duration::from_secs(4);
/// Longest wait for real audio once the stream runs (Bluetooth headsets switch
/// profile first and stay silent for a second or two).
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(3);
/// Longest wait for the answer to the system microphone prompt.
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(30);
/// How often a waiting open looks at cancellation and device faults.
const OPEN_CANCEL_SLICE: Duration = Duration::from_millis(10);
const WARM_AFTER_USE_TTL: Duration = Duration::from_secs(20);
/// Circular pre-roll capacity in RAM.
const PRE_ROLL_CAPACITY_MS: usize = 300;
/// Most recent pre-roll handed to a new take (same as on Windows).
const PRE_ROLL_FLUSH_MS: usize = 220;
/// Audio is delivered some time after it was spoken: what is still on its way
/// when the shortcut is released belongs to the take.
const STOP_TAIL_GRACE: Duration = Duration::from_millis(250);
const STOP_TAIL_SLICE: Duration = Duration::from_millis(15);

/// Microphone authorization (TCC), read without ever showing the prompt.
pub(crate) fn microphone_permission() -> MicrophonePermission {
    tcc::status()
}

/// Return once capture is authorized. The first use shows the system prompt and
/// waits for its answer: until then CoreAudio only delivers silence.
fn ensure_authorized(wanted: &AtomicBool) -> Result<(), MicError> {
    match microphone_permission() {
        MicrophonePermission::Authorized => return Ok(()),
        MicrophonePermission::Denied => return Err(MicError::AccessDenied),
        MicrophonePermission::NotDetermined => {}
    }
    let answer = tcc::request().ok_or(MicError::Other)?;
    let deadline = Instant::now() + PERMISSION_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !wanted.load(Ordering::Acquire) || remaining.is_zero() {
            return Err(MicError::OpenTimeout);
        }
        match answer.recv_timeout(remaining.min(OPEN_CANCEL_SLICE)) {
            Ok(true) => return Ok(()),
            Ok(false) => return Err(MicError::AccessDenied),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(MicError::Other),
        }
    }
}

mod tcc {
    use crate::ipc::MicrophonePermission;
    use block2::RcBlock;
    use objc2::{
        msg_send,
        runtime::{AnyClass, Bool},
    };
    use objc2_foundation::NSString;
    use std::sync::mpsc;

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {
        /// `"soun"`. Referencing it also keeps the framework loaded.
        static AVMediaTypeAudio: Option<&'static NSString>;
    }

    fn capture_device() -> Option<(&'static AnyClass, &'static NSString)> {
        // SAFETY: an immutable constant initialized when the framework loads.
        let audio = unsafe { AVMediaTypeAudio }?;
        Some((AnyClass::get(c"AVCaptureDevice")?, audio))
    }

    pub(super) fn status() -> MicrophonePermission {
        let Some((class, audio)) = capture_device() else {
            return MicrophonePermission::NotDetermined;
        };
        // SAFETY: `+ (AVAuthorizationStatus)authorizationStatusForMediaType:(AVMediaType)`,
        // whose result is an `NSInteger`.
        let status: isize = unsafe { msg_send![class, authorizationStatusForMediaType: audio] };
        permission_from_status(status)
    }

    pub(super) fn permission_from_status(status: isize) -> MicrophonePermission {
        match status {
            3 => MicrophonePermission::Authorized,
            0 => MicrophonePermission::NotDetermined,
            // Restricted (1), denied (2) and any future refusal.
            _ => MicrophonePermission::Denied,
        }
    }

    /// Show the system prompt. The answer arrives on the returned channel.
    pub(super) fn request() -> Option<mpsc::Receiver<bool>> {
        let (class, audio) = capture_device()?;
        let (tx, rx) = mpsc::sync_channel(1);
        let answered = RcBlock::new(move |granted: Bool| {
            let _ = tx.try_send(granted.as_bool());
        });
        // SAFETY: `+ (void)requestAccessForMediaType:(AVMediaType)
        // completionHandler:(void (^)(BOOL granted))`. The handler is copied by
        // AVFoundation, may run on any thread and only owns a `SyncSender`.
        unsafe {
            let _: () = msg_send![
                class,
                requestAccessForMediaType: audio,
                completionHandler: &*answered
            ];
        }
        Some(rx)
    }
}

mod transport {
    use objc2_core_foundation::CFString;
    use std::ffi::c_void;

    const SYSTEM_OBJECT: u32 = 1;
    const SCOPE_GLOBAL: u32 = 0x676c_6f62; // 'glob'
    const ELEMENT_MAIN: u32 = 0;
    const UID_TO_DEVICE: u32 = 0x7569_6464; // 'uidd'
    const TRANSPORT_TYPE: u32 = 0x7472_616e; // 'tran'
    pub(super) const BLUETOOTH: u32 = 0x626c_7565; // 'blue'
    pub(super) const BLUETOOTH_LE: u32 = 0x626c_6561; // 'blea'
    pub(super) const CONTINUITY_WIRED: u32 = 0x6363_7764; // 'ccwd'
    pub(super) const CONTINUITY_WIRELESS: u32 = 0x6363_776c; // 'ccwl'
    /// Before macOS 14 told the two apart.
    pub(super) const CONTINUITY: u32 = 0x6363_6170; // 'ccap'
    pub(super) const AGGREGATE: u32 = 0x6772_7570; // 'grup'

    #[repr(C)]
    struct PropertyAddress {
        selector: u32,
        scope: u32,
        element: u32,
    }

    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectGetPropertyData(
            object: u32,
            address: *const PropertyAddress,
            qualifier_size: u32,
            qualifier: *const c_void,
            data_size: *mut u32,
            data: *mut c_void,
        ) -> i32;
    }

    /// Read one global `UInt32` property, optionally qualified by a string.
    fn read_u32(object: u32, selector: u32, qualifier: Option<&CFString>) -> Option<u32> {
        let address = PropertyAddress {
            selector,
            scope: SCOPE_GLOBAL,
            element: ELEMENT_MAIN,
        };
        let qualifier: Option<*const CFString> = qualifier.map(std::ptr::from_ref);
        let (qualifier_size, qualifier_ptr) = match &qualifier {
            Some(string) => (
                size_of::<*const CFString>() as u32,
                std::ptr::from_ref(string).cast(),
            ),
            None => (0, std::ptr::null()),
        };
        let mut value = 0_u32;
        let mut size = size_of::<u32>() as u32;
        // SAFETY: every pointer refers to a live local of the announced size, and
        // the qualifier of 'uidd' is a pointer to a `CFStringRef`.
        let status = unsafe {
            AudioObjectGetPropertyData(
                object,
                &raw const address,
                qualifier_size,
                qualifier_ptr,
                &raw mut size,
                (&raw mut value).cast(),
            )
        };
        (status == 0 && size as usize == size_of::<u32>()).then_some(value)
    }

    /// `kAudioDevicePropertyTransportType` of the device with this persistent UID.
    pub(super) fn of_uid(uid: &str) -> Option<u32> {
        let uid = CFString::from_str(uid);
        let device = read_u32(SYSTEM_OBJECT, UID_TO_DEVICE, Some(&uid)).filter(|&id| id != 0)?;
        read_u32(device, TRANSPORT_TYPE, None).filter(|&kind| kind != 0)
    }
}

/// Whether a microphone is only ever opened for a take, whatever the standby
/// setting. Held open, a Bluetooth one keeps the whole headset in its low quality
/// call profile, and an iPhone (Continuity) stays busy and drains its battery. An
/// aggregate may contain either. The name only counts when CoreAudio does not know.
fn is_on_demand_only(transport: Option<u32>, name: &str) -> bool {
    match transport {
        Some(kind) => matches!(
            kind,
            transport::BLUETOOTH
                | transport::BLUETOOTH_LE
                | transport::CONTINUITY_WIRED
                | transport::CONTINUITY_WIRELESS
                | transport::CONTINUITY
                | transport::AGGREGATE
        ),
        None => {
            let name = name.to_lowercase();
            [
                "airpods",
                "hands-free",
                "handsfree",
                "headset",
                "bluetooth",
                "iphone",
            ]
            .iter()
            .any(|hint| name.contains(hint))
        }
    }
}

/// Zeroized circular ring buffer of mono PCM16 samples used by `MicWarmMode::PreRoll`.
struct RingBuffer {
    buf: Vec<i16>,
    head: usize,
    len: usize,
}

impl RingBuffer {
    fn new(rate: PcmRate) -> Self {
        let capacity = (rate.hz() as usize * PRE_ROLL_CAPACITY_MS / 1000).max(1);
        Self {
            buf: vec![0_i16; capacity],
            head: 0,
            len: 0,
        }
    }

    fn push(&mut self, samples: &[i16]) {
        let cap = self.buf.len();
        if cap == 0 || samples.is_empty() {
            return;
        }
        let mut remaining = if samples.len() >= cap {
            self.head = 0;
            self.len = 0;
            &samples[samples.len() - cap..]
        } else {
            samples
        };
        while !remaining.is_empty() {
            let write_pos = (self.head + self.len) % cap;
            let contiguous = (cap - write_pos).min(remaining.len());
            self.buf[write_pos..write_pos + contiguous].copy_from_slice(&remaining[..contiguous]);
            if self.len + contiguous <= cap {
                self.len += contiguous;
            } else {
                let overflow = self.len + contiguous - cap;
                self.head = (self.head + overflow) % cap;
                self.len = cap;
            }
            remaining = &remaining[contiguous..];
        }
    }

    /// Hand over at most the `limit` latest samples, then forget everything.
    fn drain_recent_into(&mut self, limit: usize, sink: &mut dyn PcmSink) {
        let count = self.len.min(limit);
        if count > 0 {
            let cap = self.buf.len();
            let start = (self.head + self.len - count) % cap;
            let first = count.min(cap - start);
            sink.push(&self.buf[start..start + first]);
            if count > first {
                sink.push(&self.buf[..count - first]);
            }
        }
        self.clear_and_zeroize();
    }

    fn clear_and_zeroize(&mut self) {
        // On the slice: `Vec::zeroize` would also truncate the ring to nothing.
        self.buf.as_mut_slice().zeroize();
        self.head = 0;
        self.len = 0;
    }
}

impl Drop for RingBuffer {
    fn drop(&mut self) {
        self.buf.zeroize();
    }
}

enum CaptureTarget {
    WarmDiscard,
    PreRoll(RingBuffer),
    Active {
        sink: Box<dyn PcmSink>,
        /// `None` until `open` returns: an earlier fault is its error.
        on_fault: Option<FaultCallback>,
    },
    Closed,
}

impl CaptureTarget {
    /// Close the target. A pre-roll ring is zeroized as it drops.
    fn close_and_take_sink(&mut self) -> Option<Box<dyn PcmSink>> {
        match std::mem::replace(self, Self::Closed) {
            Self::Active { sink, .. } => Some(sink),
            Self::PreRoll(_) | Self::WarmDiscard | Self::Closed => None,
        }
    }
}

struct CallbackState {
    converter: Converter,
    channels: u16,
    input_rate: u32,
    output_rate: PcmRate,
    target: CaptureTarget,
    /// The current take received audio, pre-roll included.
    heard: bool,
    /// Wakes the `open` waiting for that first audio.
    first_frame: Option<mpsc::SyncSender<()>>,
    /// Why the stream died.
    fault: Option<MicError>,
}

impl CallbackState {
    fn new(channels: u16, input_rate: u32, output_rate: PcmRate, target: CaptureTarget) -> Self {
        Self {
            converter: Converter::new(channels, input_rate, output_rate),
            channels,
            input_rate,
            output_rate,
            target,
            heard: false,
            first_frame: None,
            fault: None,
        }
    }

    fn reset_converter(&mut self) {
        self.converter = Converter::new(self.channels, self.input_rate, self.output_rate);
    }

    fn handle_samples(&mut self, data: &[f32]) {
        if matches!(self.target, CaptureTarget::Closed) {
            return;
        }
        let target = &mut self.target;
        self.converter.push(data, |pcm16| match target {
            CaptureTarget::Active { sink, .. } => sink.push(pcm16),
            CaptureTarget::PreRoll(ring) => ring.push(pcm16),
            CaptureTarget::WarmDiscard | CaptureTarget::Closed => {}
        });
        if !self.heard && !data.is_empty() && matches!(self.target, CaptureTarget::Active { .. }) {
            self.heard = true;
            if let Some(waiting) = self.first_frame.take() {
                let _ = waiting.try_send(());
            }
        }
    }

    /// Hand a standby stream over to a take.
    fn attach(&mut self, mut sink: Box<dyn PcmSink>) {
        self.heard = false;
        if let CaptureTarget::PreRoll(mut ring) =
            std::mem::replace(&mut self.target, CaptureTarget::Closed)
        {
            self.heard = ring.len > 0;
            let recent = self.output_rate.hz() as usize * PRE_ROLL_FLUSH_MS / 1000;
            ring.drain_recent_into(recent, sink.as_mut());
        }
        self.target = CaptureTarget::Active {
            sink,
            on_fault: None,
        };
    }

    /// End a take and keep the stream running for the next one. The sink is
    /// returned for `finish` or `abort`; `normal` first flushes the converter.
    fn park(&mut self, mode: MicWarmMode, normal: bool) -> Option<Box<dyn PcmSink>> {
        let mut sink = self.target.close_and_take_sink();
        if normal && let Some(sink) = sink.as_mut() {
            self.converter.finish(|pcm16| sink.push(pcm16));
        }
        self.reset_converter();
        self.target = match mode {
            MicWarmMode::PreRoll => CaptureTarget::PreRoll(RingBuffer::new(self.output_rate)),
            MicWarmMode::WarmAfterUse | MicWarmMode::OnDemand => CaptureTarget::WarmDiscard,
        };
        sink
    }
}

/// Wait until the take receives real audio, so that "listening" is never
/// announced to a user nobody hears yet.
fn wait_first_frame(
    shared: &Mutex<CallbackState>,
    dead: &AtomicBool,
    wanted: &AtomicBool,
    timeout: Duration,
) -> Result<(), MicError> {
    let lock = || shared.lock().unwrap_or_else(|e| e.into_inner());
    let arrived = {
        let mut state = lock();
        if state.heard {
            return Ok(());
        }
        let (tx, rx) = mpsc::sync_channel(1);
        state.first_frame = Some(tx);
        rx
    };
    let deadline = Instant::now() + timeout;
    loop {
        if dead.load(Ordering::Acquire) {
            return Err(lock().fault.clone().unwrap_or(MicError::Disconnected));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !wanted.load(Ordering::Acquire) || remaining.is_zero() {
            return Err(MicError::OpenTimeout);
        }
        if arrived
            .recv_timeout(remaining.min(OPEN_CANCEL_SLICE))
            .is_ok()
        {
            return Ok(());
        }
    }
}

struct LiveStream {
    device_id: String,
    /// Never kept as a standby stream, see [`is_on_demand_only`].
    on_demand_only: bool,
    output_rate: PcmRate,
    shared: Arc<Mutex<CallbackState>>,
    dead: Arc<AtomicBool>,
    /// Ready but stopped: macOS shows no microphone in use, nothing is heard.
    prepared: bool,
    // Held last so stopping closes the stream cleanly after state teardown.
    stream: Stream,
}

impl LiveStream {
    fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Acquire)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, CallbackState> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stop listening but stay ready to start again. `false` if it cannot.
    fn prepare(&mut self) -> bool {
        self.prepared = !self.is_dead() && self.stream.pause().is_ok();
        self.prepared
    }

    /// Start a prepared stream, unless its device changed format meanwhile.
    fn wake(&mut self, current: &StreamConfig) -> bool {
        if !self.prepared {
            return true;
        }
        let same_format = {
            let state = self.state();
            state.channels == current.channels && state.input_rate == current.sample_rate
        };
        // Never start CoreAudio while holding the lock its callback takes.
        self.prepared = !(same_format && self.stream.play().is_ok());
        !self.prepared
    }

    fn close_and_drop(self) {
        // Never stop CoreAudio while holding the lock its callback takes.
        let sink = self.state().target.close_and_take_sink();
        drop(self.stream);
        if let Some(sink) = sink {
            sink.abort();
        }
    }
}

#[derive(Clone)]
struct StandbyConfig {
    mode: MicWarmMode,
    choice: MicChoice,
    allowed: bool,
}

impl Default for StandbyConfig {
    fn default() -> Self {
        Self {
            mode: MicWarmMode::OnDemand,
            choice: MicChoice::SystemDefault,
            allowed: false,
        }
    }
}

fn choice_matches(choice: &MicChoice, device_id: &str) -> bool {
    match choice {
        MicChoice::SystemDefault => true,
        MicChoice::Named { id, .. } => id == device_id,
    }
}

struct StandbySlot {
    stream: LiveStream,
    generation: u64,
}

struct StandbyState {
    config: StandbyConfig,
    slot: Option<StandbySlot>,
}

struct StandbyManager {
    inner: Mutex<StandbyState>,
    disarm_epoch: AtomicU64,
    generation: AtomicU64,
}

impl Default for StandbyManager {
    fn default() -> Self {
        Self {
            inner: Mutex::new(StandbyState {
                config: StandbyConfig::default(),
                slot: None,
            }),
            disarm_epoch: AtomicU64::new(0),
            generation: AtomicU64::new(0),
        }
    }
}

enum StoreStreamOutcome {
    Stored {
        generation: u64,
        replaced: Option<LiveStream>,
    },
    Rejected(LiveStream),
}

impl StandbyManager {
    fn state(&self) -> std::sync::MutexGuard<'_, StandbyState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn disarm_epoch(&self) -> u64 {
        self.disarm_epoch.load(Ordering::Acquire)
    }

    fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn take_matching_stream(&self, device_id: &str) -> Option<LiveStream> {
        self.state()
            .slot
            .take_if(|s| s.stream.device_id == device_id && !s.stream.is_dead())
            .map(|s| s.stream)
    }

    fn take_any_stream(&self) -> Option<LiveStream> {
        self.state().slot.take().map(|s| s.stream)
    }

    fn close_any_stream(&self) {
        if let Some(old) = self.take_any_stream() {
            old.close_and_drop();
        }
    }

    fn store_stream_if(
        &self,
        stream: LiveStream,
        expected_epoch: u64,
        expected_mode: MicWarmMode,
    ) -> StoreStreamOutcome {
        let mut state = self.state();
        if !state.config.allowed
            || self.disarm_epoch() != expected_epoch
            || state.config.mode != expected_mode
            || !choice_matches(&state.config.choice, &stream.device_id)
            || stream.on_demand_only
            || stream.is_dead()
        {
            return StoreStreamOutcome::Rejected(stream);
        }
        let generation = self.next_generation();
        let old = state.slot.replace(StandbySlot { stream, generation });
        StoreStreamOutcome::Stored {
            generation,
            replaced: old.map(|s| s.stream),
        }
    }

    fn expire_generation(&self, expected_gen: u64) -> Option<LiveStream> {
        self.state()
            .slot
            .take_if(|s| s.generation == expected_gen)
            .map(|s| s.stream)
    }

    /// Keep a stream ready but silent for the next take, or close it when the
    /// settings, the device or a password field say otherwise.
    fn keep_prepared(&self, mut live: LiveStream, expected_epoch: u64) {
        if !live.prepared && !live.prepare() {
            live.close_and_drop();
            return;
        }
        match self.store_stream_if(live, expected_epoch, MicWarmMode::WarmAfterUse) {
            StoreStreamOutcome::Stored { replaced, .. } => {
                if let Some(old) = replaced {
                    old.close_and_drop();
                }
            }
            StoreStreamOutcome::Rejected(rejected) => rejected.close_and_drop(),
        }
    }

    /// How to keep the stream of a take that just ended, if at all. A cancelled
    /// take (`normal == false`) only returns to pre-roll, which was already on.
    /// Some devices are always let go, see [`is_on_demand_only`].
    fn retained_mode(
        &self,
        normal: bool,
        open_epoch: u64,
        device_id: &str,
        on_demand_only: bool,
    ) -> Option<MicWarmMode> {
        if self.disarm_epoch() != open_epoch {
            return None;
        }
        let state = self.state();
        if on_demand_only
            || !state.config.allowed
            || !choice_matches(&state.config.choice, device_id)
        {
            return None;
        }
        match state.config.mode {
            MicWarmMode::PreRoll => Some(MicWarmMode::PreRoll),
            MicWarmMode::WarmAfterUse if normal => Some(MicWarmMode::WarmAfterUse),
            MicWarmMode::WarmAfterUse | MicWarmMode::OnDemand => None,
        }
    }
}

pub struct MacMicrophone {
    standby: Arc<StandbyManager>,
}

impl fmt::Debug for MacMicrophone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MacMicrophone").finish_non_exhaustive()
    }
}

impl MacMicrophone {
    pub fn new() -> Self {
        Self {
            standby: Arc::new(StandbyManager::default()),
        }
    }

    pub fn configure_standby(&self, mode: MicWarmMode, choice: MicChoice, allowed: bool) {
        let (old_stream, epoch) = {
            let mut state = self.standby.state();
            // Anything that disarms from here on (lock, password field) wins over
            // this call, which may take a while.
            let epoch = self.standby.disarm_epoch();
            state.config = StandbyConfig {
                mode,
                choice: choice.clone(),
                allowed,
            };
            let old = if !allowed || mode == MicWarmMode::OnDemand {
                self.standby.disarm_epoch.fetch_add(1, Ordering::AcqRel);
                state.slot.take()
            } else if mode == MicWarmMode::WarmAfterUse {
                // Keep a stream only if it still targets the selected device and
                // is already warm. A pre-roll stream has no expiry to close it.
                state.slot.take_if(|s| {
                    s.stream.is_dead()
                        || !choice_matches(&choice, &s.stream.device_id)
                        || !matches!(s.stream.state().target, CaptureTarget::WarmDiscard)
                })
            } else {
                // Pre-roll, allowed: settled below, once the device is known.
                None
            };
            (old, epoch)
        };
        if let Some(old) = old_stream {
            old.stream.close_and_drop();
        }

        if !allowed || mode == MicWarmMode::OnDemand {
            return;
        }

        // Idle capture never shows the permission prompt, and never holds a
        // Bluetooth headset or an iPhone.
        let input = match resolve_device(&choice) {
            Ok(input)
                if microphone_permission() == MicrophonePermission::Authorized
                    && !input.is_on_demand_only() =>
            {
                input
            }
            _ => {
                self.standby.close_any_stream();
                return;
            }
        };

        if mode == MicWarmMode::WarmAfterUse {
            if self.standby.state().slot.is_none()
                && let Ok(live) = open_stream(input, |_| CaptureTarget::WarmDiscard, false)
            {
                self.standby.keep_prepared(live, epoch);
            }
            return;
        }

        // If an already-open standby stream matches this device, switch it to PreRoll.
        {
            let mut state = self.standby.state();
            if !state.config.allowed
                || state.config.mode != MicWarmMode::PreRoll
                || self.standby.disarm_epoch() != epoch
            {
                return;
            }
            if let Some(slot) = state.slot.as_mut()
                && slot.stream.device_id == input.id
                && !slot.stream.prepared
                && !slot.stream.is_dead()
            {
                let mut cb = slot.stream.state();
                if !matches!(cb.target, CaptureTarget::PreRoll(_)) {
                    cb.reset_converter();
                    cb.target = CaptureTarget::PreRoll(RingBuffer::new(cb.output_rate));
                    drop(cb);
                    // The expiry of the warm stream no longer applies.
                    slot.generation = self.standby.next_generation();
                }
                return;
            }
        }

        self.standby.close_any_stream();

        let pre_roll = |rate| CaptureTarget::PreRoll(RingBuffer::new(rate));
        if let Ok(live) = open_stream(input, pre_roll, true) {
            match self
                .standby
                .store_stream_if(live, epoch, MicWarmMode::PreRoll)
            {
                StoreStreamOutcome::Stored {
                    replaced: Some(old),
                    ..
                } => old.close_and_drop(),
                StoreStreamOutcome::Stored { replaced: None, .. } => {}
                StoreStreamOutcome::Rejected(rejected) => rejected.close_and_drop(),
            }
        }
    }

    pub fn disarm_standby(&self) {
        let old = {
            let mut state = self.standby.state();
            self.standby.disarm_epoch.fetch_add(1, Ordering::AcqRel);
            state.config.allowed = false;
            state.slot.take()
        };
        if let Some(slot) = old {
            slot.stream.close_and_drop();
        }
    }

    /// Like [`Microphone::open`], giving up within some 10 ms once `wanted`
    /// becomes `false`, even while a Bluetooth headset is still waking up or
    /// the system permission prompt is on screen.
    pub fn open_cancellable(
        &self,
        choice: &MicChoice,
        sink_for: SinkFactory,
        on_fault: FaultCallback,
        wanted: Arc<AtomicBool>,
    ) -> Result<Box<dyn MicStream>, MicError> {
        let open_epoch = self.standby.disarm_epoch();
        ensure_authorized(&wanted)?;
        let input = resolve_device(choice)?;

        // Fast path: attach directly to an active warm or pre-roll stream, or
        // start a prepared one.
        let ready = self
            .standby
            .take_matching_stream(&input.id)
            .and_then(|mut live| {
                let awake = !live.prepared
                    || negotiate_input_config(&input.device)
                        .is_ok_and(|current| live.wake(&current));
                if awake {
                    return Some(live);
                }
                live.close_and_drop();
                None
            });
        let live = if let Some(live) = ready {
            let sink = sink_for(live.output_rate);
            live.state().attach(sink);
            live
        } else {
            self.standby.close_any_stream();
            cold_open(choice.clone(), sink_for, wanted.clone())?
        };

        let started = wait_first_frame(&live.shared, &live.dead, &wanted, FIRST_FRAME_TIMEOUT)
            .and_then(|()| {
                let mut state = live.state();
                // Checked under the lock the error callback also takes: a fault
                // is either returned here or reported to `on_fault`, never lost.
                if live.is_dead() {
                    return Err(state.fault.clone().unwrap_or(MicError::Disconnected));
                }
                if let CaptureTarget::Active { on_fault: slot, .. } = &mut state.target {
                    *slot = Some(on_fault);
                }
                Ok(())
            });
        if let Err(err) = started {
            live.close_and_drop();
            return Err(err);
        }
        Ok(Box::new(MacMicStream {
            live: Some(live),
            standby: self.standby.clone(),
            open_epoch,
        }))
    }
}

impl Default for MacMicrophone {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MacMicrophone {
    fn drop(&mut self) {
        self.disarm_standby();
    }
}

struct MacMicStream {
    live: Option<LiveStream>,
    standby: Arc<StandbyManager>,
    open_epoch: u64,
}

fn end_sink(sink: Option<Box<dyn PcmSink>>, normal: bool) {
    if let Some(sink) = sink {
        if normal {
            sink.finish();
        } else {
            sink.abort();
        }
    }
}

impl MacMicStream {
    fn finish_stream(mut self, normal: bool) {
        let Some(live) = self.live.take() else {
            return;
        };

        // On normal stop (never abort), wait briefly so the final spoken
        // syllable finishes arriving from the audio buffer before detaching.
        if normal {
            let deadline = Instant::now() + STOP_TAIL_GRACE;
            while !live.is_dead() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                thread::sleep(remaining.min(STOP_TAIL_SLICE));
            }
        }

        if !live.is_dead()
            && let Some(warm_mode) = self.standby.retained_mode(
                normal,
                self.open_epoch,
                &live.device_id,
                live.on_demand_only,
            )
        {
            let sink = live.state().park(warm_mode, normal);
            match self
                .standby
                .store_stream_if(live, self.open_epoch, warm_mode)
            {
                StoreStreamOutcome::Stored {
                    generation,
                    replaced,
                } => {
                    if let Some(old) = replaced {
                        old.close_and_drop();
                    }
                    if warm_mode == MicWarmMode::WarmAfterUse {
                        self.expire_later(generation);
                    }
                }
                StoreStreamOutcome::Rejected(rejected) => rejected.close_and_drop(),
            }
            end_sink(sink, normal);
            return;
        }

        // A cancelled take stops listening at once, and only stays prepared.
        if !normal && !live.is_dead() && !live.on_demand_only {
            let sink = live.state().park(MicWarmMode::WarmAfterUse, false);
            self.standby.keep_prepared(live, self.open_epoch);
            end_sink(sink, false);
            return;
        }

        // Full teardown (no standby, disarmed meanwhile, or dead stream).
        let sink = {
            let mut state = live.state();
            let mut sink = state.target.close_and_take_sink();
            if normal && let Some(sink) = sink.as_mut() {
                state.converter.finish(|pcm16| sink.push(pcm16));
            }
            sink
        };
        drop(live.stream);
        end_sink(sink, normal);
    }

    /// Stop listening after 20 s, unless a take reused the stream.
    fn expire_later(&self, generation: u64) {
        let standby = self.standby.clone();
        let epoch = self.open_epoch;
        let spawned = thread::Builder::new()
            .name("sambler-mic-warm-ttl".into())
            .spawn(move || {
                thread::sleep(WARM_AFTER_USE_TTL);
                if let Some(expired) = standby.expire_generation(generation) {
                    standby.keep_prepared(expired, epoch);
                }
            });
        if spawned.is_err()
            && let Some(expired) = self.standby.expire_generation(generation)
        {
            expired.close_and_drop();
        }
    }
}

impl MicStream for MacMicStream {
    fn stop(self: Box<Self>) {
        (*self).finish_stream(true);
    }

    fn abort(self: Box<Self>) {
        (*self).finish_stream(false);
    }
}

impl Drop for MacMicStream {
    fn drop(&mut self) {
        if let Some(live) = self.live.take() {
            live.close_and_drop();
        }
    }
}

impl Microphone for MacMicrophone {
    fn inputs(&self) -> Result<Vec<MicInfo>, MicError> {
        let host = cpal::default_host();
        let default_id = host.default_input_device().as_ref().map(device_id_str);
        let entries = host
            .input_devices()
            .map_err(|err| map_cpal_error(&err))?
            .map(|device| (device_id_str(&device), device_name(&device)))
            .collect();
        let list = list_inputs(entries, default_id.as_deref());
        if list.is_empty() {
            return Err(MicError::NoInput);
        }
        Ok(list)
    }

    fn open(
        &self,
        choice: &MicChoice,
        sink_for: SinkFactory,
        on_fault: FaultCallback,
    ) -> Result<Box<dyn MicStream>, MicError> {
        self.open_cancellable(choice, sink_for, on_fault, Arc::new(AtomicBool::new(true)))
    }
}

/// Open a new stream on a thread of its own, bounded by [`OPEN_TIMEOUT`]. A
/// device that opens too late is closed, not leaked.
fn cold_open(
    choice: MicChoice,
    sink_for: SinkFactory,
    wanted: Arc<AtomicBool>,
) -> Result<LiveStream, MicError> {
    let abandoned = Arc::new(AtomicBool::new(false));
    let worker_abandoned = abandoned.clone();
    let (tx, rx) = mpsc::sync_channel::<Result<LiveStream, MicError>>(1);

    thread::Builder::new()
        .name("sambler-cpal-open".into())
        .spawn(
            move || match open_active_stream(&choice, sink_for, &worker_abandoned) {
                Ok(live) => {
                    if worker_abandoned.load(Ordering::Acquire) {
                        live.close_and_drop();
                    } else if let Err(mpsc::SendError(Ok(late))) = tx.send(Ok(live)) {
                        late.close_and_drop();
                    }
                }
                Err(err) => {
                    let _ = tx.send(Err(err));
                }
            },
        )
        .map_err(|_| MicError::Other)?;

    let deadline = Instant::now() + OPEN_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !wanted.load(Ordering::Acquire) || remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining.min(OPEN_CANCEL_SLICE)) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(MicError::Other),
        }
    }
    abandoned.store(true, Ordering::Release);
    // If the open finished right at the boundary, drain and close it.
    if let Ok(Ok(late)) = rx.try_recv() {
        late.close_and_drop();
    }
    Err(MicError::OpenTimeout)
}

fn open_active_stream(
    choice: &MicChoice,
    sink_for: SinkFactory,
    cancelled: &AtomicBool,
) -> Result<LiveStream, MicError> {
    let input = resolve_device(choice)?;
    if cancelled.load(Ordering::Acquire) {
        return Err(MicError::OpenTimeout);
    }
    let active = |rate| CaptureTarget::Active {
        sink: sink_for(rate),
        on_fault: None,
    };
    let live = open_stream(input, active, true)?;
    if cancelled.load(Ordering::Acquire) {
        live.close_and_drop();
        return Err(MicError::OpenTimeout);
    }
    Ok(live)
}

/// Close the target of a stream that could not start.
fn abandon(shared: &Mutex<CallbackState>) {
    let sink = shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .target
        .close_and_take_sink();
    end_sink(sink, false);
}

/// Without `start`, the stream is only prepared: see [`LiveStream::wake`].
fn open_stream(
    input: ResolvedInput,
    target_for: impl FnOnce(PcmRate) -> CaptureTarget,
    start: bool,
) -> Result<LiveStream, MicError> {
    let config = negotiate_input_config(&input.device)?;
    let on_demand_only = input.is_on_demand_only();
    let output_rate = select_output_rate(config.sample_rate);
    let shared = Arc::new(Mutex::new(CallbackState::new(
        config.channels,
        config.sample_rate,
        output_rate,
        target_for(output_rate),
    )));
    let dead = Arc::new(AtomicBool::new(false));

    let err_shared = shared.clone();
    let err_dead = dead.clone();
    let err_cb = move |err: CpalError| {
        if matches!(
            err.kind(),
            ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied | ErrorKind::Xrun
        ) {
            return;
        }
        err_dead.store(true, Ordering::Release);
        let mapped = map_cpal_error(&err);
        let fault = {
            let mut state = err_shared.lock().unwrap_or_else(|e| e.into_inner());
            state.fault.get_or_insert_with(|| mapped.clone());
            if let CaptureTarget::Active { on_fault, .. } = &mut state.target {
                on_fault.take()
            } else {
                state.target = CaptureTarget::Closed;
                None
            }
        };
        if let Some(cb) = fault {
            cb(mapped);
        }
    };

    let data_shared = shared.clone();
    // Core Audio converts any hardware format to interleaved f32.
    let built = input.device.build_input_stream(
        config,
        move |data: &[f32], _| {
            if let Ok(mut state) = data_shared.lock() {
                state.handle_samples(data);
            }
        },
        err_cb,
        Some(OPEN_TIMEOUT),
    );
    let stream = match built {
        Ok(stream) => stream,
        Err(err) => {
            abandon(&shared);
            return Err(map_open_error(&err, config));
        }
    };
    if start && let Err(err) = stream.play() {
        drop(stream);
        abandon(&shared);
        return Err(map_open_error(&err, config));
    }

    Ok(LiveStream {
        device_id: input.id,
        on_demand_only,
        output_rate,
        shared,
        dead,
        prepared: !start,
        stream,
    })
}

fn device_name(device: &Device) -> String {
    device
        .description()
        .map(|d| d.name().to_owned())
        .unwrap_or_default()
}

/// `coreaudio:<persistent device UID>`.
fn device_id_str(device: &Device) -> String {
    device
        .id()
        .map(|id| id.to_string())
        .unwrap_or_else(|_| device_name(device))
}

/// Private aggregate devices macOS creates for running applications.
fn is_hidden_device(id: &str, name: &str) -> bool {
    id.is_empty()
        || name.is_empty()
        || name.starts_with("CADefaultDeviceAggregate")
        || id.contains("CADefaultDeviceAggregate")
}

fn list_inputs(entries: Vec<(String, String)>, default_id: Option<&str>) -> Vec<MicInfo> {
    let mut seen_ids = HashSet::new();
    let mut names: HashMap<String, usize> = HashMap::new();
    let mut list: Vec<MicInfo> = entries
        .into_iter()
        .filter(|(id, name)| !is_hidden_device(id, name) && seen_ids.insert(id.clone()))
        .map(|(id, name)| {
            let count = names.entry(name.clone()).or_insert(0);
            *count += 1;
            MicInfo {
                is_default: default_id == Some(id.as_str()),
                id,
                name: if *count > 1 {
                    format!("{name} ({count})")
                } else {
                    name
                },
            }
        })
        .collect();
    list.sort_by_key(|info| !info.is_default);
    list
}

struct ResolvedInput {
    device: Device,
    id: String,
}

impl ResolvedInput {
    fn new(device: Device) -> Self {
        let id = device_id_str(&device);
        Self { device, id }
    }

    fn is_on_demand_only(&self) -> bool {
        let transport = self
            .device
            .id()
            .ok()
            .and_then(|id| transport::of_uid(id.id()));
        is_on_demand_only(transport, &device_name(&self.device))
    }
}

fn resolve_device(choice: &MicChoice) -> Result<ResolvedInput, MicError> {
    let host = cpal::default_host();
    match choice {
        MicChoice::SystemDefault => host
            .default_input_device()
            .map(ResolvedInput::new)
            .ok_or(MicError::NoInput),
        MicChoice::Named { id: wanted, .. } => host
            .input_devices()
            .map_err(|err| map_cpal_error(&err))?
            .map(ResolvedInput::new)
            .find(|input| input.id == *wanted)
            .ok_or(MicError::NotFound),
    }
}

/// Channels and rate to capture with, from the current format of the device
/// (`default`) and the `(channels, min rate, max rate)` ranges it supports. The
/// current rate wins, whatever it is: another one would change the hardware.
fn pick_config(default: Option<(u16, u32)>, ranges: &[(u16, u32, u32)]) -> Option<(u16, u32)> {
    let usable = |&&(channels, min, max): &&(u16, u32, u32)| channels > 0 && max > 0 && min <= max;
    if let Some((channels, rate)) = default.filter(|&(_, rate)| rate > 0) {
        // The default format only describes the first stream of the device.
        return ranges
            .iter()
            .filter(usable)
            .find(|&&(_, min, max)| (min..=max).contains(&rate))
            .map(|&(channels, ..)| (channels, rate))
            .or((channels > 0).then_some((channels, rate)));
    }
    [48_000, 44_100, 16_000]
        .into_iter()
        .find_map(|rate| {
            ranges
                .iter()
                .filter(usable)
                .find(|&&(_, min, max)| (min..=max).contains(&rate))
                .map(|&(channels, ..)| (channels, rate))
        })
        .or_else(|| {
            ranges
                .iter()
                .find(usable)
                .map(|&(channels, _, max)| (channels, max))
        })
}

fn negotiate_input_config(device: &Device) -> Result<StreamConfig, MicError> {
    let default = device
        .default_input_config()
        .ok()
        .map(|cfg: SupportedStreamConfig| (cfg.channels(), cfg.sample_rate()));
    let ranges: Vec<_> = device
        .supported_input_configs()
        .map(|ranges| {
            ranges
                .map(|r| (r.channels(), r.min_sample_rate(), r.max_sample_rate()))
                .collect()
        })
        .unwrap_or_default();
    let (channels, sample_rate) = pick_config(default, &ranges).ok_or(MicError::NoInput)?;
    Ok(StreamConfig {
        channels,
        sample_rate,
        buffer_size: BufferSize::Default,
    })
}

fn select_output_rate(input_rate: u32) -> PcmRate {
    if input_rate == 48_000 {
        PcmRate::Hz48000
    } else {
        PcmRate::Hz16000
    }
}

fn map_cpal_error(err: &CpalError) -> MicError {
    match err.kind() {
        ErrorKind::PermissionDenied => MicError::AccessDenied,
        ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated => MicError::Disconnected,
        ErrorKind::HostUnavailable => MicError::NoInput,
        _ => MicError::Other,
    }
}

fn map_open_error(err: &CpalError, config: StreamConfig) -> MicError {
    match err.kind() {
        ErrorKind::UnsupportedConfig | ErrorKind::UnsupportedOperation => {
            MicError::UnsupportedFormat {
                format: format!("{} Hz, {} ch, f32", config.sample_rate, config.channels),
            }
        }
        _ => map_cpal_error(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records what reaches the sink and how it ends.
    #[derive(Clone, Default)]
    struct Recorded(Arc<Mutex<(Vec<i16>, Option<&'static str>)>>);

    impl Recorded {
        fn samples(&self) -> Vec<i16> {
            self.0.lock().unwrap().0.clone()
        }
    }

    impl PcmSink for Recorded {
        fn push(&mut self, samples: &[i16]) {
            self.0.lock().unwrap().0.extend_from_slice(samples);
        }
        fn finish(self: Box<Self>) {
            self.0.lock().unwrap().1 = Some("finish");
        }
        fn abort(self: Box<Self>) {
            self.0.lock().unwrap().1 = Some("abort");
        }
    }

    fn state(target: CaptureTarget) -> CallbackState {
        CallbackState::new(1, 16_000, PcmRate::Hz16000, target)
    }

    fn pre_roll() -> CaptureTarget {
        CaptureTarget::PreRoll(RingBuffer::new(PcmRate::Hz16000))
    }

    #[test]
    fn permission_status_maps_and_never_prompts() {
        use MicrophonePermission::{Authorized, Denied, NotDetermined};
        for (status, expected) in [
            (0, NotDetermined),
            (1, Denied),
            (2, Denied),
            (3, Authorized),
            (99, Denied),
        ] {
            assert_eq!(tcc::permission_from_status(status), expected);
        }
        // The real query must at least be well formed.
        let _ = microphone_permission();
    }

    #[test]
    fn some_devices_are_never_held_in_standby() {
        for code in [b"blue", b"blea", b"ccwd", b"ccwl", b"ccap", b"grup"] {
            let transport = u32::from_be_bytes(*code);
            assert!(is_on_demand_only(Some(transport), "Micro"), "{code:?}");
        }
        // A wired headset or the built-in microphone, whatever their name.
        for code in [b"usb ", b"bltn", b"virt"] {
            let transport = u32::from_be_bytes(*code);
            assert!(!is_on_demand_only(Some(transport), "USB Headset"));
        }
        assert!(is_on_demand_only(None, "AirPods Pro d’Élodie"));
        assert!(is_on_demand_only(None, "Jabra Hands-Free"));
        assert!(is_on_demand_only(None, "Micro de l’iPhone de Léa"));
        assert!(!is_on_demand_only(None, "MacBook Pro Microphone"));
        assert_eq!(transport::of_uid("sambler-no-such-device"), None);
    }

    #[test]
    fn ring_buffer_wraps_keeps_the_latest_and_zeroizes_on_drain() {
        let mut ring = RingBuffer {
            buf: vec![0; 5],
            head: 0,
            len: 0,
        };
        for (limit, expected) in [(5, vec![3, 4, 5, 6, 7]), (2, vec![6, 7]), (0, vec![])] {
            ring.push(&[1, 2, 3]);
            ring.push(&[4, 5, 6, 7]);
            let sink = Recorded::default();
            ring.drain_recent_into(limit, &mut sink.clone());
            assert_eq!(sink.samples(), expected);
            assert_eq!((ring.len, ring.buf.len()), (0, 5));
            assert!(ring.buf.iter().all(|&s| s == 0));
        }
        assert_eq!(RingBuffer::new(PcmRate::Hz16000).buf.len(), 4_800);
    }

    #[test]
    fn capture_keeps_the_current_rate_of_the_hardware() {
        let builtin = [
            (1, 44_100, 44_100),
            (1, 48_000, 48_000),
            (1, 96_000, 96_000),
        ];
        assert_eq!(pick_config(Some((1, 44_100)), &builtin), Some((1, 44_100)));
        assert_eq!(pick_config(Some((1, 96_000)), &builtin), Some((1, 96_000)));
        // AirPods, then an interface whose first stream has fewer channels.
        assert_eq!(
            pick_config(Some((1, 24_000)), &[(1, 24_000, 24_000)]),
            Some((1, 24_000))
        );
        assert_eq!(
            pick_config(Some((2, 48_000)), &[(8, 44_100, 192_000)]),
            Some((8, 48_000))
        );
        assert_eq!(pick_config(Some((2, 48_000)), &[]), Some((2, 48_000)));
        // Unknown current rate.
        assert_eq!(pick_config(None, &builtin), Some((1, 48_000)));
        assert_eq!(pick_config(None, &[(1, 8_000, 8_000)]), Some((1, 8_000)));
        assert_eq!(pick_config(None, &[(0, 48_000, 48_000)]), None);
        assert_eq!(select_output_rate(48_000), PcmRate::Hz48000);
        assert_eq!(select_output_rate(24_000), PcmRate::Hz16000);
    }

    #[test]
    fn input_list_hides_private_devices_and_puts_the_default_first() {
        let entry = |id: &str, name: &str| (id.to_owned(), name.to_owned());
        let list = list_inputs(
            vec![
                entry("coreaudio:a", "USB Mic"),
                entry(
                    "coreaudio:CADefaultDeviceAggregate-1-0",
                    "CADefaultDeviceAggregate-1-0",
                ),
                entry("coreaudio:b", "USB Mic"),
                entry("coreaudio:c", ""),
                entry("coreaudio:d", "MacBook Pro Microphone"),
                entry("coreaudio:a", "USB Mic"),
            ],
            Some("coreaudio:d"),
        );
        let shown: Vec<_> = list
            .iter()
            .map(|m| (m.id.as_str(), m.name.as_str(), m.is_default))
            .collect();
        assert_eq!(
            shown,
            [
                ("coreaudio:d", "MacBook Pro Microphone", true),
                ("coreaudio:a", "USB Mic", false),
                ("coreaudio:b", "USB Mic (2)", false),
            ]
        );
    }

    #[test]
    fn open_waits_for_real_audio() {
        let mut waiting = state(CaptureTarget::WarmDiscard);
        waiting.attach(Box::new(Recorded::default()));
        let shared = Mutex::new(waiting);
        let (dead, wanted) = (AtomicBool::new(false), AtomicBool::new(true));
        let wait = |timeout| wait_first_frame(&shared, &dead, &wanted, timeout);

        // A running but silent device, then an empty callback.
        assert_eq!(wait(Duration::from_millis(30)), Err(MicError::OpenTimeout));
        shared.lock().unwrap().handle_samples(&[]);
        assert_eq!(wait(Duration::ZERO), Err(MicError::OpenTimeout));

        // Audio arrives during the wait.
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(30));
                shared.lock().unwrap().handle_samples(&[0.1; 160]);
            });
            assert_eq!(wait(Duration::from_secs(10)), Ok(()));
        });
        // Already heard: no wait at all.
        assert_eq!(wait(Duration::ZERO), Ok(()));
    }

    #[test]
    fn waiting_for_audio_ends_on_cancel_and_device_fault() {
        let mut waiting = state(CaptureTarget::WarmDiscard);
        waiting.attach(Box::new(Recorded::default()));
        waiting.fault = Some(MicError::AccessDenied);
        let shared = Mutex::new(waiting);
        let started = Instant::now();
        let wait = |dead, wanted| {
            wait_first_frame(
                &shared,
                &AtomicBool::new(dead),
                &AtomicBool::new(wanted),
                Duration::from_secs(60),
            )
        };
        assert_eq!(wait(false, false), Err(MicError::OpenTimeout));
        assert_eq!(wait(true, true), Err(MicError::AccessDenied));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn pre_roll_counts_as_audio_and_survives_a_cancelled_take() {
        let mut stream = state(pre_roll());
        // Longer than the converter delay, so that audio reaches the ring.
        stream.handle_samples(&[0.5; 1_600]);
        let sink = Recorded::default();
        stream.attach(Box::new(sink.clone()));
        assert!(stream.heard, "the pre-roll is real audio");
        assert!(sink.samples().iter().any(|&s| s > 10_000));

        // Escape: the sink is aborted, the ring starts again from nothing.
        let returned = stream.park(MicWarmMode::PreRoll, false).expect("sink");
        returned.abort();
        assert_eq!(sink.0.lock().unwrap().1, Some("abort"));
        let CaptureTarget::PreRoll(ring) = &stream.target else {
            panic!("back to pre-roll");
        };
        assert_eq!(ring.len, 0);

        // The next take hears nothing of the cancelled one.
        stream.handle_samples(&[-0.5; 1_600]);
        let next = Recorded::default();
        stream.attach(Box::new(next.clone()));
        let heard = next.samples();
        assert!(!heard.is_empty() && heard.iter().all(|&s| s < 10_000));

        // Empty ring: the stream just started, so audio must still be awaited.
        stream.park(MicWarmMode::PreRoll, true);
        stream.attach(Box::new(Recorded::default()));
        assert!(!stream.heard);
    }

    #[test]
    fn a_finished_take_only_returns_to_an_allowed_standby() {
        let standby = StandbyManager::default();
        let configure = |mode, allowed| {
            standby.state().config = StandbyConfig {
                mode,
                choice: MicChoice::SystemDefault,
                allowed,
            };
        };
        let epoch = standby.disarm_epoch();
        let kept =
            |normal, on_demand_only| standby.retained_mode(normal, epoch, "mic", on_demand_only);
        configure(MicWarmMode::PreRoll, true);
        for normal in [true, false] {
            assert_eq!(kept(normal, false), Some(MicWarmMode::PreRoll));
            // AirPods go back to their music profile.
            assert_eq!(kept(normal, true), None);
        }
        configure(MicWarmMode::WarmAfterUse, true);
        assert_eq!(kept(true, false), Some(MicWarmMode::WarmAfterUse));
        assert_eq!(kept(false, false), None);
        assert_eq!(kept(true, true), None);
        configure(MicWarmMode::PreRoll, false);
        assert_eq!(kept(false, false), None);
        // Disarmed meanwhile (lock, password field): never re-armed.
        configure(MicWarmMode::PreRoll, true);
        standby.disarm_epoch.fetch_add(1, Ordering::AcqRel);
        assert_eq!(kept(false, false), None);
    }
}
