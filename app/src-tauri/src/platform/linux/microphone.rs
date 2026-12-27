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
const WARM_AFTER_USE_TTL: Duration = Duration::from_secs(20);
const PRE_ROLL_MS: usize = 220;
const STOP_TAIL_GRACE: Duration = Duration::from_millis(100);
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
        self.buf.zeroize();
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
}

impl CallbackState {
    fn new(channels: u16, input_rate: u32, output_rate: PcmRate, target: CaptureTarget) -> Self {
        Self {
            converter: Converter::new(channels, input_rate, output_rate),
            channels,
            input_rate,
            output_rate,
            target,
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
    }
}

struct LiveStream {
    device_id: String,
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
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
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

    fn should_retain_after_stop(&self, open_epoch: u64, device_id: &str) -> Option<MicWarmMode> {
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
            MicWarmMode::OnDemand => None,
            mode @ (MicWarmMode::WarmAfterUse | MicWarmMode::PreRoll) => Some(mode),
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
        let old_stream = {
            let mut state = self.standby.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.config = StandbyConfig {
                mode,
                choice: choice.clone(),
                allowed,
            };
            if !allowed || mode == MicWarmMode::OnDemand {
                self.standby.disarm_epoch.fetch_add(1, Ordering::AcqRel);
                state.slot.take().map(|s| s.stream)
            } else if mode == MicWarmMode::WarmAfterUse {
                // Keep a warm stream only if it still targets the selected device.
                let keep = state.slot.as_ref().is_some_and(|s| {
                    !s.stream.dead.load(Ordering::Acquire)
                        && match &choice {
                            MicChoice::SystemDefault => true,
                            MicChoice::Named { id, .. } => s.stream.device_id == *id,
                        }
                });
                if keep {
                    if let Some(slot) = &state.slot {
                        let mut cb = slot.stream.shared.lock().unwrap_or_else(|e| e.into_inner());
                        if matches!(cb.target, CaptureTarget::PreRoll(_)) {
                            cb.target.close_and_take_sink();
                            cb.target = CaptureTarget::WarmDiscard;
                        }
                    }
                    None
                } else {
                    state.slot.take().map(|s| s.stream)
                }
            } else {
                // MicWarmMode::PreRoll with allowed == true.
                None
            }
        };

        if let Some(old) = old_stream {
            old.close_and_drop();
        }

        if !allowed || mode != MicWarmMode::PreRoll {
            return;
        }

        let target_id = match resolve_device(&choice) {
            Ok((_, id)) => id,
            Err(_) => {
                if let Some(old) = self.standby.take_any_stream() {
                    old.close_and_drop();
                }
                return;
            }
        };

        // If an already-open standby stream matches this device, switch it to PreRoll.
        {
            let state = self.standby.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !state.config.allowed || state.config.mode != MicWarmMode::PreRoll {
                return;
            }
            if let Some(slot) = &state.slot
                && slot.stream.device_id == target_id
                && !slot.stream.dead.load(Ordering::Acquire)
            {
                let mut cb = slot.stream.shared.lock().unwrap_or_else(|e| e.into_inner());
                if !matches!(cb.target, CaptureTarget::PreRoll(_)) {
                    cb.reset_converter();
                    cb.target = CaptureTarget::PreRoll(RingBuffer::new(cb.output_rate));
                }
                return;
            }
        }

        if let Some(old) = self.standby.take_any_stream() {
            old.close_and_drop();
        }

        let epoch = self.standby.disarm_epoch();
        if let Ok(live) = open_standby_preroll(choice) {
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

        if normal
            && !live.dead.load(Ordering::Acquire)
            && let Some(warm_mode) = self
                .standby
                .should_retain_after_stop(self.open_epoch, &live.device_id)
        {
            let sink = {
                let mut state = live.shared.lock().unwrap_or_else(|e| e.into_inner());
                let mut sink = match std::mem::replace(&mut state.target, CaptureTarget::Closed) {
                    CaptureTarget::Active { sink, on_fault } => {
                        drop(on_fault);
                        Some(sink)
                    }
                    CaptureTarget::PreRoll(mut ring) => {
                        ring.clear_and_zeroize();
                        None
                    }
                    CaptureTarget::WarmDiscard | CaptureTarget::Closed => None,
                };
                if let Some(sink) = sink.as_mut() {
                    state.converter.finish(|pcm16| sink.push(pcm16));
                }
                state.reset_converter();
                state.target = match warm_mode {
                    MicWarmMode::PreRoll => {
                        CaptureTarget::PreRoll(RingBuffer::new(live.output_rate))
                    }
                    MicWarmMode::WarmAfterUse | MicWarmMode::OnDemand => CaptureTarget::WarmDiscard,
                };
                sink
            };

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
                    }
                }
                StoreStreamOutcome::Rejected(rejected) => {
                    rejected.close_and_drop();
                }
            }
            if let Some(sink) = sink {
                sink.finish();
            }
            return;
        }

        // Full teardown (normal stop without standby, or abort/drop).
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
        let open_epoch = self.standby.disarm_epoch();
        let (_, target_id) = resolve_device(choice)?;

