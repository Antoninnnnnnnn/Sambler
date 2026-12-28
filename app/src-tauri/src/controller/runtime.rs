//! I/O driver for the reducer. The actor owns resources; workers return tagged
//! observations only. No callback is allowed to transition a take or write UI.

use super::{
    ControllerDeps, ControllerHandle, ControllerInit, CopyError,
    level::Level,
    state::{
        Effect, Fallback, Field, Input, InsertionPlan, InsertionRequest, InsertionResult, Now,
        State,
    },
};
use crate::{
    ipc::{
        DraftView, InterruptReason, KeptReason, PersonalRules, Phase, RefusalReason, TakeOutcome,
        UiState, UnavailableReason, UsageStats,
    },
    model::{SystemEvent, TakeId},
    ports::{
        ClipboardError, InsertOutcome, MicError, NotWrittenReason, PcmRate, TargetChange,
        TargetProbe, TargetToken, TargetVerdict, UncertainReason, WatchGuard,
    },
    rambler::{self, CaptureHealth, OpenedMic, RamblerAccess, Segment},
    settings::AppIdentity,
    storage::{
        history::{History, Ticket},
        stats::Stats,
    },
};
use rambler_audio::CaptureInput;
use rambler_engine::Engine;
use rambler_transport::TransportConfig;
use std::{
    any::Any,
    collections::VecDeque,
    future::pending,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Notify, mpsc, oneshot, watch},
    task::{JoinError, JoinHandle, JoinSet},
    time::{Instant, MissedTickBehavior, interval, sleep_until, timeout, timeout_at},
};

use zeroize::Zeroizing;

const COMMAND_CAPACITY: usize = 32;
const SEGMENT_CAPACITY: usize = 16;
const ACTIVE_WATCHDOG: Duration = Duration::from_millis(100);
const LEVEL_PERIOD: Duration = Duration::from_millis(16);
const PING_TIMEOUT: Duration = Duration::from_secs(2);
const RECONNECT_BACKOFF_SECS: [u64; 4] = [2, 5, 15, 30];
/// Longest wait for native workers when quitting. A driver call that never
/// returns cannot be cancelled; it must not keep the application alive.
const SHUTDOWN_JOBS_WAIT: Duration = Duration::from_secs(5);
const SHUTDOWN_CLOSE_WAIT: Duration = Duration::from_secs(2);

/// How long a finished text waits for the person to come back to its field.
/// Later, a paste would surprise more than it helps; the text stays available.
const WAIT_FOR_FIELD: Duration = Duration::from_secs(120);
const WAIT_POLL: Duration = Duration::from_millis(150);
/// The window is back but its field is not ready: each try costs UIA calls.
const WAIT_RETRY: Duration = Duration::from_millis(600);

type CopyReply = oneshot::Sender<Result<(), CopyError>>;

pub(super) enum Command {
    Input(Input),
    #[cfg(windows)]
    WindowsPress(crate::platform::windows::TriggerFocus),
    #[cfg(windows)]
    SetKeyboardHook(Arc<crate::platform::windows::keyboard::KeyboardHook>),
    #[cfg(target_os = "linux")]
    SetLinuxKeyboardHook(Arc<crate::platform::linux::keyboard::LinuxKeyboardHook>),
    #[cfg(target_os = "macos")]
    SetMacKeyboardHook(Arc<crate::platform::macos::keyboard::MacKeyboardHook>),
    Access(Option<RamblerAccess>),
    Draft(oneshot::Sender<Option<DraftView>>),
    Recent(oneshot::Sender<Vec<DraftView>>),
    Stats(oneshot::Sender<UsageStats>),
    Activity(oneshot::Sender<crate::ipc::ActivityStats>),
    KnownApps(oneshot::Sender<Vec<AppIdentity>>),
    Clear(Option<TakeId>, oneshot::Sender<UiState>),
    StartInSambler(oneshot::Sender<UiState>),
    Copy(Option<TakeId>, CopyReply),
}

impl ControllerHandle {
    /// Abort a nascent modifier-chord take (`Ctrl+Win+X`) without disturbing
    /// `Finalizing` or `Inserting` takes (e.g. a Toggle take being finished).
    pub fn abort_chord(&self) {
        self.inbox.send(Command::Input(Input::ChordAborted));
    }

