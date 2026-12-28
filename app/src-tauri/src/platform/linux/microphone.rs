//! Linux CPAL microphone backend (PipeWire / PulseAudio / ALSA) with
//! 220 ms zeroized RAM pre-roll and 20 s warm standby.

use crate::{
    model::MicChoice,
    platform::pcm::Converter,
    ports::{
        FaultCallback, MicError, MicInfo, MicStream, Microphone, PcmRate, PcmSink, SinkFactory,
    },
    settings::MicWarmMode,
};
use cpal::{
    BufferSize, Device, Error as CpalError, ErrorKind, SampleFormat, Stream, StreamConfig,
    SupportedStreamConfig, SupportedStreamConfigRange,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    collections::{HashMap, HashSet},
    fmt,
    io::Read,
    process::{Command, Stdio},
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
/// How often a waiting open looks at cancellation and device faults.
const OPEN_CANCEL_SLICE: Duration = Duration::from_millis(10);
const WARM_AFTER_USE_TTL: Duration = Duration::from_secs(20);
const PRE_ROLL_MS: usize = 220;
/// Bound on asking the sound server for its default source.
const DEFAULT_SOURCE_TIMEOUT: Duration = Duration::from_millis(250);
/// Age up to which that answer is used again.
const DEFAULT_SOURCE_TTL: Duration = Duration::from_secs(10);
/// Audio is delivered some time after it was spoken: what is still on its way
/// when the shortcut is released belongs to the take.
const STOP_TAIL_GRACE: Duration = Duration::from_millis(250);
const STOP_TAIL_SLICE: Duration = Duration::from_millis(15);

type ConfigScore = (u8, u8, u16, u8);

/// Zeroized circular ring buffer of mono PCM16 samples used by `MicWarmMode::PreRoll`.
struct RingBuffer {
    buf: Vec<i16>,
    head: usize,
    len: usize,
}

impl RingBuffer {
    fn new(rate: PcmRate) -> Self {
        let capacity = (rate.hz() as usize * PRE_ROLL_MS / 1000).max(1);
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
        let slice = if samples.len() >= cap {
            self.head = 0;
            self.len = 0;
            &samples[samples.len() - cap..]
        } else {
            samples
        };
        let mut remaining = slice;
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

    fn drain_into(&mut self, sink: &mut dyn PcmSink) {
        if self.len == 0 {
            return;
        }
        let cap = self.buf.len();
        let first_len = self.len.min(cap - self.head);
        sink.push(&self.buf[self.head..self.head + first_len]);
        let second_len = self.len - first_len;
        if second_len > 0 {
            sink.push(&self.buf[..second_len]);
        }
        self.clear_and_zeroize();
    }

    fn clear_and_zeroize(&mut self) {
        // As a slice: `Vec::zeroize` also empties the vector, and the ring would
        // have no room left for what comes next.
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
    fn close_and_take_sink(&mut self) -> Option<Box<dyn PcmSink>> {
        let prev = std::mem::replace(self, Self::Closed);
        match prev {
            Self::Active { sink, on_fault } => {
                drop(on_fault);
                Some(sink)
            }
            Self::PreRoll(mut ring) => {
                ring.clear_and_zeroize();
                None
            }
            Self::WarmDiscard | Self::Closed => None,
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

    fn handle_samples<T: crate::platform::pcm::Sample>(&mut self, data: &[T]) {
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
            ring.drain_into(sink.as_mut());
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
    device_name: String,
    output_rate: PcmRate,
    shared: Arc<Mutex<CallbackState>>,
    dead: Arc<AtomicBool>,
    // Held last so stopping closes the stream cleanly after state teardown.
    stream: Stream,
}

impl LiveStream {
    fn close_and_drop(self) {
        {
            let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sink) = state.target.close_and_take_sink() {
                drop(state);
                drop(self.stream);
                sink.abort();
                return;
            }
        }
        drop(self.stream);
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
    fn disarm_epoch(&self) -> u64 {
        self.disarm_epoch.load(Ordering::Acquire)
    }

    fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn take_matching_stream(&self, device_id: &str) -> Option<LiveStream> {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let matches = state.slot.as_ref().is_some_and(|s| {
            s.stream.device_id == device_id && !s.stream.dead.load(Ordering::Acquire)
        });
        if matches {
            state.slot.take().map(|s| s.stream)
        } else {
            None
        }
    }

    /// Whether nothing disarmed standby since `epoch`, and pre-roll is wanted.
    fn preroll_allowed(&self, epoch: u64) -> bool {
        let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.preroll_allowed_in(&state, epoch)
    }

    fn preroll_allowed_in(&self, state: &StandbyState, epoch: u64) -> bool {
        state.config.allowed
            && state.config.mode == MicWarmMode::PreRoll
            && self.disarm_epoch() == epoch
    }

    fn holds_generation(&self, generation: u64) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slot
            .as_ref()
            .is_some_and(|slot| slot.generation == generation)
    }

    fn take_any_stream(&self) -> Option<LiveStream> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slot
            .take()
            .map(|s| s.stream)
    }

    fn store_stream_if(
        &self,
        stream: LiveStream,
        expected_epoch: u64,
        expected_mode: MicWarmMode,
    ) -> StoreStreamOutcome {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let matches_choice = match &state.config.choice {
            MicChoice::SystemDefault => true,
            MicChoice::Named { id, .. } => id == &stream.device_id,
        };
        if !state.config.allowed
            || self.disarm_epoch() != expected_epoch
            || state.config.mode != expected_mode
            || !matches_choice
            || stream.dead.load(Ordering::Acquire)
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
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if state
            .slot
            .as_ref()
            .is_some_and(|s| s.generation == expected_gen)
        {
            state.slot.take().map(|s| s.stream)
        } else {
            None
        }
    }

    /// How to keep the stream of a take that just ended, if at all. A cancelled
    /// take (`normal == false`) only returns to pre-roll, which was already on.
    fn retained_mode(&self, normal: bool, open_epoch: u64, device_id: &str) -> Option<MicWarmMode> {
        if self.disarm_epoch() != open_epoch {
            return None;
        }
        let state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !state.config.allowed {
            return None;
        }
        let matches_choice = match &state.config.choice {
            MicChoice::SystemDefault => true,
            MicChoice::Named { id, .. } => id == device_id,
        };
        if !matches_choice {
            return None;
        }
        match state.config.mode {
            MicWarmMode::PreRoll => Some(MicWarmMode::PreRoll),
            MicWarmMode::WarmAfterUse if normal => Some(MicWarmMode::WarmAfterUse),
            MicWarmMode::WarmAfterUse | MicWarmMode::OnDemand => None,
        }
    }
}

pub struct LinuxMicrophone {
    standby: Arc<StandbyManager>,
}

impl fmt::Debug for LinuxMicrophone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinuxMicrophone").finish_non_exhaustive()
    }
}

impl LinuxMicrophone {
    pub fn new() -> Self {
        Self {
            standby: Arc::new(StandbyManager::default()),
        }
    }

    pub fn configure_standby(&self, mode: MicWarmMode, choice: MicChoice, allowed: bool) {
        let (old_stream, epoch) = {
            let mut state = self.standby.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.config = StandbyConfig {
                mode,
                choice: choice.clone(),
                allowed,
            };
            let old = if !allowed || mode == MicWarmMode::OnDemand {
                self.standby.disarm_epoch.fetch_add(1, Ordering::AcqRel);
                state.slot.take().map(|s| s.stream)
            } else if mode == MicWarmMode::WarmAfterUse {
                // Keep a stream only if it still targets the selected device and
                // is already warm. A pre-roll stream has no expiry to close it.
                state
                    .slot
                    .take_if(|s| {
                        let warm = matches!(
                            s.stream
                                .shared
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .target,
                            CaptureTarget::WarmDiscard
                        );
                        let selected = match &choice {
                            MicChoice::SystemDefault => true,
                            MicChoice::Named { id, .. } => s.stream.device_id == *id,
                        };
                        !warm || !selected || s.stream.dead.load(Ordering::Acquire)
                    })
                    .map(|s| s.stream)
            } else {
                // MicWarmMode::PreRoll with allowed == true.
                None
            };
            // Read under the same lock as the configuration: whatever disarms
            // standby from here on (lock, password field) wins over this call.
            (old, self.standby.disarm_epoch())
        };

        if let Some(old) = old_stream {
            old.close_and_drop();
        }

        if !allowed || mode != MicWarmMode::PreRoll {
            return;
        }

        let target_id = match resolve_device(&choice) {
            // An open microphone keeps a Bluetooth headset in its call profile,
            // which ruins what the user listens to.
            Ok((device, id)) if !is_bluetooth_input(&id, &device_name(&device), true) => id,
            Ok(_) | Err(_) => {
                if let Some(old) = self.standby.take_any_stream() {
                    old.close_and_drop();
                }
                return;
            }
        };

        // If an already-open standby stream matches this device, switch it to PreRoll.
        {
            let mut state = self.standby.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !self.standby.preroll_allowed_in(&state, epoch) {
                return;
            }
            if let Some(slot) = state.slot.as_mut()
                && slot.stream.device_id == target_id
                && !slot.stream.dead.load(Ordering::Acquire)
            {
                let mut cb = slot.stream.shared.lock().unwrap_or_else(|e| e.into_inner());
                if !matches!(cb.target, CaptureTarget::PreRoll(_)) {
                    cb.reset_converter();
                    cb.target = CaptureTarget::PreRoll(RingBuffer::new(cb.output_rate));
                    drop(cb);
                    // The expiry of the warm stream no longer applies.
                    slot.generation = self.standby.next_generation();
                    watch_preroll_source(&self.standby, slot.generation, &target_id);
                }
                return;
            }
        }

        if let Some(old) = self.standby.take_any_stream() {
            old.close_and_drop();
        }

        if !self.standby.preroll_allowed(epoch) {
            return;
        }
        if let Ok(live) = open_buffered_stream(&choice, &AtomicBool::new(false)) {
            match self
                .standby
                .store_stream_if(live, epoch, MicWarmMode::PreRoll)
            {
                StoreStreamOutcome::Stored {
                    generation,
                    replaced,
                } => {
                    if let Some(old) = replaced {
                        old.close_and_drop();
                    }
                    watch_preroll_source(&self.standby, generation, &target_id);
                }
                StoreStreamOutcome::Rejected(rejected) => rejected.close_and_drop(),
            }
        }
    }

    pub fn disarm_standby(&self) {
        let old = {
            let mut state = self.standby.inner.lock().unwrap_or_else(|e| e.into_inner());
            self.standby.disarm_epoch.fetch_add(1, Ordering::AcqRel);
            state.config.allowed = false;
            state.slot.take().map(|s| s.stream)
        };
        if let Some(stream) = old {
            stream.close_and_drop();
        }
    }
}

impl Default for LinuxMicrophone {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LinuxMicrophone {
    fn drop(&mut self) {
        self.disarm_standby();
    }
}

struct LinuxMicStream {
    live: Option<LiveStream>,
    standby: Arc<StandbyManager>,
    open_epoch: u64,
}

impl LinuxMicStream {
    fn finish_stream(mut self, normal: bool) {
        let Some(live) = self.live.take() else {
            return;
        };

        // On normal stop (never abort), wait briefly so the final spoken
        // syllable finishes arriving from the audio buffer before detaching.
        if normal && !live.dead.load(Ordering::Acquire) {
            let deadline = Instant::now() + STOP_TAIL_GRACE;
            while !live.dead.load(Ordering::Acquire) {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                thread::sleep(remaining.min(STOP_TAIL_SLICE));
            }
        }

        if !live.dead.load(Ordering::Acquire)
            && let Some(warm_mode) =
                self.standby
                    .retained_mode(normal, self.open_epoch, &live.device_id)
        {
            let sink = live
                .shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .park(warm_mode, normal);
            if let Some(sink) = sink {
                if normal {
                    sink.finish();
                } else {
                    sink.abort();
                }
            }
            // Only now, for it may take a moment: the text must not wait.
            if is_bluetooth_input(&live.device_id, &live.device_name, false) {
                live.close_and_drop();
                return;
            }

            let device_id = live.device_id.clone();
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
                        let standby = self.standby.clone();
                        let spawned = thread::Builder::new()
                            .name("sambler-mic-warm-ttl".into())
                            .spawn(move || {
                                thread::sleep(WARM_AFTER_USE_TTL);
                                if let Some(expired) = standby.expire_generation(generation) {
                                    expired.close_and_drop();
                                }
                            });
                        if spawned.is_err()
                            && let Some(expired) = self.standby.expire_generation(generation)
                        {
                            expired.close_and_drop();
                        }
                    } else {
                        watch_preroll_source(&self.standby, generation, &device_id);
                    }
                }
                StoreStreamOutcome::Rejected(rejected) => {
                    rejected.close_and_drop();
                }
            }
            return;
        }

        // Full teardown (no standby, disarmed meanwhile, or dead stream).
        let sink = {
            let mut state = live.shared.lock().unwrap_or_else(|e| e.into_inner());
            let mut sink = state.target.close_and_take_sink();
            if normal && let Some(sink) = sink.as_mut() {
                state.converter.finish(|pcm16| sink.push(pcm16));
            }
            sink
        };
        drop(live.stream);
        if let Some(sink) = sink {
            if normal {
                sink.finish();
            } else {
                sink.abort();
            }
        }
    }
}