        // Fast path (< 1 ms): attach directly to an active warm or pre-roll stream.
        if let Some(live) = self.standby.take_matching_stream(&target_id) {
            let mut sink = sink_for(live.output_rate);
            let failed_sink = {
                let mut state = live.shared.lock().unwrap_or_else(|e| e.into_inner());
                if live.dead.load(Ordering::Acquire) {
                    Some(sink)
                } else {
                    if let CaptureTarget::PreRoll(mut ring) =
                        std::mem::replace(&mut state.target, CaptureTarget::Closed)
                    {
                        ring.drain_into(sink.as_mut());
                    }
                    state.target = CaptureTarget::Active {
                        sink,
                        on_fault: Some(on_fault),
                    };
                    None
                }
            };
            if let Some(sink) = failed_sink {
                live.close_and_drop();
                sink.abort();
                return Err(MicError::Disconnected);
            }
            return Ok(Box::new(LinuxMicStream {
                live: Some(live),
                standby: self.standby.clone(),
                open_epoch,
            }));
        } else if let Some(other) = self.standby.take_any_stream() {
            other.close_and_drop();
        }

        // Cold open bounded by OPEN_TIMEOUT.
        let choice_owned = choice.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let (tx, rx) = mpsc::sync_channel::<Result<LiveStream, MicError>>(1);

        thread::Builder::new()
            .name("sambler-cpal-open".into())
            .spawn(move || {
                let result =
                    open_active_stream(&choice_owned, sink_for, on_fault, &worker_cancelled);
                match result {
                    Ok(live) => {
                        if worker_cancelled.load(Ordering::Acquire) {
                            live.close_and_drop();
                        } else if let Err(mpsc::SendError(Ok(late))) = tx.send(Ok(live)) {
                            late.close_and_drop();
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err));
                    }
                }
            })
            .map_err(|_| MicError::Other)?;

        match rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(Ok(live)) => Ok(Box::new(LinuxMicStream {
                live: Some(live),
                standby: self.standby.clone(),
                open_epoch,
            })),
            Ok(Err(err)) => Err(err),
            Err(_) => {
                cancelled.store(true, Ordering::Release);
                // If the open finished right at the timeout boundary, drain and close it.
                if let Ok(Ok(late)) = rx.try_recv() {
                    late.close_and_drop();
                }
                Err(MicError::OpenTimeout)
            }
        }
    }
}

fn open_active_stream(
    choice: &MicChoice,
    sink_for: SinkFactory,
    on_fault: FaultCallback,
    cancelled: &AtomicBool,
) -> Result<LiveStream, MicError> {
    if cancelled.load(Ordering::Acquire) {
        return Err(MicError::OpenTimeout);
    }
    let (device, device_id) = resolve_device(choice)?;
    let (stream_config, sample_format) = negotiate_input_config(&device)?;
    if cancelled.load(Ordering::Acquire) {
        return Err(MicError::OpenTimeout);
    }
    let output_rate = select_output_rate(stream_config.sample_rate);
    let sink = sink_for(output_rate);
    let target = CaptureTarget::Active {
        sink,
        on_fault: Some(on_fault),
    };
    let live = build_and_start_stream(
        device,
        device_id,
        stream_config,
        sample_format,
        output_rate,
        target,
    )?;
    if cancelled.load(Ordering::Acquire) {
        live.close_and_drop();
        return Err(MicError::OpenTimeout);
    }
    Ok(live)
}

fn open_standby_preroll(choice: MicChoice) -> Result<LiveStream, MicError> {
    let (device, device_id) = resolve_device(&choice)?;
    let (stream_config, sample_format) = negotiate_input_config(&device)?;
    let output_rate = select_output_rate(stream_config.sample_rate);
    let target = CaptureTarget::PreRoll(RingBuffer::new(output_rate));
    build_and_start_stream(
        device,
        device_id,
        stream_config,
        sample_format,
        output_rate,
        target,
    )
}

fn build_and_start_stream(
    device: Device,
    device_id: String,
    config: StreamConfig,
    sample_format: SampleFormat,
    output_rate: PcmRate,
    target: CaptureTarget,
) -> Result<LiveStream, MicError> {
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
            let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sink) = state.target.close_and_take_sink() {
                drop(state);
                sink.abort();
            }
            return Err(MicError::UnsupportedFormat {
                format: format!("{} Hz, {} ch, {other}", config.sample_rate, config.channels),
            });
        }
    };

    let stream = match built {
        Ok(stream) => stream,
        Err(err) => {
            let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sink) = state.target.close_and_take_sink() {
                drop(state);
                sink.abort();
            }
            return Err(map_cpal_error_with_config(err, config, sample_format));
        }
    };

    if let Err(err) = stream.play() {
        let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
        let sink = state.target.close_and_take_sink();
        drop(state);
        drop(stream);
        if let Some(sink) = sink {
            sink.abort();
        }
        return Err(map_cpal_error_with_config(err, config, sample_format));
    }

    Ok(LiveStream {
        device_id,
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
        assert!(ring.buf.iter().all(|&s| s == 0));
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
}