    #[cfg(windows)]
    pub(crate) fn set_keyboard_hook(
        &self,
        hook: Arc<crate::platform::windows::keyboard::KeyboardHook>,
    ) {
        self.inbox.send(Command::SetKeyboardHook(hook));
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn set_linux_keyboard_hook(
        &self,
        hook: Arc<crate::platform::linux::keyboard::LinuxKeyboardHook>,
    ) {
        self.inbox.send(Command::SetLinuxKeyboardHook(hook));
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn set_mac_keyboard_hook(
        &self,
        hook: Arc<crate::platform::macos::keyboard::MacKeyboardHook>,
    ) {
        self.inbox.send(Command::SetMacKeyboardHook(hook));
    }
}

// The shell methods are synchronous and cannot backpressure their callers.
// Use a bounded mailbox for routine work and keep an ordered critical spill
// only when saturated. This preserves cancellation and shutdown without
// waiting on a GUI callback or spawning detached, reordered senders.
type Overflow = Arc<Mutex<PendingCommands>>;

#[derive(Default)]
struct PendingCommands {
    queue: VecDeque<Command>,
    active: Option<TakeSafety>,
}

#[derive(Clone)]
struct TakeSafety {
    id: TakeId,
    // One gate for PCM, collection and native writes. Ordinary focus changes
    // do not revoke it; the final field check decides where writing is allowed.
    live: Arc<AtomicBool>,
    protected: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

impl TakeSafety {
    fn revoke(&self) {
        self.live.store(false, Ordering::Release);
    }

    fn on_target_change(&self, change: TargetChange) {
        if change == TargetChange::Protected {
            self.revoke();
            self.protected.store(true, Ordering::Release);
            self.wake.notify_one();
        }
    }

    fn watch_target(&self, target: &dyn TargetProbe, token: &TargetToken) -> WatchGuard {
        #[cfg(windows)]
        crate::platform::windows::bind_protection(token, &self.live, &self.protected);
        let safety = self.clone();
        target.watch(
            token,
            Box::new(move |change| safety.on_target_change(change)),
        )
    }

    fn revokes(&self, command: &Command) -> bool {
        match command {
            Command::Input(Input::Cancel(id)) => id.is_none_or(|id| id == self.id),
            Command::Access(_)
            | Command::Input(
                Input::Consent(false)
                | Input::System(SystemEvent::SessionLocked | SystemEvent::Suspending)
                | Input::Shutdown,
            ) => true,
            _ => false,
        }
    }
}

#[derive(Clone)]
pub(super) struct Inbox {
    tx: mpsc::Sender<Command>,
    overflow: Overflow,
}

impl Inbox {
    pub(super) fn send(&self, command: Command) {
        // The synchronous shell API cannot await capacity. Keep ordered delivery
        // of edges and safety controls even at saturation. Do not spill ambient
        // updates onto the ordered lane or spawn one task per command.
        let mut pending = self.overflow.lock().unwrap_or_else(|e| e.into_inner());
        if self.tx.is_closed() {
            return;
        }
        // An already dispatched native worker must not wait for the actor to
        // dequeue a safety command before it stops supplying audio or writing.
        if let Some(active) = &pending.active
            && active.revokes(&command)
        {
            active.revoke();
        }
        // Preserve which take a shell cancellation targeted even if a worker
        // completion is already being reduced and retires it before dequeue.
        let command = match (&pending.active, command) {
            (Some(active), Command::Input(Input::Cancel(None))) => {
                Command::Input(Input::Cancel(Some(active.id)))
            }
            (_, command) => command,
        };
        let spill = &mut pending.queue;
        let command = if spill.is_empty() {
            match self.tx.try_send(command) {
                Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => return,
                Err(mpsc::error::TrySendError::Full(command)) => command,
            }
        } else {
            command
        };
        match (spill.back_mut(), command) {
            // Preserve the latest preferences, without moving them past a trigger.
            (Some(Command::Input(Input::Settings(old))), Command::Input(Input::Settings(new))) => {
                *old = new
            }
            (Some(Command::Input(Input::Hotkey(old))), Command::Input(Input::Hotkey(new)))
                if *old == new => {}
            (Some(Command::Input(Input::ChordAborted)), Command::Input(Input::ChordAborted)) => {}
            #[cfg(windows)]
            (Some(Command::WindowsPress(old)), Command::WindowsPress(new)) => *old = new,
            (Some(Command::Input(Input::Finish(old))), Command::Input(Input::Finish(new)))
                if *old == new => {}
            (Some(Command::Input(Input::Cancel(old))), Command::Input(Input::Cancel(new)))
                if *old == new => {}
            // Bound backlog from repeatable UI requests. Keep safety controls,
            // key edges and preference/privacy commits ordered and lossless.
            (_, Command::Draft(reply)) => {
                let _ = reply.send(None);
            }
            (_, Command::Recent(reply)) => {
                let _ = reply.send(Vec::new());
            }
            (_, Command::Stats(_)) => (),
            (_, Command::Activity(_) | Command::KnownApps(_)) => (),
            (_, Command::Copy(_, reply)) => {
                let _ = reply.send(Err(ClipboardError::Busy.into()));
            }
            (_, Command::Input(Input::StartInternal | Input::Retry)) => (),
            (_, Command::StartInSambler(_)) => (),
            (_, command) => spill.push_back(command),
        }
    }
}

struct Commands {
    rx: mpsc::Receiver<Command>,
    overflow: Overflow,
}

impl Commands {
    async fn next(&mut self) -> Option<Command> {
        {
            // A sender must hold this same lock before using the bounded queue,
            // so the queue is always drained before its FIFO spill is consumed.
            let mut pending = self.overflow.lock().unwrap_or_else(|e| e.into_inner());
            let spill = &mut pending.queue;
            if let Ok(command) = self.rx.try_recv() {
                return Some(command);
            }
            if let Some(command) = spill.pop_front() {
                return Some(command);
            }
        }
        self.rx.recv().await
    }

    fn close(&mut self) {
        let mut pending = self.overflow.lock().unwrap_or_else(|e| e.into_inner());
        let spill = &mut pending.queue;
        self.rx.close();
        while self.rx.try_recv().is_ok() {}
        spill.clear();
    }
}

struct TakeIo {
    id: TakeId,
    live: Arc<AtomicBool>,
    protected: Arc<AtomicBool>,
    wake: Arc<Notify>,
    guard: Option<WatchGuard>,
    health: Arc<CaptureHealth>,
    suppressed_before_open: bool,
    history: Option<Ticket>,
    /// This take is the one the user asked to leave out of the history.
    skip_history: bool,
    capture: Option<(PcmRate, CaptureInput)>,
    stream: Option<Box<dyn crate::ports::MicStream>>,
}

impl TakeIo {
    fn safety(&self) -> TakeSafety {
        TakeSafety {
            id: self.id,
            live: self.live.clone(),
            protected: self.protected.clone(),
            wake: self.wake.clone(),
        }
    }

    fn new(id: TakeId, origin: Instant, wake: Arc<Notify>) -> Self {
        Self {
            id,
            live: Arc::new(AtomicBool::new(true)),
            protected: Arc::new(AtomicBool::new(false)),
            wake,
            guard: None,
            health: Arc::new(CaptureHealth::new(origin)),
            suppressed_before_open: false,
            history: None,
            skip_history: false,
            capture: None,
            stream: None,
        }
    }
}

struct Probe {
    safety: TakeSafety,
    #[cfg(windows)]
    trigger: Option<crate::platform::windows::TriggerFocus>,
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
struct StandbyConfigure {
    mode: crate::settings::MicWarmMode,
    #[cfg_attr(not(windows), allow(dead_code))]
    audio_mode: crate::settings::MicAudioMode,
    choice: crate::model::MicChoice,
    allowed: bool,
}

/// A finished text whose field lost the focus before the end of the take.
struct Waiting {
    id: TakeId,
    home: TargetToken,
    request: InsertionRequest,
    live: Arc<AtomicBool>,
    until: Instant,
    next: Instant,
    /// Seen back once: written at the next look, so that a window crossed with
    /// Alt+Tab never receives it.
    seen: bool,
    writing: bool,
}

/// Where the last text ended, to put a space before the one that follows it.
struct Spot {
    token: TargetToken,
    last: char,
    /// Length of its last line, in characters.
    chars: usize,
    /// [`TargetProbe::keys_typed`] when it was written.
    keys: u32,
    /// `token` knows the caret after the text, no longer the one before it.
    landed: bool,
}

type LastSpot = Arc<Mutex<Option<Spot>>>;

/// Time left to an application to show the text it was given.
const LANDING: Duration = Duration::from_millis(350);
/// As long as the microphone stays open after a take, and a little more.
const WARM_WATCH: Duration = Duration::from_secs(21);

struct Attempt {
    result: Result<InsertionResult, KeptReason>,
    copied: bool,
    /// Where to write later, if the person comes back.
    later: Option<(TargetToken, InsertionRequest)>,
}

enum Work {
    Target(
        TakeId,
        Result<TargetVerdict, RefusalReason>,
        Option<WatchGuard>,
    ),
    Opened(TakeId, Result<OpenedMic, MicError>),
    MicFree(TakeId),
    Inserted(TakeId, Attempt),
    LateInserted(TakeId, Result<InsertionResult, KeptReason>),
    Copied(Result<(), CopyError>, CopyReply),
    Pinged(Arc<Engine>, bool),
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    StandbyDone,
    Cleaned,
}

struct Collector {
    id: TakeId,
    task: JoinHandle<Result<(), InterruptReason>>,
    rx: mpsc::Receiver<Segment>,
    original: Arc<Engine>,
    refreshed: Arc<Mutex<Option<Arc<Engine>>>>,
}

type Warm = (Option<u64>, Result<Option<Arc<Engine>>, UnavailableReason>);

struct Runtime {
    deps: ControllerDeps,
    overflow: Overflow,
    state: State,
    history: Option<History>,
    stats: Stats,
    state_tx: watch::Sender<UiState>,
    active_level_tx: watch::Sender<Option<Arc<Level>>>,
    wake: Arc<Notify>,
    fast_clear_tx: mpsc::UnboundedSender<(TakeId, Option<String>)>,
    fast_clear_rx: mpsc::UnboundedReceiver<(TakeId, Option<String>)>,
    origin: Instant,
    access: Option<RamblerAccess>,
    engine: Option<Arc<Engine>>,
    /// Last time the service answered on the current connection.
    engine_confirmed: Option<Instant>,
    warm: Option<JoinHandle<Warm>>,
    connect_next: Option<u64>,
    reconfigure: bool,
    reconnect_attempt: usize,
    reconnect_after: Option<Instant>,
    io: Option<TakeIo>,
    collector: Option<Collector>,
    jobs: JoinSet<Work>,
    probe_running: bool,
    probe_next: Option<Probe>,
    #[cfg(windows)]
    trigger: Option<crate::platform::windows::TriggerFocus>,
    #[cfg(windows)]
    pending_trigger: Option<crate::platform::windows::TriggerFocus>,
    #[cfg(windows)]
    keyboard_hook: Option<Arc<crate::platform::windows::keyboard::KeyboardHook>>,
    #[cfg(target_os = "linux")]
    linux_keyboard_hook: Option<Arc<crate::platform::linux::keyboard::LinuxKeyboardHook>>,
    #[cfg(target_os = "macos")]
    mac_keyboard_hook: Option<Arc<crate::platform::macos::keyboard::MacKeyboardHook>>,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    standby_running: bool,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    standby_next: Option<StandbyConfigure>,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    standby_disarmed_by_protected: bool,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    standby_dirty: bool,
    /// The standby mode the microphone was last given.
    standby_mode: crate::settings::MicWarmMode,
    copy: Option<(TakeId, Arc<AtomicBool>)>,
    waiting: Option<Waiting>,
    spot: LastSpot,
    /// Looks for a password field while the microphone stays open between takes.
    idle_watch: Option<WatchGuard>,
    idle_protected: Arc<AtomicBool>,
    /// Until when the microphone may still be open after the last take.
    warm_until: Option<Instant>,
    /// One write into another application at a time.
    writer: Arc<Mutex<()>>,
    #[cfg(test)]
    test_config: Option<TestConnection>,
}

pub(super) fn spawn(
    deps: ControllerDeps,
    init: ControllerInit,
    profile: Option<(Arc<PersonalRules>, History)>,
    stats: Stats,
) -> ControllerHandle {
    make(
        deps,
        init,
        profile,
        stats,
        #[cfg(test)]
        None,
    )
}

fn make(
    deps: ControllerDeps,
    init: ControllerInit,
    profile: Option<(Arc<PersonalRules>, History)>,
    stats: Stats,
    #[cfg(test)] test_config: Option<TestConnection>,
) -> ControllerHandle {
    let mut state = State::new(init.settings, init.consent, init.access.is_some());
    let history = profile.map(|(rules, history)| {
        state.use_profile(rules);
        history
    });
    let (state_tx, state_rx) = watch::channel(state.ui(Now { mono: 0, unix: 0 }));
    let (level_tx, level_rx) = watch::channel(0.0);
    let (active_level_tx, active_level_rx) = watch::channel::<Option<Arc<Level>>>(None);
    let (stopped_tx, stopped) = watch::channel(false);
    let (tx, rx) = mpsc::channel(COMMAND_CAPACITY);
    let (fast_clear_tx, fast_clear_rx) = mpsc::unbounded_channel();
    let overflow = Overflow::default();

    // Dedicated 60 Hz level pump active ONLY during Phase::Listening.
    // Sleeps completely on `active_level_rx.changed()` when idle.
    tokio::spawn(run_level_pump(active_level_rx, level_tx));

    let mut runtime = Runtime {
        deps,
        overflow: overflow.clone(),
        state,
        history,
        stats,
        state_tx,
        active_level_tx,
        wake: Arc::new(Notify::new()),
        fast_clear_tx,
        fast_clear_rx,
        origin: Instant::now(),
        access: init.access,
        engine: None,
        engine_confirmed: None,
        warm: None,
        connect_next: None,
        reconfigure: false,
        reconnect_attempt: 0,
        reconnect_after: None,
        io: None,
        collector: None,
        jobs: JoinSet::new(),
        probe_running: false,
        probe_next: None,
        #[cfg(windows)]
        trigger: None,
        #[cfg(windows)]
        pending_trigger: None,
        #[cfg(windows)]
        keyboard_hook: None,
        #[cfg(target_os = "linux")]
        linux_keyboard_hook: None,
        #[cfg(target_os = "macos")]
        mac_keyboard_hook: None,
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        standby_running: false,
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        standby_next: None,
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        standby_disarmed_by_protected: false,
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        standby_dirty: false,
        standby_mode: crate::settings::MicWarmMode::OnDemand,
        copy: None,
        waiting: None,
        spot: LastSpot::default(),
        idle_watch: None,
        idle_protected: Arc::default(),
        warm_until: None,
        writer: Arc::default(),
        #[cfg(test)]
        test_config,
    };
    let overflow_for_actor = overflow.clone();
    tokio::spawn(async move {
        runtime
            .run(Commands {
                rx,
                overflow: overflow_for_actor,
            })
            .await;
        // Every guard the runtime owns is gone by the time `shutdown` returns.
        drop(runtime);
        stopped_tx.send_replace(true);
    });
    ControllerHandle {
        inbox: Inbox { tx, overflow },
        state_rx,
        level_rx,
        stopped,
    }
}

async fn run_level_pump(
    mut active_rx: watch::Receiver<Option<Arc<Level>>>,
    level_tx: watch::Sender<f32>,
) {
    loop {
        let meter = active_rx.borrow_and_update().clone();
        match meter {
            None => {
                level_tx.send_if_modified(|current| {
                    if *current == 0.0 {
                        false
                    } else {
                        *current = 0.0;
                        true
                    }
                });
                if active_rx.changed().await.is_err() {
                    break;
                }
            }
            Some(meter) => {
                let mut tick = interval(LEVEL_PERIOD);
                tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
                loop {
                    tokio::select! {
                        biased;
                        changed = active_rx.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            break;
                        }
                        _ = tick.tick() => {
                            let peak = meter.take_peak();
                            level_tx.send_if_modified(|current| {
                                if (*current - peak).abs() < f32::EPSILON {
                                    false
                                } else {
                                    *current = peak;
                                    true
                                }
                            });
                        }
                    }
                }
            }
        }
    }
}

impl Runtime {
    fn now(&self) -> Now {
        Now {
            mono: self.origin.elapsed().as_millis() as u64,
            unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        }
    }

    fn transport_config(&self) -> Option<TransportConfig> {
        let config = self.access.as_ref().map(RamblerAccess::transport_config);
        #[cfg(test)]
        let config = config.map(|config| {
            self.test_config
                .as_ref()
                .map_or(config, |test| test.config.clone())
        });
        config
    }

    fn next_wake(&self) -> Option<Instant> {
        if self.state.has_take() || self.io.is_some() {
            let watchdog = Instant::now() + ACTIVE_WATCHDOG;
            let draft = self
                .state
                .earliest_draft_expiry_mono()
                .map(|ms| self.origin + Duration::from_millis(ms));
            return Some(draft.map_or(watchdog, |d| d.min(watchdog)));
        }
        self.state
            .earliest_draft_expiry_mono()
            .map(|ms| self.origin + Duration::from_millis(ms))
    }

    async fn run(&mut self, mut commands: Commands) {
        self.apply(Input::Retry);
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        self.sync_standby();
        self.publish();
        loop {
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            self.watch_idle();
            let next_wake = self.next_wake();
            let waiting_next = self.waiting_next();
            let can_watch_engine =
                self.engine.is_some() && self.io.is_none() && self.collector.is_none();
            tokio::select! {
                biased;
                command = commands.next() => match command {
                    Some(Command::Input(Input::Shutdown)) | None => break,
                    Some(Command::Input(input)) => {
                        // Stop must check frame arrival before treating release as EOF.
                        if matches!(input, Input::Hotkey(_) | Input::Finish(_)) {
                            self.inspect();
                        }
                        if matches!(
                            input,
                            Input::Retry
                                | Input::Consent(true)
                                | Input::System(
                                    SystemEvent::Resumed | SystemEvent::SessionUnlocked
                                )
                        ) {
                            self.reconnect_attempt = 0;
                            self.reconnect_after = None;
                        }
                        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
                        let standby_action = match &input {
                            Input::Settings(_) | Input::Retry => Some(false),
                            Input::Consent(false)
                            | Input::System(
                                SystemEvent::SessionLocked | SystemEvent::Suspending,
                            ) => Some(true),
                            Input::Consent(true)
                            | Input::System(
                                SystemEvent::SessionUnlocked | SystemEvent::Resumed,
                            ) => Some(false),
                            _ => None,
                        };
                        self.apply(input);
                        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
                        if let Some(disarm) = standby_action {
                            if disarm {
                                self.disarm_standby_now();
                            } else {
                                self.standby_disarmed_by_protected = false;
                                self.sync_standby();
                            }
                        }
                    }
                    #[cfg(windows)]
                    Some(Command::WindowsPress(trigger)) => {
                        self.inspect();
                        if self.state.is_finalizing_or_inserting() {
                            if !self.state.has_pending_start() {
                                self.pending_trigger = Some(trigger);
                            }
                            self.apply(Input::Hotkey(crate::model::KeyEdge::Pressed));
                        } else {
                            self.trigger = Some(trigger);
                            self.apply(Input::Hotkey(crate::model::KeyEdge::Pressed));
                            self.trigger = None;
                        }
                    }
                    #[cfg(windows)]
                    Some(Command::SetKeyboardHook(hook)) => {
                        self.keyboard_hook = Some(hook);
                    }
                    #[cfg(target_os = "linux")]
                    Some(Command::SetLinuxKeyboardHook(hook)) => {
                        self.linux_keyboard_hook = Some(hook);
                    }
                    #[cfg(target_os = "macos")]
                    Some(Command::SetMacKeyboardHook(hook)) => {
                        self.mac_keyboard_hook = Some(hook);
                    }
                    Some(Command::Access(access)) => {
                        self.reconnect_attempt = 0;
                        self.reconnect_after = None;
                        self.access = access;
                        self.apply(Input::Access(self.access.is_some()));
                        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
                        if self.state.standby_allowed() {
                            self.standby_disarmed_by_protected = false;
                            self.sync_standby();
                        } else {
                            self.disarm_standby_now();
                        }
                    }
                    Some(Command::Draft(reply)) => {
                        self.inspect();
                        let _ = reply.send(self.state.draft());
                    }
                    Some(Command::Recent(reply)) => {
                        self.inspect();
                        let _ = reply.send(self.state.recent_drafts());
                    }
                    Some(Command::Stats(reply)) => {
                        let _ = reply.send(self.stats.view());
                    }
                    Some(Command::Activity(reply)) => {
                        let _ = reply.send(self.stats.activity());
                    }
                    Some(Command::KnownApps(reply)) => {
                        let _ = reply.send(self.stats.known_apps());
                    }
                    Some(Command::Clear(id, reply)) => {
                        self.apply(Input::ClearDraft(id));
                        self.publish();
                        let _ = reply.send(self.state_tx.borrow().clone());
                    }
                    Some(Command::StartInSambler(reply)) => {
                        self.apply(Input::StartInternal);
                        self.publish();
                        let _ = reply.send(self.state_tx.borrow().clone());
                    }
                    Some(Command::Copy(id, reply)) => {
                        self.inspect();
                        self.copy(id, reply);
                    }
                },
                Some((id, app_id)) = self.fast_clear_rx.recv() => {
                    self.apply(Input::ProtectionCleared(id, app_id));
                },
                _ = self.wake.notified() => self.inspect(),
                _ = sleep_until_opt(next_wake), if next_wake.is_some() => self.inspect(),
                _ = sleep_until_opt(waiting_next), if waiting_next.is_some() => {
                    self.check_waiting();
                },
                _ = sleep_until_opt(self.warm_until), if self.warm_until.is_some() => {
                    self.warm_until = None;
                },
                _ = sleep_until_opt(self.reconnect_after), if self.reconnect_after.is_some() => {
                    self.reconnect_after = None;
                    if self.state.can_auto_retry_connection() {
                        self.apply(Input::Retry);
                    }
                },
                _ = wait_engine_closed(self.engine.as_ref()), if can_watch_engine => {
                    if let Some(dead) = self.engine.take() {
                        self.jobs.spawn(async move {
                            let _ = dead.close().await;
                            Work::Cleaned
                        });
                    }
                    self.apply(Input::ConnectionLost);
                },
                result = join(&mut self.warm) => {
                    self.warm = None;
                    self.warmed(result);
                },
                Some(result) = self.jobs.join_next(), if !self.jobs.is_empty() => {
                    if let Ok(work) = result { self.work(work); }
                },
                event = next_segment(&mut self.collector) => match event {
                    CollectEvent::Segment(id, segment) => {
                        self.apply(Input::Delivered(id, segment));
                    }
                    CollectEvent::Finished(id, result) => self.collected(id, result),
                },
            }
            if self.io.is_some() {
                self.check_async_faults();
            }
            self.publish();
        }
        commands.close();
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        self.disarm_standby_now();
        self.apply(Input::Shutdown);
        self.publish();
        let _ = self.active_level_tx.send(None);
        if let Some(warm) = self.warm.take() {
            warm.abort();
            let _ = warm.await;
        }
        // Join all blocking workers, including driver opens that could not be
        // cancelled. A stale returned stream is explicitly aborted and joined.
        let deadline = Instant::now() + SHUTDOWN_JOBS_WAIT;
        while let Ok(Some(result)) = timeout_at(deadline, self.jobs.join_next()).await {
            if let Ok(work) = result {
                self.work(work);
            }
        }
        self.jobs.detach_all();
        #[cfg(windows)]
        let _ =
            tokio::task::spawn_blocking(crate::platform::windows::clipboard::flush_pending_restore)
                .await;
        #[cfg(target_os = "macos")]
        {
            let inserter = self.deps.inserter.clone();
            let flush = tokio::task::spawn_blocking(move || {
                if let Some(mac_inserter) =
                    (&*inserter as &dyn Any).downcast_ref::<crate::platform::macos::MacInserter>()
                {
                    mac_inserter.flush_pending_restore();
                }
            });
            let _ = timeout(SHUTDOWN_CLOSE_WAIT, flush).await;
        }
        if let Some(engine) = self.engine.take() {
            let _ = timeout(SHUTDOWN_CLOSE_WAIT, engine.close()).await;
        }
        if let Some(history) = self.history.take() {
            // A FIFO status request is also a barrier for completed takes.
            let drained = tokio::task::spawn_blocking(move || history.status());
            let _ = timeout(SHUTDOWN_CLOSE_WAIT, drained).await;
        }
        let _ = timeout(SHUTDOWN_CLOSE_WAIT, self.stats.close()).await;
    }

    fn publish(&self) {
        let ui = self.state.ui(self.now());
        let active_meter = if ui.phase == Phase::Listening {
            self.io.as_ref().map(|io| io.health.level())
        } else {
            None
        };
        self.state_tx.send_if_modified(|current| {
            if *current == ui {
                false
            } else {
                *current = ui;
                true
            }
        });
        self.active_level_tx.send_if_modified(|current| {
            let same = match (current.as_ref(), active_meter.as_ref()) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            };
            if same {
                false
            } else {
                *current = active_meter;
                true
            }
        });
    }

    fn check_async_faults(&mut self) {
        // Protected focus is latched synchronously, not queued behind
        // completed text where it could lose the insertion race.
        if let Some(id) = self
            .io
            .as_ref()
            .filter(|io| io.protected.load(Ordering::Acquire))
            .map(|io| io.id)
        {
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            self.disarm_for_protected_focus();
            self.apply(Input::TargetChanged(id, TargetChange::Protected));
        }
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if self.idle_protected.swap(false, Ordering::AcqRel)
            && self.idle_watch.is_some()
            && self.io.is_none()
        {
            self.disarm_for_protected_focus();
        }
        if let Some(io) = &self.io
            && let Some(reason) = io.health.failure()
        {
            self.apply(Input::MicFault(io.id, reason));
        }
    }

    fn inspect(&mut self) {
        self.check_async_faults();
        self.apply(Input::Tick {
            last_frame: self.io.as_ref().and_then(|io| io.health.last_frame()),
        });
    }

    fn apply(&mut self, input: Input) {
        let effects = self.state.step(input, self.now());
        if let Some((id, live)) = &self.copy
            && !self.state.has_draft(*id)
        {
            live.store(false, Ordering::Release);
        }
        // Cleared, expired, cancelled, or the session was locked.
        let over = self
            .waiting
            .as_ref()
            .is_some_and(|waiting| !self.state.has_draft(waiting.id));
        if over {
            self.forget_waiting();
        }
        for effect in effects {
            self.effect(effect);
        }
        #[cfg(windows)]
        if !self.state.has_pending_start() {
            self.pending_trigger = None;
        }
        if over {
            self.apply(Input::WaitingOver);
        }
    }

    /// Keep [`Self::idle_watch`] exactly while the microphone may be open
    /// without a take: a take has a watch of its own.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn watch_idle(&mut self) {
        use crate::settings::MicWarmMode;
        let open = self.io.is_none()
            && !self.state.has_take()
            && self.state.standby_allowed()
            && !self.standby_disarmed_by_protected
            && match self.standby_mode {
                MicWarmMode::OnDemand => false,
                MicWarmMode::WarmAfterUse => self.warm_until.is_some(),
                MicWarmMode::PreRoll => true,
            };
        if open == self.idle_watch.is_some() {
            return;
        }
        if open {
            self.idle_protected = Arc::default();
            let (protected, wake) = (self.idle_protected.clone(), self.wake.clone());
            self.idle_watch = Some(self.deps.target.watch_idle(Box::new(move || {
                protected.store(true, Ordering::Release);
                wake.notify_one();
            })));
        } else {
            let watch = self.idle_watch.take();
            self.drop_watch(watch);
        }
    }

    /// Note where a written text ends, once the application shows it.
    fn find_landing(&mut self, result: &Result<InsertionResult, KeptReason>) {
        if !matches!(
            result,
            Ok(InsertionResult::Attempted {
                outcome: InsertOutcome::Delivered,
                ..
            })
        ) {
            return;
        }
        let (target, spot) = (self.deps.target.clone(), self.spot.clone());
        self.jobs.spawn_blocking(move || {
            std::thread::sleep(LANDING);
            let lock = || spot.lock().unwrap_or_else(|e| e.into_inner());
            let written = lock()
                .as_ref()
                .filter(|spot| !spot.landed)
                .map(|spot| (spot.token.clone(), spot.chars, spot.keys));
            if let Some((written, chars, keys)) = written {
                let landed = target
                    .landed(&written, chars)
                    .filter(|_| target.keys_typed() == keys);
                let mut spot = lock();
                // Another text may have been written meanwhile.
                spot.take_if(|spot| {
                    let same = Arc::ptr_eq(&spot.token.0, &written.0);
                    if same && let Some(token) = &landed {
                        spot.token = token.clone();
                        spot.landed = true;
                    }
                    same && landed.is_none()
                });
            }
            Work::Cleaned
        });
    }

    fn forget_waiting(&mut self) {
        if let Some(waiting) = self.waiting.take() {
            waiting.live.store(false, Ordering::Release);
        }
    }

    /// Only between takes: the text of an earlier one must not land in the
    /// middle of the next.
    fn waiting_next(&self) -> Option<Instant> {
        self.waiting
            .as_ref()
            .filter(|waiting| !waiting.writing && !self.state.has_take() && self.io.is_none())
            .map(|waiting| waiting.next)
    }

    fn check_waiting(&mut self) {
        let now = Instant::now();
        let Some(waiting) = &mut self.waiting else {
            return;
        };
        if now >= waiting.until {
            self.forget_waiting();
            self.apply(Input::WaitingOver);
            return;
        }
        waiting.next = now + WAIT_POLL;
        let back = self.deps.target.is_back(&waiting.home);
        if !std::mem::replace(&mut waiting.seen, back) || !back {
            return;
        }
        waiting.writing = true;
        let id = waiting.id;
        let request = waiting.request.clone();
        let safety = TakeSafety {
            id,
            live: waiting.live.clone(),
            protected: Arc::default(),
            wake: self.wake.clone(),
        };
        let target = self.deps.target.clone();
        let inserter = self.deps.inserter.clone();
        let writer = self.writer.clone();
        let spot = self.spot.clone();
        let until = waiting.until;
        self.jobs.spawn_blocking(move || {
            let _writing = writer.lock().unwrap_or_else(|e| e.into_inner());
            if let InsertionPlan::Original(field) = &request.plan
                && let Err(change) = target.resume(&field.token)
            {
                return Work::LateInserted(id, Err(KeptReason::TargetChanged { change }));
            }
            if Instant::now() >= until {
                // The next look gives it up.
                return Work::LateInserted(
                    id,
                    Err(KeptReason::TargetChanged {
                        change: TargetChange::FocusMoved,
                    }),
                );
            }
            let attempt = insert_at_end(&safety, &*target, &*inserter, &spot, request, true);
            Work::LateInserted(id, attempt.0)
        });
    }

    fn late_inserted(&mut self, id: TakeId, result: Result<InsertionResult, KeptReason>) {
        let Some(waiting) = self.waiting.as_mut().filter(|waiting| waiting.id == id) else {
            return;
        };
        let outcome = match result {
            Ok(InsertionResult::Attempted { outcome, .. }) => match outcome {
                InsertOutcome::Delivered => Some(TakeOutcome::Inserted),
                InsertOutcome::Partial => Some(TakeOutcome::InsertedPartially),
                InsertOutcome::CopiedToClipboard => Some(TakeOutcome::CopiedToClipboard),
                InsertOutcome::NotWritten {
                    reason: NotWrittenReason::TargetChanged | NotWrittenReason::ModifiersHeld,
                } => {
                    waiting.retry();
                    return;
                }
                InsertOutcome::NotWritten { .. } => None,
            },
            // Never insist near a password field, nor after the person.
            Err(KeptReason::TargetChanged {
                change:
                    TargetChange::Protected | TargetChange::SelectionChanged | TargetChange::WindowGone,
            }) => None,
            Err(_) => {
                waiting.retry();
                return;
            }
            Ok(InsertionResult::Unrenderable(_)) => None,
        };
        // Before forgetting it: a draft cleared meanwhile says nothing.
        self.waiting = None;
        self.apply(outcome.map_or(Input::WaitingOver, |outcome| {
            Input::LateInsertion(id, outcome)
        }));
    }

    fn take_io(&mut self, id: TakeId) -> &mut TakeIo {
        let wake = self.wake.clone();
        self.io.get_or_insert_with(|| {
            let io = TakeIo::new(id, self.origin, wake);
            self.overflow
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .active = Some(io.safety());
            io
        })
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn sync_standby(&mut self) {
        let (mode, audio_mode, choice, allowed) = self.state.standby_config();
        if (self.io.is_some() || self.state.has_mic_owner())
            && allowed
            && mode != crate::settings::MicWarmMode::OnDemand
        {
            // Never open a second concurrent standby stream while a
            // take owns or is releasing the microphone; re-sync once idle.
            if mode != self.standby_mode {
                // The mode given up must not go on after this take.
                self.disarm_standby_now();
                self.standby_mode = mode;
            }
            self.standby_dirty = true;
            return;
        }
        self.standby_dirty = false;
        self.standby_mode = mode;
        if !allowed {
            // Immediately clear `allowed` and signal any standby worker without
            // waiting on an earlier blocking configure task.
            self.disarm_standby_now();
        }
        self.schedule_standby(StandbyConfigure {
            mode,
            audio_mode,
            choice,
            allowed,
        });
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn maybe_flush_deferred_standby(&mut self) {
        if self.standby_dirty
            && !self.standby_disarmed_by_protected
            && self.io.is_none()
            && !self.state.has_mic_owner()
        {
            self.sync_standby();
        }
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn disarm_standby_now(&mut self) {
        self.standby_dirty = false;
        self.standby_next = None;
        #[cfg(windows)]
        if let Some(wasapi) = (&*self.deps.microphone as &dyn Any)
            .downcast_ref::<crate::platform::windows::WasapiMicrophone>()
        {
            // Non-blocking: clears `allowed`, bumps disarm_epoch, signals worker.
            wasapi.disarm_standby();
        }
        #[cfg(target_os = "linux")]
        if let Some(linux_mic) = (&*self.deps.microphone as &dyn Any)
            .downcast_ref::<crate::platform::linux::LinuxMicrophone>()
        {
            linux_mic.disarm_standby();
        }
        #[cfg(target_os = "macos")]
        if let Some(mac_mic) = (&*self.deps.microphone as &dyn Any)
            .downcast_ref::<crate::platform::macos::MacMicrophone>()
        {
            mac_mic.disarm_standby();
        }
    }

    /// A password field has the focus: stop any standby capture and forget the
    /// held shortcut.
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn disarm_for_protected_focus(&mut self) {
        self.standby_disarmed_by_protected = true;
        self.disarm_standby_now();
        #[cfg(windows)]
        if let Some(hook) = &self.keyboard_hook {
            hook.reset_keys();
        }
        #[cfg(target_os = "linux")]
        if let Some(hook) = &self.linux_keyboard_hook {
            hook.reset_keys();
        }
        #[cfg(target_os = "macos")]
        if let Some(hook) = &self.mac_keyboard_hook {
            hook.reset_keys();
        }
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn schedule_standby(&mut self, cfg: StandbyConfigure) {
        self.standby_next = Some(cfg);
        self.standby_if_idle();
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn standby_if_idle(&mut self) {
        if self.standby_running {
            return;
        }
        let Some(cfg) = self.standby_next.take() else {
            return;
        };
        let microphone = self.deps.microphone.clone();
        #[cfg(windows)]
        let supported = (&*microphone as &dyn Any)
            .downcast_ref::<crate::platform::windows::WasapiMicrophone>()
            .is_some();
        #[cfg(target_os = "linux")]
        let supported = (&*microphone as &dyn Any)
            .downcast_ref::<crate::platform::linux::LinuxMicrophone>()
            .is_some();
        #[cfg(target_os = "macos")]
        let supported = (&*microphone as &dyn Any)
            .downcast_ref::<crate::platform::macos::MacMicrophone>()
            .is_some();
        if !supported {
            return;
        }
        self.standby_running = true;
        self.jobs.spawn_blocking(move || {
            #[cfg(windows)]
            if let Some(wasapi) = (&*microphone as &dyn Any)
                .downcast_ref::<crate::platform::windows::WasapiMicrophone>()
            {
                wasapi.configure_standby(
                    cfg.mode.into(),
                    cfg.audio_mode.into(),
                    cfg.choice,
                    cfg.allowed,
                );
            }
            #[cfg(target_os = "linux")]
            if let Some(linux_mic) =
                (&*microphone as &dyn Any).downcast_ref::<crate::platform::linux::LinuxMicrophone>()
            {
                linux_mic.configure_standby(cfg.mode, cfg.choice, cfg.allowed);
            }
            #[cfg(target_os = "macos")]
            if let Some(mac_mic) =
                (&*microphone as &dyn Any).downcast_ref::<crate::platform::macos::MacMicrophone>()
            {
                mac_mic.configure_standby(cfg.mode, cfg.choice, cfg.allowed);
            }
            Work::StandbyDone
        });
    }

    fn effect(&mut self, effect: Effect) {
        match effect {
            Effect::Reconfigure(epoch) => {
                self.reconnect_after = None;
                self.connect_next = epoch;
                self.reconfigure = true;
                self.warm_if_idle();
            }
            Effect::CheckConnection => {
                if let Some(engine) = self.engine.clone() {
                    self.jobs.spawn(async move {
                        let alive = engine.ping(PING_TIMEOUT).await.is_ok();
                        Work::Pinged(engine, alive)
                    });
                } else {
                    self.apply(Input::ConnectionLost);
                }
            }
            Effect::Probe(take) => {
                // The text of an earlier take must not land in the middle of
                // this one, not even if it is being written right now.
                self.forget_waiting();
                #[cfg(windows)]
                let trigger = self.trigger.take().or_else(|| self.pending_trigger.take());
                let safety = self.take_io(take).safety();
                self.probe_next = Some(Probe {
                    safety,
                    #[cfg(windows)]
                    trigger,
                });
                self.probe_if_idle();
            }
            Effect::Open { take, mic } => {
                let io = self.take_io(take);
                let (health, live) = (io.health.clone(), io.live.clone());
                let microphone = self.deps.microphone.clone();
                #[cfg(target_os = "macos")]
                if (&*microphone as &dyn Any).is::<crate::platform::macos::MacMicrophone>()
                    && crate::platform::macos::microphone::microphone_permission()
                        == crate::ipc::MicrophonePermission::NotDetermined
                {
                    self.apply(Input::PermissionPending(take));
                }
                self.jobs.spawn_blocking(move || {
                    #[cfg(windows)]
                    let opened = if let Some(wasapi) = (&*microphone as &dyn Any)
                        .downcast_ref::<crate::platform::windows::WasapiMicrophone>(
                    ) {
                        rambler::open_with_wasapi(wasapi, &mic, health, live)
                    } else {
                        rambler::open(&*microphone, &mic, health, live)
                    };
                    #[cfg(target_os = "linux")]
                    let opened = if let Some(linux_mic) = (&*microphone as &dyn Any)
                        .downcast_ref::<crate::platform::linux::LinuxMicrophone>(
                    ) {
                        rambler::open_with_linux_mic(linux_mic, &mic, health, live)
                    } else {
                        rambler::open(&*microphone, &mic, health, live)
                    };
                    #[cfg(target_os = "macos")]
                    let opened = if let Some(mac_mic) = (&*microphone as &dyn Any)
                        .downcast_ref::<crate::platform::macos::MacMicrophone>(
                    ) {
                        rambler::open_with_mac_mic(mac_mic, &mic, health, live)
                    } else {
                        rambler::open(&*microphone, &mic, health, live)
                    };
                    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
                    let opened = rambler::open(&*microphone, &mic, health, live);
                    Work::Opened(take, opened)
                });
            }
            Effect::Collect {
                take,
                language,
                hints,
            } => {
                // Only looked at: a take that is cancelled, interrupted or empty
                // must leave the choice to the next one.
                let skip_history = self.history.as_ref().is_some_and(History::peek_skip_next);
                let ticket = self
                    .history
                    .as_ref()
                    .filter(|_| !skip_history)
                    .and_then(History::authorize);
                let io = self.io.as_mut().unwrap();
                debug_assert_eq!(io.id, take);
                io.history = ticket;
                io.skip_history = skip_history;
                let (rate, input) = io.capture.take().unwrap();
                let live = io.live.clone();
                let (Some(engine), Some(access), Some(config)) = (
                    self.engine.clone(),
                    self.access.clone(),
                    self.transport_config(),
                ) else {
                    self.apply(Input::Collection(take, Err(InterruptReason::Network)));
                    return;
                };
                let refreshed = Arc::new(Mutex::new(None));
                let (tx, rx) = mpsc::channel(SEGMENT_CAPACITY);
                self.collector = Some(Collector {
                    id: take,
                    original: engine.clone(),
                    refreshed: refreshed.clone(),
                    task: tokio::spawn(while_live(
                        live,
                        rambler::collect(
                            engine,
                            config,
                            self.engine_confirmed,
                            refreshed,
                            access,
                            language,
                            hints,
                            rate,
                            input,
                            tx,
                            #[cfg(test)]
                            self.test_config
                                .as_ref()
                                .and_then(|test| test.segment_budget),
                        ),
                    )),
                    rx,
                });
            }
            Effect::Stop(id) => {
                let mut newly_suppressed = false;
                let mut stream_to_stop = None;
                if let Some(io) = &mut self.io {
                    debug_assert_eq!(io.id, id);
                    if !io.suppressed_before_open && io.health.stop_before_first_frame() {
                        io.suppressed_before_open = true;
                        newly_suppressed = true;
                    }
                    if let Some(stream) = io.stream.take() {
                        stream_to_stop = Some((stream, io.suppressed_before_open));
                    }
                }
                if let Some((stream, suppressed)) = stream_to_stop {
                    self.jobs.spawn_blocking(move || {
                        if suppressed {
                            // Zero frames were accepted before release; abort
                            // immediately to skip WASAPI's 100 ms TAIL_GRACE.
                            stream.abort();
                        } else {
                            // The sink rechecks permission while finalizing PCM.
                            stream.stop();
                        }
                        Work::MicFree(id)
                    });
                }
                if newly_suppressed {
                    self.apply(Input::SuppressedBeforeOpen(id));
                }
            }
            Effect::Retire(id) => self.retire(id),
            Effect::Completed(completion) => {
                if let Some(io) = &mut self.io
                    && io.id == completion.id
                    && io.live.load(Ordering::Acquire)
                {
                    self.stats.record(
                        completion.words,
                        completion.listening_ms,
                        completion.delivered_app,
                    );
                    if io.skip_history
                        && let Some(history) = &self.history
                    {
                        history.consume_skip_next();
                    }
                    if let (Some(history), Some(ticket), Some(take)) =
                        (&self.history, io.history.take(), completion.archive)
                    {
                        history.archive(ticket, take);
                    }
                    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
                    if self.standby_disarmed_by_protected {
                        self.standby_disarmed_by_protected = false;
                        self.sync_standby();
                    }
                }
            }
            Effect::Insert(id, request) => {
                // Stop the target watch before insertion so `sambler-target-watch`
                // does not contend with `insert_at_end` on `sambler-uia-mta`.
                let guard = self.io.as_mut().and_then(|io| io.guard.take());
                self.drop_watch(guard);
                let safety = self.io.as_ref().unwrap().safety();
                let target = self.deps.target.clone();
                let inserter = self.deps.inserter.clone();
                let clipboard = self.deps.clipboard.clone();
                let writer = self.writer.clone();
                let spot = self.spot.clone();
                self.jobs.spawn_blocking(move || {
                    let _writing = writer.lock().unwrap_or_else(|e| e.into_inner());
                    Work::Inserted(
                        id,
                        insert_or_keep(&safety, &*target, &*inserter, &*clipboard, &spot, request),
                    )
                });
            }
        }
    }

    fn adopt_refreshed_engine(
        &mut self,
        original: Arc<Engine>,
        refreshed: Arc<Mutex<Option<Arc<Engine>>>>,
    ) {
        if let Some(fresh) = refreshed.lock().unwrap_or_else(|e| e.into_inner()).take() {
            if self.access.is_some()
                && self
                    .engine
                    .as_ref()
                    .is_some_and(|cur| Arc::ptr_eq(cur, &original))
            {
                self.engine = Some(fresh);
                self.engine_confirmed = None;
            } else {
                self.jobs.spawn(async move {
                    let _ = fresh.close().await;
                    Work::Cleaned
                });
            }
        }
    }

    fn confirm_engine(&mut self, checked: &Arc<Engine>) {
        if self
            .engine
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, checked))
        {
            self.engine_confirmed = Some(Instant::now());
        }
    }

    fn retire(&mut self, id: TakeId) {
        if self
            .probe_next
            .as_ref()
            .is_some_and(|probe| probe.safety.id == id)
        {
            self.probe_next = None;
        }
        if let Some(io) = self.io.take() {
            debug_assert_eq!(io.id, id);
            io.safety().revoke();
            self.overflow
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .active = None;
            self.drop_watch(io.guard);
            drop(io.capture);
            if let Some(stream) = io.stream {
                self.abort(id, stream);
            }
        }
        if let Some(collector) = self.collector.take() {
            debug_assert_eq!(collector.id, id);
            collector.task.abort();
            let original = collector.original;
            let refreshed = collector.refreshed;
            self.adopt_refreshed_engine(original, refreshed);
            self.jobs.spawn(async move {
                let _ = collector.task.await;
                Work::Cleaned
            });
        }
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        self.maybe_flush_deferred_standby();
    }

    fn abort(&mut self, id: TakeId, stream: Box<dyn crate::ports::MicStream>) {
        self.jobs.spawn_blocking(move || {
            stream.abort();
            Work::MicFree(id)
        });
    }

    fn drop_watch(&mut self, guard: Option<WatchGuard>) {
        if let Some(guard) = guard {
            self.jobs.spawn_blocking(move || {
                drop(guard);
                Work::Cleaned
            });
        }
    }

    fn probe_if_idle(&mut self) {
        if self.probe_running {
            return;
        }
        let Some(probe) = self.probe_next.take() else {
            return;
        };
        self.probe_running = true;
        let target = self.deps.target.clone();
        let fast_clear_tx = self.fast_clear_tx.clone();
        #[cfg(windows)]
        if let Some(home) = probe.trigger.and_then(|trigger| trigger.home()) {
            self.apply(Input::Home(probe.safety.id, home));
        }
        self.jobs.spawn_blocking(move || {
            let current = || {
                #[cfg(windows)]
                {
                    probe.trigger.is_none_or(|trigger| trigger.still_focused())
                }
                #[cfg(not(windows))]
                {
                    true
                }
            };
            #[cfg(windows)]
            let uia =
                (&*target as &dyn Any).downcast_ref::<crate::platform::windows::UiaTargetProbe>();
            #[cfg(windows)]
            let mut early_guard: Option<WatchGuard> = None;
            #[cfg(windows)]
            if let Some(uia) = uia
                && probe.safety.live.load(Ordering::Acquire)
            {
                use crate::platform::windows::target::FastProtection;
                match uia.probe_protection_fast() {
                    FastProtection::Protected => {
                        return Work::Target(probe.safety.id, Ok(TargetVerdict::Protected), None);
                    }
                    FastProtection::Clear => {
                        if probe.safety.live.load(Ordering::Acquire) && current() {
                            // Install protection-only watch BEFORE signaling
                            // ProtectionCleared so there is zero unguarded
                            // privacy window while full qualification runs.
                            let safety = probe.safety.clone();
                            early_guard = Some(uia.watch_protection_only(Box::new(move || {
                                safety.on_target_change(TargetChange::Protected);
                            })));
                            if uia.probe_protection_fast() == FastProtection::Protected {
                                probe.safety.on_target_change(TargetChange::Protected);
                                drop(early_guard);
                                return Work::Target(
                                    probe.safety.id,
                                    Ok(TargetVerdict::Protected),
                                    None,
                                );
                            }
                            if probe.safety.live.load(Ordering::Acquire) && current() {
                                let app_id = probe
                                    .trigger
                                    .and_then(crate::platform::windows::TriggerFocus::app_id);
                                let _ = fast_clear_tx.send((probe.safety.id, app_id));
                            }
                        }
                    }
                    FastProtection::Uncertain => {}
                }
            }
            let _ = &fast_clear_tx;

            let verdict = capture_in_trigger_focus(&*target, || {
                probe.safety.live.load(Ordering::Acquire) && current()
            });
            #[cfg(windows)]
            let verdict = match (probe.trigger, verdict) {
                (Some(trigger), Ok(TargetVerdict::Eligible { ref token, .. }))
                    if !trigger.identifies(token) =>
                {
                    Err(displaced_trigger())
                }
                (_, verdict) => verdict,
            };
            // The person moved on before the field was fully examined, but it
            // was seen not to be a password and the watch has run since: go on
            // recording, and find the field again at the end.
            #[cfg(windows)]
            let verdict = match verdict {
                Err(RefusalReason::UncertainTarget { reason }) if early_guard.is_some() => {
                    Ok(TargetVerdict::Uncertain { reason })
                }
                verdict => verdict,
            };
            let guard = if !probe.safety.live.load(Ordering::Acquire) {
                None
            } else {
                match &verdict {
                    Ok(TargetVerdict::Eligible { token, .. }) => {
                        let guard = probe.safety.watch_target(&*target, token);
                        // Fast protection recheck instead of a redundant full COM
                        // revalidation immediately after `capture()` just succeeded.
                        #[cfg(windows)]
                        if let Some(uia) = uia {
                            use crate::platform::windows::target::FastProtection;
                            if uia.probe_protection_fast() == FastProtection::Protected {
                                probe.safety.on_target_change(TargetChange::Protected);
                            }
                        } else if let Err(change) =
                            crate::platform::windows::revalidate_after_install(&*target, token)
                        {
                            probe.safety.on_target_change(change);
                        }
                        #[cfg(not(windows))]
                        if let Err(change) = target.revalidate(token) {
                            probe.safety.on_target_change(change);
                        }
                        Some(guard)
                    }
                    #[cfg(windows)]
                    Ok(TargetVerdict::Uncertain { .. } | TargetVerdict::Sambler) => {
                        if let Some(uia) = uia {
                            use crate::platform::windows::target::FastProtection;
                            let guard = early_guard.take().unwrap_or_else(|| {
                                let safety = probe.safety.clone();
                                uia.watch_protection_only(Box::new(move || {
                                    safety.on_target_change(TargetChange::Protected);
                                }))
                            });
                            if uia.probe_protection_fast() == FastProtection::Protected {
                                probe.safety.on_target_change(TargetChange::Protected);
                            }
                            Some(guard)
                        } else {
                            None
                        }
                    }
                    #[cfg(target_os = "linux")]
                    Ok(TargetVerdict::Uncertain { .. } | TargetVerdict::Sambler) => {
                        // Recording goes on without a target: still stop it if a
                        // password field gets the focus.
                        (&*target as &dyn Any)
                            .downcast_ref::<crate::platform::linux::LinuxTargetProbe>()
                            .map(|probe_linux| {
                                let safety = probe.safety.clone();
                                probe_linux.watch_protection_only(Box::new(move || {
                                    safety.on_target_change(TargetChange::Protected);
                                }))
                            })
                    }
                    #[cfg(target_os = "macos")]
                    Ok(TargetVerdict::Uncertain { .. } | TargetVerdict::Sambler) => {
                        // Recording goes on without a target: still stop it if a
                        // password field gets the focus.
                        (&*target as &dyn Any)
                            .downcast_ref::<crate::platform::macos::MacTargetProbe>()
                            .map(|probe_mac| {
                                let safety = probe.safety.clone();
                                probe_mac.watch_protection_only(Box::new(move || {
                                    safety.on_target_change(TargetChange::Protected);
                                }))
                            })
                    }
                    _ => None,
                }
            };
            #[cfg(windows)]
            drop(early_guard);
            Work::Target(probe.safety.id, verdict, guard)
        });
    }

    fn work(&mut self, work: Work) {
        match work {
            Work::Target(id, verdict, guard) => {
                self.probe_running = false;
                if let Some(io) = &mut self.io
                    && id == io.id
                {
                    io.guard = guard;
                    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
                    if matches!(verdict, Ok(TargetVerdict::Protected)) {
                        self.disarm_for_protected_focus();
                    } else if self.standby_disarmed_by_protected
                        && matches!(
                            verdict,
                            Ok(TargetVerdict::Eligible { .. }
                                | TargetVerdict::Uncertain { .. }
                                | TargetVerdict::Sambler)
                        )
                        && !io.protected.load(Ordering::Acquire)
                    {
                        // Re-arm before stream.stop() so WarmAfterUse and PreRoll
                        // resume immediately on the first non-protected take.
                        self.standby_disarmed_by_protected = false;
                        self.sync_standby();
                    }
                    self.check_async_faults();
                    self.apply(Input::Target(id, verdict));
                } else {
                    self.drop_watch(guard);
                }
                self.probe_if_idle();
            }
            Work::Opened(id, result) => match result {
                Ok(OpenedMic {
                    stream,
                    rate,
                    input,
                }) => {
                    if let Some(io) = &mut self.io
                        && id == io.id
                        && io.live.load(Ordering::Acquire)
                    {
                        io.stream = Some(stream);
                        io.capture = Some((rate, input));
                        self.apply(Input::MicOpened(id));
                    } else {
                        self.abort(id, stream);
                    }
                }
                Err(error) => {
                    if self
                        .io
                        .as_ref()
                        .is_some_and(|io| io.id == id && io.live.load(Ordering::Acquire))
                    {
                        self.apply(Input::MicOpenFailed(id, error));
                    }
                    self.apply(Input::MicFree(id));
                    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
                    self.maybe_flush_deferred_standby();
                }
            },
            Work::MicFree(id) => {
                self.warm_until = Some(Instant::now() + WARM_WATCH);
                self.apply(Input::MicFree(id));
                #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
                self.maybe_flush_deferred_standby();
            }
            Work::LateInserted(id, result) => {
                self.find_landing(&result);
                self.late_inserted(id, result);
            }
            Work::Inserted(
                id,
                Attempt {
                    result: outcome,
                    copied,
                    later,
                },
            ) => {
                if self
                    .io
                    .as_ref()
                    .is_some_and(|io| io.id == id && io.live.load(Ordering::Acquire))
                {
                    self.find_landing(&outcome);
                    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
                    if matches!(
                        outcome,
                        Err(KeptReason::TargetChanged {
                            change: TargetChange::Protected,
                        })
                    ) {
                        self.disarm_for_protected_focus();
                    }
                    let fallback = Fallback {
                        copied,
                        waiting: later.is_some(),
                    };
                    // First: a take asked for meanwhile starts right here, and
                    // gives this text up like any other new take.
                    if let Some((home, request)) = later {
                        self.forget_waiting();
                        let now = Instant::now();
                        self.waiting = Some(Waiting {
                            id,
                            home,
                            request,
                            live: Arc::new(AtomicBool::new(true)),
                            until: now + WAIT_FOR_FIELD,
                            next: now + WAIT_POLL,
                            seen: false,
                            writing: false,
                        });
                    }
                    self.apply(Input::Insertion(id, outcome, fallback));
                }
            }
            Work::Copied(result, reply) => {
                self.copy = None;
                let _ = reply.send(result);
            }
            Work::Pinged(checked, alive) => {
                if alive {
                    self.reconnect_attempt = 0;
                    self.reconnect_after = None;
                    self.confirm_engine(&checked);
                } else if self.io.is_none()
                    && self.collector.is_none()
                    && self
                        .engine
                        .as_ref()
                        .is_some_and(|cur| Arc::ptr_eq(cur, &checked))
                {
                    if let Some(dead) = self.engine.take() {
                        self.jobs.spawn(async move {
                            let _ = dead.close().await;
                            Work::Cleaned
                        });
                    }
                    self.reconnect_attempt = 0;
                    self.apply(Input::ConnectionLost);
                }
            }
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            Work::StandbyDone => {
                self.standby_running = false;
                // The job may have been queued before the session locked or a
                // password field took the focus, and have re-armed the standby.
                if !self.state.standby_allowed() || self.standby_disarmed_by_protected {
                    self.disarm_standby_now();
                }
                self.standby_if_idle();
            }
            Work::Cleaned => (),
        }
    }

    fn copy(&mut self, take: Option<TakeId>, reply: CopyReply) {
        if self.copy.is_some() {
            let _ = reply.send(Err(ClipboardError::Busy.into()));
        } else if let Some((id, text)) = self.state.copy_text(take) {
            let clipboard = self.deps.clipboard.clone();
            let live = Arc::new(AtomicBool::new(true));
            self.copy = Some((id, live.clone()));
            self.jobs.spawn_blocking(move || {
                let result = if live.load(Ordering::Acquire) {
                    clipboard
                        .copy_private_while(&text, &live)
                        .map_err(CopyError::from)
                } else {
                    Err(CopyError::NoDraft)
                };
                Work::Copied(result, reply)
            });
        } else {
            let _ = reply.send(Err(CopyError::NoDraft));
        }
    }

    fn collected(&mut self, id: TakeId, result: Result<Result<(), InterruptReason>, JoinError>) {
        if self
            .collector
            .as_ref()
            .is_some_and(|collector| collector.id == id)
        {
            let mut collector = self.collector.take().unwrap();
            self.adopt_refreshed_engine(collector.original, collector.refreshed);
            if matches!(result, Ok(Ok(()))) {
                self.engine_confirmed = Some(Instant::now());
            }
            self.inspect();
            while let Ok(segment) = collector.rx.try_recv() {
                self.apply(Input::Delivered(id, segment));
            }
            self.apply(Input::Collection(
                id,
                result.unwrap_or(Err(InterruptReason::Service)),
            ));
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            if !self.state.standby_allowed() {
                self.disarm_standby_now();
            }
        }
    }

    fn warm_if_idle(&mut self) {
        if !self.reconfigure {
            return;
        }
        self.reconfigure = false;
        // Abort any stale connect attempt immediately instead of waiting on an
        // obsolete DNS/TCP/TLS timeout.
        if let Some(stale) = self.warm.take() {
            stale.abort();
        }
        if let Some(old) = self.engine.take() {
            self.jobs.spawn(async move {
                let _ = old.close().await;
                Work::Cleaned
            });
        }
        let epoch = self.connect_next.take();
        let config = epoch.and_then(|_| self.transport_config());
        let Some(config) = config else {
            return;
        };
        self.warm = Some(tokio::spawn(async move {
            let result = Engine::connect_ready(config)
                .await
                .map(|engine| Some(Arc::new(engine)))
                .map_err(|error| rambler::connection_failure(&error));
            (epoch, result)
        }));
    }

    fn warmed(&mut self, result: Result<Warm, JoinError>) {
        if let Ok((epoch, result)) = result {
            let expected = epoch.filter(|&epoch| self.state.expecting_connection(epoch));
            match result {
                Ok(Some(engine)) => {
                    if let Some(epoch) = expected {
                        self.engine = Some(engine);
                        self.engine_confirmed = Some(Instant::now());
                        self.reconnect_attempt = 0;
                        self.reconnect_after = None;
                        self.apply(Input::Connected(epoch, Ok(())));
                        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
                        if !self.standby_disarmed_by_protected {
                            self.sync_standby();
                        }
                    } else {
                        self.jobs.spawn(async move {
                            let _ = engine.close().await;
                            Work::Cleaned
                        });
                    }
                }
                Err(reason) => {
                    if let Some(epoch) = expected {
                        self.apply(Input::Connected(epoch, Err(reason)));
                        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
                        if !self.state.standby_allowed() {
                            self.disarm_standby_now();
                        }
                        if self.state.can_auto_retry_connection() {
                            let idx = self.reconnect_attempt.min(RECONNECT_BACKOFF_SECS.len() - 1);
                            let delay = Duration::from_secs(RECONNECT_BACKOFF_SECS[idx]);
                            self.reconnect_attempt =
                                (self.reconnect_attempt + 1).min(RECONNECT_BACKOFF_SECS.len() - 1);
                            self.reconnect_after = Some(Instant::now() + delay);
                        }
                    }
                }
                Ok(None) => (),
            }
        }
        self.warm_if_idle();
    }
}

impl Waiting {
    fn retry(&mut self) {
        self.writing = false;
        self.seen = false;
        self.next = Instant::now() + WAIT_RETRY;
    }
}

/// Writes the text into its field; failing that, leaves it on the clipboard.
/// Whether a space is missing between a text that ends with `last` and `next`,
/// written right after it.
fn needs_space(last: char, next: &str) -> bool {
    // Written without spaces between words.
    let ideographic = |c: char| matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ffef}');
    let Some(first) = next.chars().next() else {
        return false;
    };
    !last.is_whitespace()
        && !ideographic(last)
        && !matches!(
            last,
            '(' | '[' | '{' | '«' | '“' | '‘' | '\'' | '’' | '/' | '-' | '@' | '#'
        )
        && !ideographic(first)
        && (first.is_alphanumeric()
            || matches!(first, '(' | '[' | '{' | '«' | '“' | '‘' | '"' | '@' | '#' | '$' | '€')
            // Emoji and other symbols, not punctuation that sticks to the word.
            || first >= '\u{2190}' && !ideographic(first))
}

#[cfg(test)]
#[test]
fn a_space_is_only_added_between_words() {
    for (last, next, expected) in [
        ('.', "Ça va ?", true),
        ('a', "2 pommes", true),
        ('!', "« Oui »", true),
        ('.', "👋", true),
        (' ', "Oui", false),
        ('\n', "Oui", false),
        ('a', ", puis", false),
        ('a', "… enfin", false),
        ('a', "\n", false),
        ('(', "oui", false),
        ('’', "homme", false),
        ('。', "はい", false),
        ('a', "", false),
    ] {
        assert_eq!(needs_space(last, next), expected, "{last:?} {next:?}");
    }
}

fn insert_or_keep(
    safety: &TakeSafety,
    target: &dyn TargetProbe,
    inserter: &dyn crate::ports::Inserter,
    clipboard: &dyn crate::ports::Clipboard,
    spot: &LastSpot,
    request: InsertionRequest,
) -> Attempt {
    let text = request
        .initial
        .as_ref()
        .ok()
        .map(|rendered| rendered.text.clone());
    // Only a field known at the trigger can be recognised later: a window alone
    // may show another tab by then.
    let home = match &request.plan {
        InsertionPlan::Original(field) => Some(field.token.clone()),
        _ => None,
    };
    let retry = request.clone();
    let (result, tried) = insert_at_end(safety, target, inserter, spot, request, false);
    let keep = match &result {
        Err(KeptReason::TargetChanged {
            change: TargetChange::Protected,
        }) => false,
        Err(_) => true,
        // `Refused` also covers a clipboard that is busy or holds something
        // that could not be saved: leave it alone.
        Ok(InsertionResult::Attempted {
            outcome: InsertOutcome::NotWritten { reason },
            ..
        }) => *reason != NotWrittenReason::Refused,
        Ok(_) => false,
    } && safety.live.load(Ordering::Acquire);
    let away = matches!(
        result,
        Err(KeptReason::TargetChanged {
            change: TargetChange::FocusMoved,
        })
    );
    Attempt {
        copied: keep
            && text.is_some_and(|text| clipboard.copy_private_while(&text, &safety.live).is_ok()),
        // A token already handed to the native port is spent.
        later: home
            .filter(|home| keep && away && !tried && target.knows_field(home))
            .map(|home| (home, retry)),
        result,
    }
}

/// Also tells whether the native port was asked to write. `late` is for a
/// waiting text: only the very field it was dictated for will do.
fn insert_at_end(
    safety: &TakeSafety,
    target: &dyn TargetProbe,
    inserter: &dyn crate::ports::Inserter,
    spot: &LastSpot,
    request: InsertionRequest,
    late: bool,
) -> (Result<InsertionResult, KeptReason>, bool) {
    let mut tried = false;
    let result = try_insert_at_end(safety, target, inserter, spot, request, late, &mut tried);
    (result, tried)
}

fn try_insert_at_end(
    safety: &TakeSafety,
    target: &dyn TargetProbe,
    inserter: &dyn crate::ports::Inserter,
    spot: &LastSpot,
    request: InsertionRequest,
    late: bool,
    tried: &mut bool,
) -> Result<InsertionResult, KeptReason> {
    let target_changed = |change| KeptReason::TargetChanged { change };
    let ensure_live = || {
        safety
            .live
            .load(Ordering::Acquire)
            .then_some(())
            .ok_or_else(|| target_changed(TargetChange::Unknown))
    };
    ensure_live()?;
    let recapture = |home: &TargetToken| {
        ensure_live()?;
        let (token, info) = target.recapture(home).map_err(target_changed)?;
        ensure_live()?;
        let watch = safety.watch_target(target, &token);
        let field = Field {
            token,
            app: info.app_identity,
        };
        Ok((field, Some(watch)))
    };
    let (original, found) = match &request.plan {
        InsertionPlan::Clipboard(reason) => return Err(*reason),
        InsertionPlan::Home(home, reason) => match recapture(home) {
            Ok(found) => (None, Some(found)),
            Err(
                changed @ KeptReason::TargetChanged {
                    change: TargetChange::FocusMoved | TargetChange::Protected,
                },
            ) => return Err(changed),
            Err(_) => return Err(*reason),
        },
        InsertionPlan::Original(field) => match target.revalidate(&field.token) {
            Ok(()) => (Some(field), Some((field.clone(), None))),
            Err(TargetChange::Protected) => return Err(target_changed(TargetChange::Protected)),
            Err(change) if late => return Err(target_changed(change)),
            Err(change) => match recapture(&field.token) {
                Ok(found) => (Some(field), Some(found)),
                // No answer about the field: the first reason says more.
                Err(KeptReason::TargetChanged {
                    change: TargetChange::Unknown,
                }) => return Err(target_changed(change)),
                Err(reason) => return Err(reason),
            },
        },
        InsertionPlan::CursorAtEnd(None) => (None, None),
        InsertionPlan::CursorAtEnd(Some(field)) => match target.revalidate(&field.token) {
            Ok(()) => (Some(field), Some((field.clone(), None))),
            Err(TargetChange::Protected) => return Err(target_changed(TargetChange::Protected)),
            Err(_) => (Some(field), None),
        },
    };
    let (field, _watch) = if let Some(found) = found {
        found
    } else {
        ensure_live()?;
        match target.capture() {
            TargetVerdict::Eligible { token, info } => {
                ensure_live()?;
                let watch = safety.watch_target(target, &token);
                let field = Field {
                    token,
                    app: info.app_identity,
                };
                (field, Some(watch))
            }
            TargetVerdict::Protected => return Err(target_changed(TargetChange::Protected)),
            TargetVerdict::Uncertain { reason } => {
                return Err(KeptReason::UncertainTarget { reason });
            }
            TargetVerdict::Sambler => return Err(KeptReason::SamblerDestination),
        }
    };
    let rendered = if original.and_then(Field::app_id) == field.app_id() {
        request.initial
    } else {
        request.rendering.render(&request.joined, field.app_id())
    };
    ensure_live()?;
    let rendered = match rendered {
        Ok(rendered) => rendered,
        Err(error) => return Ok(InsertionResult::Unrenderable(error)),
    };
    let Field { token, app } = field;

    *tried = true;
    // This is the sole attempt. The native port rechecks its chosen token and
    // the same revocable gate after modifier waits and before writing.
    #[cfg(windows)]
    crate::platform::windows::bind_write_permission(&token, &safety.live);
    #[cfg(target_os = "linux")]
    crate::platform::linux::target::bind_write_permission(&token, &safety.live);
    #[cfg(target_os = "macos")]
    crate::platform::macos::target::bind_write_permission(&token, &safety.live);
    ensure_live()?;
    let previous = spot.lock().unwrap_or_else(|e| e.into_inner()).take();
    let follows = previous.is_some_and(|spot| {
        spot.landed
            && needs_space(spot.last, &rendered.text)
            && target.keys_typed() == spot.keys
            && target.follows(&spot.token)
    });
    let outcome = if follows {
        ensure_live()?;
        inserter.insert_once(&token, &Zeroizing::new(format!(" {}", rendered.text)))
    } else {
        inserter.insert_once(&token, &rendered.text)
    };
    if outcome == InsertOutcome::Delivered
        && let Some(last) = rendered.text.chars().last()
    {
        *spot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Spot {
            token: token.clone(),
            last,
            chars: rendered
                .text
                .rsplit('\n')
                .next()
                .unwrap_or("")
                .chars()
                .count(),
            keys: target.keys_typed(),
            landed: false,
        });
    }
    if outcome
        == (InsertOutcome::NotWritten {
            reason: NotWrittenReason::TargetChanged,
        })
        && safety.live.load(Ordering::Acquire)
        && let Err(change) = target.revalidate(&token)
    {
        // Classify a race at the last native check; never attempt another write.
        return Err(target_changed(change));
    }
    Ok(InsertionResult::Attempted {
        rendered,
        outcome,
        app,
    })
}

fn displaced_trigger() -> RefusalReason {
    // Unlike a non-Protected verdict for the trigger field, a probe of some
    // other field says nothing about whether the original field was protected.
    RefusalReason::UncertainTarget {
        reason: UncertainReason::NoFocusedField,
    }
}

fn capture_in_trigger_focus(
    target: &dyn crate::ports::TargetProbe,
    current: impl Fn() -> bool,
) -> Result<TargetVerdict, RefusalReason> {
    if !current() {
        return Err(displaced_trigger());
    }
    let verdict = target.capture();
    if matches!(verdict, TargetVerdict::Protected) || current() {
        Ok(verdict)
    } else {
        Err(displaced_trigger())
    }
}

async fn while_live(
    live: Arc<AtomicBool>,
    work: impl Future<Output = Result<(), InterruptReason>>,
) -> Result<(), InterruptReason> {
    let mut work = std::pin::pin!(work);
    std::future::poll_fn(|cx| {
        if live.load(Ordering::Acquire) {
            work.as_mut().poll(cx)
        } else {
            // Command ingress can revoke before the collector's first poll,
            // even if the actor already handed it the buffered audio.
            std::task::Poll::Ready(Err(InterruptReason::SystemInterrupted))
        }
    })
    .await
}

async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => pending().await,
    }
}