impl MicStream for LinuxMicStream {
    fn stop(self: Box<Self>) {
        (*self).finish_stream(true);
    }

    fn abort(self: Box<Self>) {
        (*self).finish_stream(false);
    }
}

impl Drop for LinuxMicStream {
    fn drop(&mut self) {
        if let Some(live) = self.live.take() {
            live.close_and_drop();
        }
    }
}

impl Microphone for LinuxMicrophone {
    fn inputs(&self) -> Result<Vec<MicInfo>, MicError> {
        let host = cpal::default_host();
        let default_device = host.default_input_device();
        let default_id = default_device.as_ref().map(device_id_str);
        let default_name = default_device.as_ref().map(device_name);

        let devices = host.input_devices().map_err(map_cpal_error)?;
        let mut raw_entries = Vec::new();
        for device in devices {
            let id = device_id_str(&device);
            let name = device_name(&device);
            raw_entries.push((id, name));
        }

        let mut list =
            filter_and_order_inputs(raw_entries, default_id.as_deref(), default_name.as_deref());

        if list.is_empty()
            && let Some(default_dev) = default_device
        {
            let id = device_id_str(&default_dev);
            let name = device_name(&default_dev);
            let pcm = pcm_name_from_id(&id);
            if !name.is_empty() && !is_monitor_device(&name) && !is_alsa_noise_plugin(pcm) {
                list.push(MicInfo {
                    id,
                    name,
                    is_default: true,
                });
            }
        }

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

impl LinuxMicrophone {
    /// Like [`Microphone::open`], giving up within some 10 ms once `wanted`
    /// becomes `false`, even while a Bluetooth headset is still waking up.
    pub(crate) fn open_cancellable(
        &self,
        choice: &MicChoice,
        sink_for: SinkFactory,
        on_fault: FaultCallback,
        wanted: Arc<AtomicBool>,
    ) -> Result<Box<dyn MicStream>, MicError> {
        let open_epoch = self.standby.disarm_epoch();
        let (_, target_id) = resolve_device(choice)?;

        // Fast path (< 1 ms): attach directly to an active warm or pre-roll stream.
        let live = if let Some(live) = self.standby.take_matching_stream(&target_id) {
            let sink = sink_for(live.output_rate);
            live.shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .attach(sink);
            live
        } else {
            if let Some(other) = self.standby.take_any_stream() {
                other.close_and_drop();
            }
            cold_open(choice.clone(), sink_for, wanted.clone())?
        };

        let started = wait_first_frame(&live.shared, &live.dead, &wanted, FIRST_FRAME_TIMEOUT)
            .and_then(|()| {
                let mut state = live.shared.lock().unwrap_or_else(|e| e.into_inner());
                // Checked under the lock the error callback also takes: a fault
                // is either returned here or reported to `on_fault`, never lost.
                if live.dead.load(Ordering::Acquire) {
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
        Ok(Box::new(LinuxMicStream {
            live: Some(live),
            standby: self.standby.clone(),
            open_epoch,
        }))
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
    let live = open_buffered_stream(choice, cancelled)?;
    if cancelled.load(Ordering::Acquire) {
        live.close_and_drop();
        return Err(MicError::OpenTimeout);
    }
    let sink = sink_for(live.output_rate);
    live.shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .attach(sink);
    Ok(live)
}

/// Open a stream that fills its pre-roll ring until a take is attached. The sink
/// of a take depends on the format, which is only certain once it works.
fn open_buffered_stream(
    choice: &MicChoice,
    cancelled: &AtomicBool,
) -> Result<LiveStream, MicError> {
    let check = || {
        if cancelled.load(Ordering::Acquire) {
            Err(MicError::OpenTimeout)
        } else {
            Ok(())
        }
    };
    check()?;
    let (device, device_id) = resolve_device(choice)?;
    let (config, sample_format) = negotiate_input_config(&device)?;
    check()?;
    let opened = build_and_start_stream(&device, &device_id, config, sample_format);
    if !matches!(opened, Err(MicError::UnsupportedFormat { .. })) {
        return opened;
    }
    // Some ALSA drivers advertise formats that they then refuse.
    let Some((config, sample_format)) = device
        .default_input_config()
        .ok()
        .map(|default| (default.config(), default.sample_format()))
        .filter(|default| *default != (config, sample_format))
    else {
        return opened;
    };
    check()?;
    build_and_start_stream(&device, &device_id, config, sample_format)
}

fn build_and_start_stream(
    device: &Device,
    device_id: &str,
    config: StreamConfig,
    sample_format: SampleFormat,
) -> Result<LiveStream, MicError> {
    let output_rate = select_output_rate(config.sample_rate);
    let target = CaptureTarget::PreRoll(RingBuffer::new(output_rate));
    let shared = Arc::new(Mutex::new(CallbackState::new(
        config.channels,
        config.sample_rate,
        output_rate,
        target,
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
        let mapped = map_cpal_error(err);
        let fault = {
            let mut state = err_shared.lock().unwrap_or_else(|e| e.into_inner());
            state.fault.get_or_insert_with(|| mapped.clone());
            match &mut state.target {
                CaptureTarget::Active { on_fault, .. } => on_fault.take(),
                CaptureTarget::PreRoll(ring) => {
                    ring.clear_and_zeroize();
                    state.target = CaptureTarget::Closed;
                    None
                }
                CaptureTarget::WarmDiscard | CaptureTarget::Closed => {
                    state.target = CaptureTarget::Closed;
                    None
                }
            }
        };
        if let Some(cb) = fault {
            cb(mapped);
        }
    };

    let data_shared = shared.clone();
    let timeout = Some(OPEN_TIMEOUT);
    let built = match sample_format {
        SampleFormat::F32 => device.build_input_stream(
            config,
            move |data: &[f32], _| {
                if let Ok(mut state) = data_shared.lock() {
                    state.handle_samples(data);
                }
            },
            err_cb,
            timeout,
        ),
        SampleFormat::I16 => device.build_input_stream(
            config,
            move |data: &[i16], _| {
                if let Ok(mut state) = data_shared.lock() {
                    state.handle_samples(data);
                }
            },
            err_cb,
            timeout,
        ),
        SampleFormat::I32 => device.build_input_stream(
            config,
            move |data: &[i32], _| {
                if let Ok(mut state) = data_shared.lock() {
                    state.handle_samples(data);
                }
            },
            err_cb,
            timeout,
        ),
        SampleFormat::U16 => device.build_input_stream(
            config,
            move |data: &[u16], _| {
                if let Ok(mut state) = data_shared.lock() {
                    state.handle_samples(data);
                }
            },
            err_cb,
            timeout,
        ),
        other => {
            return Err(MicError::UnsupportedFormat {
                format: format!("{} Hz, {} ch, {other}", config.sample_rate, config.channels),
            });
        }
    };

    let failed = |err| map_cpal_error_with_config(err, config, sample_format);
    let stream = built.map_err(failed)?;
    stream.play().map_err(failed)?;

    Ok(LiveStream {
        device_id: device_id.to_owned(),
        device_name: device_name(device),
        output_rate,
        shared,
        dead,
        stream,
    })
}

fn device_name(device: &Device) -> String {
    device
        .description()
        .map(|d| d.name().to_owned())
        .unwrap_or_else(|_| device.to_string())
}

fn device_id_str(device: &Device) -> String {
    device
        .id()
        .map(|id| id.to_string())
        .unwrap_or_else(|_| device_name(device))
}

/// How Bluetooth inputs are named by PipeWire, PulseAudio and BlueALSA.
const BLUETOOTH_HINTS: [&str; 7] = [
    "bluez",
    "bluealsa",
    "bluetooth",
    "hands-free",
    "headset",
    "hfp",
    "airpods",
];

fn has_bluetooth_hint(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    BLUETOOTH_HINTS.iter().any(|hint| text.contains(hint))
}

/// What an ALSA device tells by itself; `None` when it only leads to the sound
/// server, whatever its default source is.
fn bluetooth_from_names(id: &str, name: &str) -> Option<bool> {
    let pcm = pcm_name_from_id(id);
    let (prefix, rest) = pcm.split_once(':').unwrap_or((pcm, ""));
    if extract_alsa_card(rest).is_some() {
        // A card of the kernel is never Bluetooth, though many a USB one is
        // called "Headset".
        return Some(false);
    }
    if has_bluetooth_hint(pcm) || has_bluetooth_hint(name) {
        return Some(true);
    }
    let sound_server = ["default", "pipewire", "pulse", "sysdefault"]
        .iter()
        .any(|server| prefix.eq_ignore_ascii_case(server));
    (!sound_server).then_some(false)
}

/// Whether this input is, right now, a Bluetooth one. `fresh` ignores an earlier
/// answer of the sound server.
fn is_bluetooth_input(id: &str, name: &str, fresh: bool) -> bool {
    bluetooth_from_names(id, name).unwrap_or_else(|| default_source_is_bluetooth(fresh))
}

fn default_source_is_bluetooth(fresh: bool) -> bool {
    static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, bluetooth)) = *last
        && !fresh
        && at.elapsed() < DEFAULT_SOURCE_TTL
    {
        return bluetooth;
    }
    // PulseAudio and PipeWire's emulation, then WirePlumber alone.
    let source =
        command_output("pactl", &["get-default-source"], DEFAULT_SOURCE_TIMEOUT).or_else(|| {
            let args = ["inspect", "@DEFAULT_AUDIO_SOURCE@"];
            command_output("wpctl", &args, DEFAULT_SOURCE_TIMEOUT)
        });
    // A sound server that does not answer is most likely plain ALSA.
    let bluetooth = source.is_some_and(|source| source.to_ascii_lowercase().contains("bluez"));
    *last = Some((Instant::now(), bluetooth));
    bluetooth
}

/// Output of a short command; `None` when it fails or takes too long.
fn command_output(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    // Far less than a pipe holds, so the command never waits for us.
    let mut output = String::new();
    child.stdout.take()?.read_to_string(&mut output).ok()?;
    status.success().then_some(output)
}

/// The sound server moves an open stream when its default source changes: stop
/// pre-roll as soon as that is a Bluetooth headset.
fn watch_preroll_source(standby: &Arc<StandbyManager>, generation: u64, device_id: &str) {
    if bluetooth_from_names(device_id, "").is_some() {
        return;
    }
    let standby = standby.clone();
    let _ = thread::Builder::new()
        .name("sambler-mic-preroll-source".into())
        .spawn(move || {
            loop {
                thread::sleep(DEFAULT_SOURCE_TTL);
                if !standby.holds_generation(generation) {
                    return;
                }
                if default_source_is_bluetooth(true) {
                    if let Some(stream) = standby.expire_generation(generation) {
                        stream.close_and_drop();
                    }
                    return;
                }
            }
        });
}

fn pcm_name_from_id(id: &str) -> &str {
    id.strip_prefix("alsa:").unwrap_or(id)
}

fn alsa_plugin_prefix(pcm: &str) -> &str {
    pcm.split_once(':').map_or(pcm, |(prefix, _)| prefix)
}

fn extract_alsa_card(rest: &str) -> Option<&str> {
    rest.split(',').find_map(|part| {
        let (k, v) = part.split_once('=')?;
        k.eq_ignore_ascii_case("CARD").then_some(v)
    })
}

fn is_monitor_device(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("monitor of ") || lower.contains(".monitor") || lower.ends_with(" monitor")
}

fn is_alsa_noise_plugin(pcm: &str) -> bool {
    let prefix = alsa_plugin_prefix(pcm).to_ascii_lowercase();
    matches!(
        prefix.as_str(),
        "null"
            | "lavrate"
            | "samplerate"
            | "speexrate"
            | "jack"
            | "oss"
            | "upmix"
            | "vdownmix"
            | "usbstream"
            | "dsnoop"
            | "dmix"
            | "iec958"
            | "hdmi"
            | "front"
            | "rear"
            | "center_lfe"
            | "side"
            | "spdif"
            | "a52"
    ) || prefix.starts_with("surround")
}

fn alsa_preference_rank(pcm: &str) -> u8 {
    let prefix = alsa_plugin_prefix(pcm).to_ascii_lowercase();
    match prefix.as_str() {
        "default" => 0,
        "pipewire" => 1,
        "pulse" => 2,
        "sysdefault" => 3,
        "plughw" => 4,
        "hw" => 6,
        _ => 5,
    }
}

fn hw_covered_by_friendly(hw_pcm: &str, friendly_pcms: &[&str]) -> bool {
    let hw_rest = hw_pcm.split_once(':').map(|(_, rest)| rest);
    let hw_card = hw_rest.and_then(extract_alsa_card);
    friendly_pcms.iter().any(|other| {
        let prefix = alsa_plugin_prefix(other);
        let other_rest = other.split_once(':').map(|(_, rest)| rest);
        if prefix.eq_ignore_ascii_case("plughw") {
            match (hw_rest, other_rest) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                (None, None) => true,
                _ => false,
            }
        } else if prefix.eq_ignore_ascii_case("sysdefault") {
            match (hw_rest, other_rest) {
                (Some(a), Some(b)) => {
                    a.eq_ignore_ascii_case(b)
                        || hw_card.is_some_and(|card| {
                            extract_alsa_card(b).is_some_and(|oc| card.eq_ignore_ascii_case(oc))
                        })
                }
                (None, None) => true,
                _ => false,
            }
        } else {
            false
        }
    })
}

fn filter_and_order_inputs(
    entries: Vec<(String, String)>,
    default_id: Option<&str>,
    default_name: Option<&str>,
) -> Vec<MicInfo> {
    let mut seen_ids = HashSet::new();
    let mut candidates: Vec<(String, String)> = Vec::new();

    for (id, name) in entries {
        if id.is_empty() || name.is_empty() {
            continue;
        }
        let pcm = pcm_name_from_id(&id);
        if is_monitor_device(&name) || is_monitor_device(pcm) || is_alsa_noise_plugin(pcm) {
            continue;
        }
        if seen_ids.insert(id.clone()) {
            candidates.push((id, name));
        }
    }

    let friendly_pcms: Vec<&str> = candidates
        .iter()
        .map(|(id, _)| pcm_name_from_id(id))
        .filter(|pcm| {
            let prefix = alsa_plugin_prefix(pcm);
            prefix.eq_ignore_ascii_case("plughw") || prefix.eq_ignore_ascii_case("sysdefault")
        })
        .collect();

    let kept: Vec<(String, String)> = candidates
        .iter()
        .filter(|(id, _)| {
            let pcm = pcm_name_from_id(id);
            if alsa_plugin_prefix(pcm).eq_ignore_ascii_case("hw") {
                !hw_covered_by_friendly(pcm, &friendly_pcms)
            } else {
                true
            }
        })
        .cloned()
        .collect();

    let mut name_counts: HashMap<&str, usize> = HashMap::new();
    for (_, name) in &kept {
        *name_counts.entry(name.as_str()).or_insert(0) += 1;
    }

    let mut marked_default = false;
    let mut list: Vec<MicInfo> = kept
        .iter()
        .map(|(id, name)| {
            let is_default = !marked_default
                && (default_id == Some(id.as_str())
                    || (default_id.is_none() && default_name == Some(name.as_str())));
            if is_default {
                marked_default = true;
            }
            let display_name = if name_counts.get(name.as_str()).copied().unwrap_or(0) > 1 {
                format!("{name} ({})", pcm_name_from_id(id))
            } else {
                name.clone()
            };
            MicInfo {
                id: id.clone(),
                name: display_name,
                is_default,
            }
        })
        .collect();

    list.sort_by_key(|info| {
        (
            !info.is_default,
            alsa_preference_rank(pcm_name_from_id(&info.id)),
        )
    });
    list
}

fn resolve_device(choice: &MicChoice) -> Result<(Device, String), MicError> {
    let host = cpal::default_host();
    match choice {
        MicChoice::SystemDefault => {
            if let Some(dev) = host.default_input_device() {
                let id = device_id_str(&dev);
                let name = device_name(&dev);
                let pcm = pcm_name_from_id(&id);
                if !is_monitor_device(&name)
                    && !is_monitor_device(pcm)
                    && !is_alsa_noise_plugin(pcm)
                {
                    return Ok((dev, id));
                }
            }
            let devices = host.input_devices().map_err(map_cpal_error)?;
            let mut best: Option<(u8, Device, String)> = None;
            for dev in devices {
                let id = device_id_str(&dev);
                let name = device_name(&dev);
                let pcm = pcm_name_from_id(&id);
                if name.is_empty()
                    || is_monitor_device(&name)
                    || is_monitor_device(pcm)
                    || is_alsa_noise_plugin(pcm)
                {
                    continue;
                }
                let rank = alsa_preference_rank(pcm);
                if best
                    .as_ref()
                    .is_none_or(|(best_rank, _, _)| rank < *best_rank)
                {
                    best = Some((rank, dev, id));
                }
            }
            best.map(|(_, dev, id)| (dev, id)).ok_or(MicError::NoInput)
        }
        MicChoice::Named { id: wanted, .. } => {
            let mut best: Option<((u8, u8), Device, String)> = None;
            let mut consider = |dev: Device| {
                let dev_id = device_id_str(&dev);
                let name = device_name(&dev);
                let pcm = pcm_name_from_id(&dev_id);
                if name.is_empty()
                    || is_monitor_device(&name)
                    || is_monitor_device(pcm)
                    || is_alsa_noise_plugin(pcm)
                {
                    return;
                }
                let match_tier = if dev_id == *wanted {
                    0
                } else if pcm == *wanted {
                    1
                } else if name == *wanted {
                    2
                } else {
                    return;
                };
                let score = (match_tier, alsa_preference_rank(pcm));
                if best
                    .as_ref()
                    .is_none_or(|(best_score, _, _)| score < *best_score)
                {
                    best = Some((score, dev, dev_id));
                }
            };

            if let Some(default_dev) = host.default_input_device() {
                consider(default_dev);
            }
            for dev in host.input_devices().map_err(map_cpal_error)? {
                consider(dev);
            }
            best.map(|(_, dev, id)| (dev, id)).ok_or(MicError::NotFound)
        }
    }
}

fn is_supported_sample_format(fmt: SampleFormat) -> bool {
    matches!(
        fmt,
        SampleFormat::F32 | SampleFormat::I16 | SampleFormat::I32 | SampleFormat::U16
    )
}

fn sample_format_rank(fmt: SampleFormat) -> u8 {
    match fmt {
        SampleFormat::F32 => 0,
        SampleFormat::I16 => 1,
        SampleFormat::I32 => 2,
        SampleFormat::U16 => 3,
        _ => 255,
    }
}

fn pick_rate_for_range(range: &SupportedStreamConfigRange, default_rate: Option<u32>) -> u32 {
    for preferred in [48_000, 16_000] {
        if range.contains_rate(preferred) {
            return preferred;
        }
    }
    if let Some(rate) = default_rate
        && range.contains_rate(rate)
    {
        return rate;
    }
    if range.contains_rate(44_100) {
        return 44_100;
    }
    range.max_sample_rate()
}

fn negotiate_input_config(device: &Device) -> Result<(StreamConfig, SampleFormat), MicError> {
    let default_cfg = device.default_input_config().ok();
    let default_rate = default_cfg.as_ref().map(SupportedStreamConfig::sample_rate);

    let mut best: Option<(ConfigScore, StreamConfig, SampleFormat)> = None;
    if let Ok(ranges) = device.supported_input_configs() {
        for range in ranges {
            let fmt = range.sample_format();
            let channels = range.channels();
            if channels == 0 || !is_supported_sample_format(fmt) {
                continue;
            }
            let rate = pick_rate_for_range(&range, default_rate);
            if rate == 0 {
                continue;
            }
            let rate_rank = match rate {
                48_000 => 0,
                16_000 => 1,
                44_100 => 2,
                _ => 3,
            };
            let ch_rank = match channels {
                1 => 0,
                2 => 1,
                _ => 2,
            };
            let score = (rate_rank, ch_rank, channels, sample_format_rank(fmt));
            let cfg = StreamConfig {
                channels,
                sample_rate: rate,
                buffer_size: BufferSize::Default,
            };
            if best.as_ref().is_none_or(|(b, _, _)| score < *b) {
                best = Some((score, cfg, fmt));
            }
        }
    }

    if let Some((_, cfg, fmt)) = best {
        return Ok((cfg, fmt));
    }

    if let Some(cfg) = default_cfg {
        let fmt = cfg.sample_format();
        if is_supported_sample_format(fmt) && cfg.channels() > 0 && cfg.sample_rate() > 0 {
            return Ok((cfg.config(), fmt));
        }
        return Err(MicError::UnsupportedFormat {
            format: format!("{} Hz, {} ch, {fmt}", cfg.sample_rate(), cfg.channels()),
        });
    }

    Err(MicError::NoInput)
}

fn select_output_rate(input_rate: u32) -> PcmRate {
    if input_rate == 48_000 {
        PcmRate::Hz48000
    } else {
        PcmRate::Hz16000
    }
}

fn map_cpal_error(err: CpalError) -> MicError {
    match err.kind() {
        ErrorKind::PermissionDenied => MicError::AccessDenied,
        ErrorKind::DeviceNotAvailable | ErrorKind::StreamInvalidated => MicError::Disconnected,
        ErrorKind::HostUnavailable => MicError::NoInput,
        _ => MicError::Other,
    }
}

fn map_cpal_error_with_config(
    err: CpalError,
    config: StreamConfig,
    sample_format: SampleFormat,
) -> MicError {
    match err.kind() {
        ErrorKind::UnsupportedConfig | ErrorKind::UnsupportedOperation => {
            MicError::UnsupportedFormat {
                format: format!(
                    "{} Hz, {} ch, {sample_format}",
                    config.sample_rate, config.channels
                ),
            }
        }
        _ => map_cpal_error(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CollectSink(Vec<i16>);
    impl PcmSink for CollectSink {
        fn push(&mut self, samples: &[i16]) {
            self.0.extend_from_slice(samples);
        }
        fn finish(self: Box<Self>) {}
        fn abort(self: Box<Self>) {}
    }

    #[test]
    fn monitor_filter_excludes_loopback_and_monitor_sources() {
        assert!(is_monitor_device("Monitor of Built-in Audio Analog Stereo"));
        assert!(is_monitor_device(
            "alsa_output.pci-0000.analog-stereo.monitor"
        ));
        assert!(is_monitor_device("Built-in Speaker Monitor"));
        assert!(!is_monitor_device("Built-in Audio Analog Stereo"));
        assert!(!is_monitor_device("Blue Yeti Stereo Microphone"));
        assert!(!is_monitor_device("pipewire"));
    }

    #[test]
    fn ring_buffer_wraps_preserves_order_and_zeroizes_on_drain() {
        let mut ring = RingBuffer {
            buf: vec![0; 5],
            head: 0,
            len: 0,
        };
        ring.push(&[1, 2, 3]);
        ring.push(&[4, 5, 6, 7]);
        let mut sink = CollectSink(Vec::new());
        ring.drain_into(&mut sink);
        assert_eq!(sink.0, [3, 4, 5, 6, 7]);
        assert_eq!(ring.len, 0);
        // Wiped but still there: the ring goes on after a drain.
        assert_eq!(ring.buf, [0; 5]);
        ring.push(&[8, 9]);
        let mut sink = CollectSink(Vec::new());
        ring.drain_into(&mut sink);
        assert_eq!(sink.0, [8, 9]);

        ring.push(&[1; 9]);
        ring.clear_and_zeroize();
        assert!(!ring.buf.is_empty() && ring.buf.iter().all(|&s| s == 0));
        ring.push(&[2, 3, 4, 5, 6, 7]);
        let mut sink = CollectSink(Vec::new());
        ring.drain_into(&mut sink);
        assert_eq!(sink.0, [3, 4, 5, 6, 7]);
    }

    #[test]
    fn bluetooth_inputs_are_told_from_usb_headsets() {
        for (id, name, expected) in [
            (
                "alsa:bluealsa:DEV=00:11:22:33:44:55,PROFILE=sco",
                "x",
                Some(true),
            ),
            ("alsa:bluez_input.AA_BB", "WH-1000XM5", Some(true)),
            ("alsa:custom", "AirPods Pro", Some(true)),
            ("alsa:custom", "Hands-Free AG", Some(true)),
            ("alsa:plughw:CARD=Headset,DEV=0", "USB Headset", Some(false)),
            ("alsa:sysdefault:CARD=PCH", "HDA Intel PCH", Some(false)),
            ("alsa:hw:0,0", "HDA Intel PCH", Some(false)),
            // Whatever the sound server records from.
            ("alsa:default", "Default Audio Device", None),
            ("alsa:pipewire", "PipeWire Sound Server", None),
            ("pulse", "PulseAudio Sound Server", None),
        ] {
            assert_eq!(bluetooth_from_names(id, name), expected, "{id} {name}");
        }
    }

    #[test]
    fn asking_the_sound_server_is_bounded() {
        let long = Duration::from_secs(20);
        let shell = |script: &str, timeout| command_output("sh", &["-c", script], timeout);
        assert_eq!(
            shell("echo bluez_input.1", long).as_deref(),
            Some("bluez_input.1\n")
        );
        assert_eq!(shell("echo x; exit 1", long), None);
        assert_eq!(command_output("sambler-no-such-program", &[], long), None);
        let started = Instant::now();
        assert_eq!(shell("exec sleep 60", Duration::from_millis(50)), None);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_disarm_during_the_configuration_wins() {
        let standby = StandbyManager::default();
        standby.inner.lock().unwrap().config = StandbyConfig {
            mode: MicWarmMode::PreRoll,
            choice: MicChoice::SystemDefault,
            allowed: true,
        };
        let epoch = standby.disarm_epoch();
        assert!(standby.preroll_allowed(epoch));
        // Locked, then unlocked and allowed again: this open is still stale.
        standby.disarm_epoch.fetch_add(1, Ordering::AcqRel);
        assert!(!standby.preroll_allowed(epoch));
        assert!(standby.preroll_allowed(standby.disarm_epoch()));
        standby.inner.lock().unwrap().config.mode = MicWarmMode::WarmAfterUse;
        assert!(!standby.preroll_allowed(standby.disarm_epoch()));
    }

    #[test]
    fn output_rate_matches_native_48k_and_resamples_others_to_16k() {
        assert_eq!(select_output_rate(48_000), PcmRate::Hz48000);
        assert_eq!(select_output_rate(16_000), PcmRate::Hz16000);
        assert_eq!(select_output_rate(44_100), PcmRate::Hz16000);
    }

    #[test]
    fn alsa_filter_removes_noise_and_covered_hw_while_keeping_preferred_inputs() {
        let raw = vec![
            ("alsa:null".into(), "Discard all samples".into()),
            ("alsa:lavrate".into(), "Rate Converter".into()),
            ("alsa:samplerate".into(), "Rate Converter".into()),
            ("alsa:speexrate".into(), "Rate Converter".into()),
            ("alsa:jack".into(), "JACK".into()),
            ("alsa:oss".into(), "OSS".into()),
            ("alsa:upmix".into(), "Upmix".into()),
            ("alsa:vdownmix".into(), "VDownmix".into()),
            ("alsa:usbstream:CARD=USB".into(), "USB Stream".into()),
            ("alsa:dsnoop:CARD=PCH,DEV=0".into(), "Direct snoop".into()),
            ("alsa:dmix:CARD=PCH,DEV=0".into(), "Direct mix".into()),
            ("alsa:iec958:CARD=PCH,DEV=0".into(), "IEC958".into()),
            ("alsa:hdmi:CARD=PCH,DEV=3".into(), "HDMI".into()),
            (
                "alsa:surround51:CARD=PCH,DEV=0".into(),
                "Surround 5.1".into(),
            ),
            ("alsa:front:CARD=PCH,DEV=0".into(), "Front".into()),
            ("alsa:rear:CARD=PCH,DEV=0".into(), "Rear".into()),
            ("alsa:center_lfe:CARD=PCH,DEV=0".into(), "Center/LFE".into()),
            ("alsa:side:CARD=PCH,DEV=0".into(), "Side".into()),
            ("alsa:spdif:CARD=PCH,DEV=0".into(), "S/PDIF".into()),
            ("alsa:a52:CARD=PCH,DEV=0".into(), "A52".into()),
            ("alsa:hw:CARD=0,DEV=0".into(), "HDA Intel PCH".into()),
            ("alsa:plughw:CARD=0,DEV=0".into(), "HDA Intel PCH".into()),
            ("alsa:hw:CARD=Solo,DEV=0".into(), "Standalone HW Mic".into()),
            ("alsa:pipewire".into(), "PipeWire Sound Server".into()),
            ("alsa:default".into(), "Default Audio Device".into()),
            ("alsa:sysdefault:CARD=USB".into(), "USB Mic".into()),
            ("alsa:hw:CARD=USB,DEV=0".into(), "USB Mic".into()),
        ];

        let filtered =
            filter_and_order_inputs(raw, Some("alsa:default"), Some("Default Audio Device"));
        let ids: Vec<&str> = filtered.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "alsa:default",
                "alsa:pipewire",
                "alsa:sysdefault:CARD=USB",
                "alsa:plughw:CARD=0,DEV=0",
                "alsa:hw:CARD=Solo,DEV=0",
            ]
        );
        assert!(filtered[0].is_default);
        assert!(filtered[1..].iter().all(|m| !m.is_default));
    }

    /// Records what reaches the sink and how it ends.
    #[derive(Clone, Default)]
    struct Recorded(Arc<Mutex<(Vec<i16>, Option<&'static str>)>>);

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
    fn open_waits_for_real_audio() {
        let mut waiting = state(CaptureTarget::WarmDiscard);
        waiting.attach(Box::new(Recorded::default()));
        let shared = Mutex::new(waiting);
        let (dead, wanted) = (AtomicBool::new(false), AtomicBool::new(true));
        let wait = |timeout| wait_first_frame(&shared, &dead, &wanted, timeout);

        // A running but silent device, then an empty callback.
        assert_eq!(wait(Duration::from_millis(30)), Err(MicError::OpenTimeout));
        shared.lock().unwrap().handle_samples::<i16>(&[]);
        assert_eq!(wait(Duration::ZERO), Err(MicError::OpenTimeout));

        // Audio arrives during the wait.
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(30));
                shared.lock().unwrap().handle_samples(&[1_i16; 160]);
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
        let long = Duration::from_secs(60);
        assert_eq!(
            wait_first_frame(
                &shared,
                &AtomicBool::new(false),
                &AtomicBool::new(false),
                long
            ),
            Err(MicError::OpenTimeout)
        );
        assert_eq!(
            wait_first_frame(
                &shared,
                &AtomicBool::new(true),
                &AtomicBool::new(true),
                long
            ),
            Err(MicError::AccessDenied)
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn pre_roll_counts_as_audio_and_survives_a_cancelled_take() {
        let mut stream = state(pre_roll());
        stream.handle_samples(&[7_i16; 160]);
        let sink = Recorded::default();
        stream.attach(Box::new(sink.clone()));
        assert!(stream.heard, "the pre-roll is real audio");
        stream.handle_samples(&[8_i16; 160]);

        // Escape: the sink is aborted, the ring starts again from nothing.
        let returned = stream.park(MicWarmMode::PreRoll, false).expect("sink");
        returned.abort();
        assert_eq!(sink.0.lock().unwrap().1, Some("abort"));
        assert!(sink.0.lock().unwrap().0.contains(&7));
        let CaptureTarget::PreRoll(ring) = &stream.target else {
            panic!("back to pre-roll");
        };
        assert_eq!(ring.len, 0);

        // The next take hears nothing of the cancelled one.
        stream.handle_samples(&[9_i16; 160]);
        let next = Recorded::default();
        stream.attach(Box::new(next.clone()));
        let heard = next.0.lock().unwrap().0.clone();
        assert!(!heard.is_empty() && heard.iter().all(|&s| s != 7 && s != 8));

        // Empty ring: the stream just started, so audio must still be awaited.
        stream.park(MicWarmMode::PreRoll, true);
        stream.attach(Box::new(Recorded::default()));
        assert!(!stream.heard);
    }

    #[test]
    fn a_cancelled_take_only_returns_to_an_allowed_pre_roll() {
        let standby = StandbyManager::default();
        let configure = |mode, allowed| {
            standby.inner.lock().unwrap().config = StandbyConfig {
                mode,
                choice: MicChoice::SystemDefault,
                allowed,
            };
        };
        let epoch = standby.disarm_epoch();
        configure(MicWarmMode::PreRoll, true);
        for normal in [true, false] {
            assert_eq!(
                standby.retained_mode(normal, epoch, "mic"),
                Some(MicWarmMode::PreRoll)
            );
        }
        configure(MicWarmMode::WarmAfterUse, true);
        assert_eq!(
            standby.retained_mode(true, epoch, "mic"),
            Some(MicWarmMode::WarmAfterUse)
        );
        assert_eq!(standby.retained_mode(false, epoch, "mic"), None);
        configure(MicWarmMode::PreRoll, false);
        assert_eq!(standby.retained_mode(false, epoch, "mic"), None);
        // Disarmed meanwhile (lock, password field): never re-armed.
        configure(MicWarmMode::PreRoll, true);
        standby.disarm_epoch.fetch_add(1, Ordering::AcqRel);
        assert_eq!(standby.retained_mode(false, epoch, "mic"), None);
    }
}