async fn wait_engine_closed(engine: Option<&Arc<Engine>>) {
    match engine {
        Some(engine) => engine.wait_closed().await,
        None => pending().await,
    }
}

async fn join<T>(task: &mut Option<JoinHandle<T>>) -> Result<T, JoinError> {
    match task {
        Some(task) => task.await,
        None => pending().await,
    }
}

enum CollectEvent {
    Segment(TakeId, Segment),
    Finished(TakeId, Result<Result<(), InterruptReason>, JoinError>),
}

async fn next_segment(collector: &mut Option<Collector>) -> CollectEvent {
    let Some(Collector { id, task, rx, .. }) = collector else {
        return pending().await;
    };
    tokio::select! {
        result = &mut *task => CollectEvent::Finished(*id, result),
        Some(segment) = rx.recv() => CollectEvent::Segment(*id, segment),
    }
}

#[cfg(test)]
#[test]
fn trigger_displacement_before_or_during_probe_never_qualifies_new_target() {
    use std::sync::atomic::AtomicU32;
    struct ProbeStub(AtomicU32);
    impl crate::ports::TargetProbe for ProbeStub {
        fn capture(&self) -> TargetVerdict {
            self.0.fetch_add(1, Ordering::Relaxed);
            TargetVerdict::Sambler
        }
        fn watch(
            &self,
            _: &crate::ports::TargetToken,
            _: Box<dyn FnOnce(TargetChange) + Send>,
        ) -> WatchGuard {
            unreachable!()
        }
        fn revalidate(&self, _: &crate::ports::TargetToken) -> Result<(), TargetChange> {
            unreachable!()
        }
    }
    let probe = ProbeStub(AtomicU32::new(0));
    assert!(matches!(
        capture_in_trigger_focus(&probe, || false),
        Err(RefusalReason::UncertainTarget { .. })
    ));
    assert_eq!(probe.0.load(Ordering::Relaxed), 0);
    assert!(matches!(
        capture_in_trigger_focus(&probe, || probe.0.load(Ordering::Relaxed) == 0),
        Err(RefusalReason::UncertainTarget { .. })
    ));
    assert_eq!(probe.0.load(Ordering::Relaxed), 1);
}

#[cfg(test)]
#[test]
fn safety_commands_revoke_capture_and_insertion_before_the_actor_reads_them() {
    for command in [
        Input::Cancel(None),
        Input::Cancel(Some(TakeId(2))),
        Input::Consent(false),
        Input::System(SystemEvent::SessionLocked),
        Input::System(SystemEvent::Suspending),
        Input::Shutdown,
    ] {
        let (tx, _rx) = mpsc::channel(1);
        let overflow = Overflow::default();
        let inbox = Inbox {
            tx,
            overflow: overflow.clone(),
        };
        let io = TakeIo::new(TakeId(2), Instant::now(), Arc::new(Notify::new()));
        overflow.lock().unwrap().active = Some(io.safety());
        inbox.send(Command::Input(Input::Cancel(Some(TakeId(1)))));
        assert!(io.live.load(Ordering::Acquire));
        inbox.send(Command::Input(command)); // Saturated; the actor never processes it.
        assert!(!io.live.load(Ordering::Acquire));
    }
}

#[cfg(test)]
#[tokio::test]
async fn cancellation_at_ingress_blocks_an_already_queued_collectors_first_poll() {
    let (tx, _rx) = mpsc::channel(1);
    let overflow = Overflow::default();
    let io = TakeIo::new(TakeId(1), Instant::now(), Arc::new(Notify::new()));
    overflow.lock().unwrap().active = Some(io.safety());
    let collector = while_live(io.live.clone(), async { panic!("collector was polled") });
    Inbox { tx, overflow }.send(Command::Input(Input::Cancel(Some(io.id))));
    assert_eq!(collector.await, Err(InterruptReason::SystemInterrupted));
}

#[cfg(test)]
#[tokio::test]
async fn saturation_keeps_finish_cancel_and_shutdown_ordered() {
    let (tx, rx) = mpsc::channel(COMMAND_CAPACITY);
    let overflow = Overflow::default();
    let inbox = Inbox {
        tx,
        overflow: overflow.clone(),
    };
    let mut commands = Commands { rx, overflow };
    for _ in 0..100 * COMMAND_CAPACITY {
        inbox.send(Command::Input(Input::Retry));
    }
    let take = TakeId(3);
    inbox.send(Command::Input(Input::Finish(take)));
    inbox.send(Command::Input(Input::Finish(take)));
    inbox.send(Command::Input(Input::Cancel(Some(take))));
    inbox.send(Command::Input(Input::Shutdown));
    drop(inbox);
    for _ in 0..COMMAND_CAPACITY {
        assert!(matches!(
            commands.next().await,
            Some(Command::Input(Input::Retry))
        ));
    }
    assert!(matches!(commands.next().await, Some(Command::Input(Input::Finish(id))) if id == take));
    assert!(
        matches!(commands.next().await, Some(Command::Input(Input::Cancel(Some(id)))) if id == take)
    );
    assert!(matches!(
        commands.next().await,
        Some(Command::Input(Input::Shutdown))
    ));
    assert!(commands.next().await.is_none());
}

#[cfg(test)]
struct TestConnection {
    config: TransportConfig,
    segment_budget: Option<Duration>,
}

#[cfg(test)]
pub(super) fn spawn_loopback(
    deps: ControllerDeps,
    init: ControllerInit,
    address: std::net::SocketAddr,
    segment_budget: Option<Duration>,
) -> ControllerHandle {
    let config = TransportConfig::loopback(address).unwrap();
    make(
        deps,
        init,
        None,
        Stats::default(),
        Some(TestConnection {
            config,
            segment_budget,
        }),
    )
}

#[cfg(test)]
pub(super) fn spawn_loopback_with_history(
    deps: ControllerDeps,
    init: ControllerInit,
    address: std::net::SocketAddr,
    history: History,
) -> ControllerHandle {
    let config = TransportConfig::loopback(address).unwrap();
    let rules = Arc::new(PersonalRules {
        lexicon: vec![],
        expressions: vec![],
        unreadable: false,
    });
    make(
        deps,
        init,
        Some((rules, history)),
        Stats::default(),
        Some(TestConnection {
            config,
            segment_budget: None,
        }),
    )
}
