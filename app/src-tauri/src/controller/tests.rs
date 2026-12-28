//! Reducer races and end-to-end controller/SDK tests. No remote endpoint.

#[path = "../../../../crates/rambler-engine/tests/common/mod.rs"]
mod fixture;

use super::{
    runtime::spawn_loopback,
    state::{
        Effect, Fallback, Input, InsertionPlan, InsertionRequest, InsertionResult, Now, OPEN_MS,
        OPEN_PERMISSION_MS, State,
    },
    *,
};
use crate::{
    ipc::{
        Availability, InterruptReason, KeptReason, PartStatus, Phase, RefusalReason, TakeOutcome,
        UnavailableReason,
    },
    model::{Gesture, MicChoice, RenderProfile},
    ports::{
        AppKind, FaultCallback, InsertOutcome, MicError, MicInfo, MicStream, PcmRate, PcmSink,
        SinkFactory, TargetChange, TargetInfo, TargetToken, TargetVerdict, UncertainReason,
        WatchGuard,
    },
    rambler::Segment,
    settings::{AppStyle, InsertionTarget, TextOptionsPatch},
};
use bytes::Bytes;
use fixture::{TestServer, bounded, replies};
use futures_util::stream;
use rambler_protocol::{
    AUDIO_DATA, RECOGNITION_RESPONSE, end_request,
    wire::{Value, bytes_field as b, parse_fields, string_field as s, varint_field as v},
};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc as std_mpsc,
    },
    time::Duration,
};
use tokio::{sync::Notify, time::sleep};
use tonic::Code;
use zeroize::Zeroizing;

const FIRST: &str = "Premier passage.";
const SECOND: &str = "Deuxième passage.";

fn eligible() -> TargetVerdict {
    eligible_at(1)
}

fn eligible_at(field: u8) -> TargetVerdict {
    eligible_in(field, notepad())
}

fn notepad() -> AppIdentity {
    AppIdentity {
        id: "notepad".into(),
        name: "Bloc-notes".into(),
    }
}

fn eligible_in(field: u8, app: AppIdentity) -> TargetVerdict {
    TargetVerdict::Eligible {
        token: TargetToken(Arc::new(field)),
        info: TargetInfo {
            app: AppKind::Other,
            app_identity: Some(app),
            multiline: Some(true),
        },
    }
}

#[derive(Default)]
struct FakeMic {
    current: Mutex<Option<Arc<FakeStream>>>,
    opened: AtomicUsize,
    stop_count: Arc<AtomicUsize>,
    abort_count: Arc<AtomicUsize>,
    delayed: Mutex<Option<std_mpsc::Receiver<()>>>,
    /// A driver call that only returns once the sender is dropped.
    wedged: Mutex<Option<std_mpsc::Receiver<()>>>,
    /// Optional hook to pause AFTER pushing the first frame (simulating PreRoll
    /// or fast callbacks arriving before `Work::Opened` is delivered).
    after_first_frame_delay: Mutex<Option<(std_mpsc::Sender<()>, std_mpsc::Receiver<()>)>>,
    opening: Notify,
    ready: Notify,
}

struct FakeStream(Mutex<Option<Box<dyn PcmSink>>>);
struct Driver {
    stream: Arc<FakeStream>,
    stopped: Arc<AtomicUsize>,
    aborted: Arc<AtomicUsize>,
}
impl MicStream for Driver {
    fn stop(self: Box<Self>) {
        self.stream.0.lock().unwrap().take().unwrap().finish();
        self.stopped.fetch_add(1, Ordering::SeqCst);
    }
    fn abort(self: Box<Self>) {
        self.stream.0.lock().unwrap().take().unwrap().abort();
        self.aborted.fetch_add(1, Ordering::SeqCst);
    }
}
impl Microphone for FakeMic {
    fn inputs(&self) -> Result<Vec<MicInfo>, MicError> {
        Ok(vec![])
    }
    fn open(
        &self,
        _: &MicChoice,
        factory: SinkFactory,
        _: FaultCallback,
    ) -> Result<Box<dyn MicStream>, MicError> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        self.opening.notify_one();
        let wedged = self.wedged.lock().unwrap().take();
        if let Some(wedged) = wedged {
            let _ = wedged.recv();
            return Err(MicError::Other);
        }
        if let Some(wait) = self.delayed.lock().unwrap().take() {
            wait.recv_timeout(Duration::from_secs(3))
                .map_err(|_| MicError::OpenTimeout)?;
        }
        let mut sink = factory(PcmRate::Hz48000);
        // Start with an irregular short callback, less than a 20 ms block.
        sink.push(&[0; 71]);
        if let Some((pushed, release)) = self.after_first_frame_delay.lock().unwrap().take() {
            // Simulate a full 20 ms pre-roll frame (71 + 889 = 960 samples @ 48 kHz)
            // landing before `open()` returns `Work::Opened`.
            sink.push(&[42; 889]);
            let _ = pushed.send(());
            release
                .recv_timeout(Duration::from_secs(3))
                .map_err(|_| MicError::OpenTimeout)?;
        }
        let stream = Arc::new(FakeStream(Mutex::new(Some(sink))));
        *self.current.lock().unwrap() = Some(stream.clone());
        self.ready.notify_one();
        Ok(Box::new(Driver {
            stream,
            stopped: self.stop_count.clone(),
            aborted: self.abort_count.clone(),
        }))
    }
}
impl FakeMic {
    fn feed(&self, samples: &[i16]) {
        let stream = self.current.lock().unwrap().clone().unwrap();
        stream.0.lock().unwrap().as_mut().unwrap().push(samples);
    }
}

type OnChange = Box<dyn FnOnce(TargetChange) + Send>;
struct Target {
    verdict: Mutex<TargetVerdict>,
    delayed: Mutex<Option<std_mpsc::Receiver<()>>>,
    /// The caret is no longer where the take left it.
    caret_moved: std::sync::atomic::AtomicBool,
    keys: std::sync::atomic::AtomicU32,
    /// The window is back, showing another page.
    other_page: std::sync::atomic::AtomicBool,
    capturing_delayed: Notify,
    captures: AtomicUsize,
    change: Mutex<Option<Arc<Mutex<Option<OnChange>>>>>,
}
struct Watch(Arc<Mutex<Option<OnChange>>>);
impl Drop for Watch {
    fn drop(&mut self) {
        self.0.lock().unwrap().take();
    }
}
impl TargetProbe for Target {
    fn capture(&self) -> TargetVerdict {
        self.captures.fetch_add(1, Ordering::SeqCst);
        let wait = self.delayed.lock().unwrap().take();
        if let Some(wait) = wait {
            self.capturing_delayed.notify_one();
            let _ = wait.recv_timeout(Duration::from_secs(5));
        }
        self.verdict.lock().unwrap().clone()
    }
    fn watch(&self, _: &TargetToken, callback: OnChange) -> WatchGuard {
        let callback = Arc::new(Mutex::new(Some(callback)));
        *self.change.lock().unwrap() = Some(callback.clone());
        Box::new(Watch(callback))
    }
    fn revalidate(&self, original: &TargetToken) -> Result<(), TargetChange> {
        match &*self.verdict.lock().unwrap() {
            TargetVerdict::Eligible { token, .. }
                if token.0.downcast_ref::<u8>() == original.0.downcast_ref::<u8>() =>
            {
                if self.caret_moved.load(Ordering::SeqCst) {
                    return Err(TargetChange::SelectionChanged);
                }
                Ok(())
            }
            TargetVerdict::Protected => Err(TargetChange::Protected),
            _ => Err(TargetChange::FocusMoved),
        }
    }
    fn landed(&self, written: &TargetToken, _: usize) -> Option<TargetToken> {
        self.revalidate(written).ok().map(|()| written.clone())
    }
    fn keys_typed(&self) -> u32 {
        self.keys.load(Ordering::SeqCst)
    }
    fn is_back(&self, original: &TargetToken) -> bool {
        self.revalidate(original) != Err(TargetChange::FocusMoved)
    }
    fn resume(&self, original: &TargetToken) -> Result<(), TargetChange> {
        if self.other_page.load(Ordering::SeqCst) {
            return Err(TargetChange::FocusMoved);
        }
        self.revalidate(original)
    }
}
impl Target {
    fn change(&self, change: TargetChange) {
        let watch = self.change.lock().unwrap().clone().unwrap();
        let callback = watch.lock().unwrap().take().unwrap();
        callback(change);
    }
}

#[derive(Default)]
struct TextRecorder(Mutex<Vec<String>>, Mutex<Vec<u8>>);
impl Inserter for TextRecorder {
    fn insert_once(&self, token: &TargetToken, text: &str) -> InsertOutcome {
        self.0.lock().unwrap().push(text.to_owned());
        self.1
            .lock()
            .unwrap()
            .push(*token.0.downcast_ref::<u8>().unwrap());
        InsertOutcome::Delivered
    }
}
impl Clipboard for TextRecorder {
    fn copy_private(&self, text: &str) -> Result<(), ClipboardError> {
        self.0.lock().unwrap().push(text.to_owned());
        Ok(())
    }
}

struct Rig {
    ctl: ControllerHandle,
    mic: Arc<FakeMic>,
    target: Arc<Target>,
    inserted: Arc<TextRecorder>,
    copied: Arc<TextRecorder>,
    peer: TestServer,
    requests: Arc<AtomicUsize>,
    uploaded_samples: Arc<AtomicUsize>,
    second: Arc<Notify>,
}
impl Rig {
    async fn new(gesture: Gesture, segmented: bool, fail_second: Option<Code>) -> Self {
        Self::with_hold(gesture, segmented, fail_second, None).await
    }

    async fn with_hold(
        gesture: Gesture,
        segmented: bool,
        fail_second: Option<Code>,
        hold: Option<usize>,
    ) -> Self {
        let requests = Arc::new(AtomicUsize::new(0));
        let uploaded_samples = Arc::new(AtomicUsize::new(0));
        let second = Arc::new(Notify::new());
        let peer = TestServer::new({
            let requests = requests.clone();
            let uploaded_samples = uploaded_samples.clone();
            let second = second.clone();
            move |request| {
                let index = requests.fetch_add(1, Ordering::SeqCst);
                let uploaded_samples = uploaded_samples.clone();
                if index == 1 {
                    second.notify_one();
                }
                async move {
                    assert!(request.metadata().contains_key("x-goog-api-key"));
                    let mut body = request.into_inner();
                    let mut upload = Vec::new();
                    while let Some(frame) = body.message().await? {
                        upload.push(frame);
                    }
                    assert!(upload.len() >= 4, "PCM went through the Opus encoder");
                    assert_eq!(upload.last().unwrap().as_ref(), end_request());
                    uploaded_samples.fetch_add(ogg_samples(&upload), Ordering::SeqCst);
                    let text = if index == 0 { FIRST } else { SECOND };
                    let hypothesis = b(3, &s(1, text).unwrap()).unwrap();
                    let recognition = [v(1, 1).unwrap(), b(3, &hypothesis).unwrap()].concat();
                    let mut result = vec![
                        Ok(Bytes::from(
                            b(RECOGNITION_RESPONSE, &b(1, &recognition).unwrap()).unwrap(),
                        )),
                        Ok(Bytes::from_static(b"\x08\x01")),
                    ];
                    // Fail only after the final-looking text and application END.
                    if index == 1
                        && let Some(code) = fail_second
                    {
                        result.push(Err(tonic::Status::new(code, "test trailer")));
                    }
                    if hold == Some(index) {
                        use futures_util::StreamExt;
                        Ok(replies(stream::iter(result).chain(stream::pending())))
                    } else {
                        Ok(replies(stream::iter(result)))
                    }
                }
            }
        })
        .await;
        let mic = Arc::new(FakeMic::default());
        let target = Arc::new(Target {
            verdict: Mutex::new(eligible()),
            delayed: Default::default(),
            caret_moved: Default::default(),
            keys: Default::default(),
            other_page: Default::default(),
            capturing_delayed: Notify::new(),
            captures: AtomicUsize::new(0),
            change: Default::default(),
        });
        let inserted = Arc::new(TextRecorder::default());
        let copied = Arc::new(TextRecorder::default());
        let deps = ControllerDeps {
            microphone: mic.clone(),
            target: target.clone(),
            inserter: inserted.clone(),
            clipboard: copied.clone(),
        };
        let init = ControllerInit {
            settings: Settings {
                gesture,
                profile: RenderProfile::Faithful,
                ..Settings::default()
            },
            consent: true,
            access: Some(
                RamblerAccess::new(
                    &peer.address.to_string(),
                    Zeroizing::new("test-key".into()),
                    Zeroizing::new("example.test".into()),
                    Zeroizing::new("test-cert".into()),
                )
                .unwrap(),
            ),
        };
        let ctl = spawn_loopback(
            deps,
            init,
            peer.address,
            segmented.then_some(Duration::from_millis(80)),
        );
        wait(&ctl, |s| s.availability == Availability::Ready).await;
        Self {
            ctl,
            mic,
            target,
            inserted,
            copied,
            peer,
            requests,
            uploaded_samples,
            second,
        }
    }
    fn delay_target(&self, verdict: TargetVerdict) -> std_mpsc::Sender<()> {
        let (release, wait) = std_mpsc::channel();
        *self.target.verdict.lock().unwrap() = verdict;
        *self.target.delayed.lock().unwrap() = Some(wait);
        release
    }
    async fn hotkey_with_mic(&self) -> TakeId {
        self.ctl.hotkey(KeyEdge::Pressed);
        let id = wait(&self.ctl, |s| s.phase == Phase::Listening)
            .await
            .take
            .unwrap();
        bounded(self.mic.ready.notified()).await;
        id
    }
    async fn listening(&self) -> TakeId {
        let id = self.hotkey_with_mic().await;
        wait(&self.ctl, |s| s.destination.is_some()).await;
        id
    }
    async fn idle(&self) -> UiState {
        wait(&self.ctl, |s| s.phase == Phase::Idle).await
    }
    async fn close(self) {
        bounded(self.ctl.shutdown()).await;
        bounded(self.peer.close()).await;
    }
}

/// Enough for a waiting text to be written, and tried again.
const WAIT_LOOKS: Duration = Duration::from_millis(1_200);
/// Silence added around the voice (`rambler/padding.rs`), at 48 kHz.
const PADDING: usize = 24_000;

fn ogg_samples(upload: &[Bytes]) -> usize {
    let mut ogg = Vec::new();
    for message in upload {
        for field in parse_fields(message).unwrap() {
            if let (AUDIO_DATA, Value::Bytes(data)) = (field.number, field.value) {
                for item in parse_fields(&data).unwrap() {
                    if let (1, Value::Bytes(audio)) = (item.number, item.value) {
                        ogg.extend_from_slice(&audio);
                    }
                }
            }
        }
    }
    let mut offset = 0;
    let mut preskip = 0;
    let mut end = None;
    while offset < ogg.len() {
        let page = &ogg[offset..];
        assert_eq!(&page[..4], b"OggS");
        let lacing_end = 27 + usize::from(page[26]);
        if offset == 0 {
            assert_eq!(&page[lacing_end..][..8], b"OpusHead");
            preskip = usize::from(u16::from_le_bytes(
                page[lacing_end + 10..][..2].try_into().unwrap(),
            ));
        }
        if page[5] & 4 != 0 {
            end = Some(u64::from_le_bytes(page[6..14].try_into().unwrap()) as usize);
        }
        offset += lacing_end
            + page[27..lacing_end]
                .iter()
                .map(|&n| usize::from(n))
                .sum::<usize>();
    }
    assert_eq!(offset, ogg.len());
    end.expect("encoder committed the Ogg EOS page") - preskip
}

async fn wait(ctl: &ControllerHandle, check: impl Fn(&UiState) -> bool) -> UiState {
    bounded(ctl.state().wait_for(check)).await.unwrap().clone()
}

fn interrupted(reason: InterruptReason, recovered: bool) -> Option<TakeOutcome> {
    Some(TakeOutcome::Interrupted { reason, recovered })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdk_48k_multisegment_inserts_only_the_joined_result_once() {
    let rig = Rig::new(Gesture::Hold, true, None).await;
    let take = rig.listening().await;
    rig.mic.feed(&[0; 4800]);
    bounded(rig.second.notified()).await;
    rig.ctl.hotkey(KeyEdge::Released);
    rig.ctl.finish(take);
    assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Inserted));
    // 80 ms segments: the silence around the voice fills several of them.
    let segments = rig.requests.load(Ordering::SeqCst);
    assert!(segments >= 2);
    assert_eq!(rig.mic.stop_count.load(Ordering::SeqCst), 1);
    let full = format!("{FIRST}{}", format!(" {SECOND}").repeat(segments - 1));
    assert_eq!(
        rig.inserted.0.lock().unwrap().as_slice(),
        std::slice::from_ref(&full)
    );
    let draft = rig.ctl.draft().await.unwrap();
    assert_eq!(draft.parts.len(), segments);
    assert_eq!(draft.full_text, Some(full));
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdk_finalization_error_recovers_only_the_committed_prefix() {
    let rig = Rig::new(Gesture::Hold, true, Some(Code::DeadlineExceeded)).await;
    rig.listening().await;
    rig.mic.feed(&[0; 4800]);
    bounded(rig.second.notified()).await;
    rig.ctl.hotkey(KeyEdge::Released);
    assert_eq!(
        rig.idle().await.last_outcome,
        interrupted(InterruptReason::Timeout, true)
    );
    let draft = rig.ctl.draft().await.unwrap();
    assert!(draft.full_text.is_none());
    assert_eq!(draft.parts[0].text.as_deref(), Some(FIRST));
    assert_eq!(draft.parts[1].status, PartStatus::Missing);
    rig.ctl.copy_draft(None).await.unwrap();
    assert_eq!(*rig.copied.0.lock().unwrap(), [FIRST]);
    assert!(rig.inserted.0.lock().unwrap().is_empty());
    assert_eq!(rig.requests.load(Ordering::SeqCst), 2);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stall_then_release_aborts_instead_of_inserting_the_prefix() {
    let rig = Rig::with_hold(Gesture::Hold, true, None, Some(1)).await;
    rig.listening().await;
    rig.mic.feed(&[0; 4800]);
    bounded(rig.second.notified()).await;
    assert_eq!(
        rig.idle().await.last_outcome,
        interrupted(InterruptReason::MicrophoneStalled, true)
    );
    rig.ctl.hotkey(KeyEdge::Released);
    rig.ctl.copy_draft(None).await.unwrap();
    assert_eq!(*rig.copied.0.lock().unwrap(), [FIRST]);
    assert!(rig.inserted.0.lock().unwrap().is_empty());
    bounded(rig.ctl.shutdown()).await;
    assert_eq!(rig.mic.stop_count.load(Ordering::SeqCst), 0);
    assert_eq!(rig.mic.abort_count.load(Ordering::SeqCst), 1);
    // The deliberately aborted RPC may not have a clean request EOF; closing
    // the peer still joins its HTTP/2 connection.
    bounded(rig.peer.close()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn silent_callbacks_keep_a_take_alive_past_the_watchdog() {
    let rig = Rig::new(Gesture::Hold, true, None).await;
    rig.listening().await;
    rig.mic.feed(&[0; 4800]);
    bounded(rig.second.notified()).await; // First segment already confirmed.
    for _ in 0..6 {
        rig.mic.feed(&[0; 960]);
        sleep(Duration::from_millis(210)).await;
        assert_eq!(rig.ctl.state().borrow().phase, Phase::Listening);
        assert_eq!(*rig.ctl.level().borrow(), 0.0);
    }
    rig.ctl.hotkey(KeyEdge::Released);
    assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Inserted));
    {
        let inserted = rig.inserted.0.lock().unwrap();
        assert_eq!(inserted.len(), 1);
        assert!(inserted[0].starts_with(&format!("{FIRST} {SECOND}")));
    }
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn release_while_opening_ignores_callbacks_that_start_after_release() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let (open, delay) = std_mpsc::channel();
    *rig.mic.delayed.lock().unwrap() = Some(delay);
    rig.ctl.hotkey(KeyEdge::Pressed);
    bounded(rig.mic.opening.notified()).await;
    wait(&rig.ctl, |s| s.phase == Phase::Preparing).await;
    rig.ctl.hotkey(KeyEdge::Released);
    wait(&rig.ctl, |s| s.phase == Phase::Finalizing).await;
    open.send(()).unwrap();
    assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::NoText));
    // Zero frames were accepted before release, so abort skips WASAPI's 100 ms TAIL_GRACE.
    assert_eq!(rig.mic.abort_count.load(Ordering::SeqCst), 1);
    assert_eq!(rig.mic.stop_count.load(Ordering::SeqCst), 0);
    assert_eq!(rig.requests.load(Ordering::SeqCst), 0);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn original_mode_keeps_text_when_away_and_the_kept_result_does_not_block_next_take() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let first = rig.listening().await;
    // The take must still use OriginalField even if the preference changes now.
    rig.ctl.apply_settings(Settings {
        insertion_target: InsertionTarget::CursorAtEnd,
        ..Settings::default()
    });
    rig.mic.feed(&[0; 975]);
    *rig.target.verdict.lock().unwrap() = eligible_at(2);
    rig.target.change(TargetChange::FocusMoved);
    rig.ctl.hotkey(KeyEdge::Released);
    assert_eq!(
        rig.idle().await.last_outcome,
        Some(TakeOutcome::WaitingForField { copied: true })
    );
    assert_eq!(
        rig.ctl.draft().await.unwrap().full_text.as_deref(),
        Some(FIRST)
    );
    assert!(rig.inserted.0.lock().unwrap().is_empty());
    let second = rig.listening().await;
    assert_eq!(rig.mic.opened.load(Ordering::SeqCst), 2);
    assert_eq!(rig.ctl.draft().await.unwrap().meta.take, first);
    rig.mic.feed(&[0; 975]);
    rig.ctl.hotkey(KeyEdge::Released);
    let ui = rig.idle().await;
    assert_eq!(ui.last_outcome, Some(TakeOutcome::Inserted));
    assert_eq!(ui.recent_count, 2);
    assert_eq!(ui.draft.unwrap().take, second);
    let recent = rig.ctl.recent_drafts().await;
    assert_eq!(
        recent.iter().map(|d| d.meta.take).collect::<Vec<_>>(),
        [second, first]
    );
    rig.ctl.copy_draft(Some(first)).await.unwrap();
    rig.ctl.copy_draft(None).await.unwrap();
    assert_eq!(*rig.copied.0.lock().unwrap(), [FIRST, FIRST, SECOND]);
    assert_eq!(rig.ctl.clear_draft(Some(first)).await.recent_count, 1);
    assert_eq!(
        rig.ctl.copy_draft(Some(first)).await,
        Err(CopyError::NoDraft)
    );
    assert_eq!(rig.ctl.clear_draft(None).await.recent_count, 0);
    let stats = rig.ctl.stats().await.unwrap();
    assert_eq!(stats.takes_total, 2);
    assert_eq!(stats.words_total, 4);
    let apps = rig.ctl.activity().await.unwrap().apps.unwrap();
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].id, "notepad");
    assert_eq!(apps[0].words, 2); // The first, kept take still counts only overall.
    rig.close().await;
}

/// A finished take whose person is in another field.
async fn waiting_take() -> Rig {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    rig.listening().await;
    rig.mic.feed(&[0; 975]);
    *rig.target.verdict.lock().unwrap() = eligible_at(2);
    rig.target.change(TargetChange::FocusMoved);
    rig.ctl.hotkey(KeyEdge::Released);
    assert_eq!(
        rig.idle().await.last_outcome,
        Some(TakeOutcome::WaitingForField { copied: true })
    );
    assert_eq!(*rig.copied.0.lock().unwrap(), [FIRST]);
    assert!(rig.inserted.0.lock().unwrap().is_empty());
    rig
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_text_is_written_once_when_the_person_comes_back() {
    let rig = waiting_take().await;
    *rig.target.verdict.lock().unwrap() = eligible();
    wait(&rig.ctl, |s| s.last_outcome == Some(TakeOutcome::Inserted)).await;
    sleep(WAIT_LOOKS).await;
    assert_eq!(*rig.inserted.0.lock().unwrap(), [FIRST]);
    assert_eq!(*rig.inserted.1.lock().unwrap(), [1]);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_text_ignores_another_page_of_its_window() {
    let rig = waiting_take().await;
    rig.target.other_page.store(true, Ordering::SeqCst);
    *rig.target.verdict.lock().unwrap() = eligible();
    sleep(WAIT_LOOKS).await;
    assert!(rig.inserted.0.lock().unwrap().is_empty());
    rig.target.other_page.store(false, Ordering::SeqCst);
    wait(&rig.ctl, |s| s.last_outcome == Some(TakeOutcome::Inserted)).await;
    assert_eq!(*rig.inserted.0.lock().unwrap(), [FIRST]);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_text_is_dropped_when_it_could_surprise() {
    for case in 0..3 {
        let rig = waiting_take().await;
        match case {
            // The person came back and pasted or typed first.
            0 => rig.target.caret_moved.store(true, Ordering::SeqCst),
            1 => drop(rig.ctl.clear_draft(None).await),
            _ => {}
        }
        *rig.target.verdict.lock().unwrap() = if case == 2 {
            TargetVerdict::Protected
        } else {
            eligible()
        };
        sleep(WAIT_LOOKS).await;
        // Given up for good, not only postponed.
        rig.target.caret_moved.store(false, Ordering::SeqCst);
        *rig.target.verdict.lock().unwrap() = eligible();
        sleep(WAIT_LOOKS).await;
        assert!(rig.inserted.0.lock().unwrap().is_empty(), "case {case}");
        if case != 1 {
            // Nothing promises the automatic paste anymore.
            wait(&rig.ctl, |s| {
                s.last_outcome == Some(TakeOutcome::CopiedToClipboard)
            })
            .await;
        }
        rig.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_take_gives_up_the_waiting_text() {
    let rig = waiting_take().await;
    let take = rig.listening().await;
    // Back in the first field while dictating again.
    *rig.target.verdict.lock().unwrap() = eligible();
    sleep(WAIT_LOOKS).await;
    assert!(rig.inserted.0.lock().unwrap().is_empty());
    rig.ctl.cancel(Some(take));
    rig.idle().await;
    sleep(WAIT_LOOKS).await;
    assert!(rig.inserted.0.lock().unwrap().is_empty());
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_space_joins_two_texts_written_one_after_the_other() {
    // (moved the caret at once, typed later, is a space added?)
    for (moved, typed, space) in [
        (false, false, true),
        (true, false, false),
        (false, true, false),
    ] {
        let rig = Rig::new(Gesture::Hold, false, None).await;
        for turn in 0..2 {
            let take = rig.listening().await;
            rig.mic.feed(&[0; 975]);
            rig.ctl.hotkey(KeyEdge::Released);
            rig.ctl.finish(take);
            assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Inserted));
            if turn == 0 {
                rig.target.caret_moved.store(moved, Ordering::SeqCst);
                sleep(Duration::from_millis(600)).await;
                rig.target.caret_moved.store(false, Ordering::SeqCst);
                // Enter: the message is sent, and its field is empty again.
                rig.target.keys.fetch_add(typed.into(), Ordering::SeqCst);
            }
        }
        let second = if space {
            " Deuxième passage."
        } else {
            "Deuxième passage."
        };
        assert_eq!(*rig.inserted.0.lock().unwrap(), [FIRST, second]);
        rig.close().await;
    }
}

/// The next take starts in the very step that ends the first one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_take_asked_for_during_the_last_one_gives_up_its_text_too() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let first = rig.listening().await;
    rig.mic.feed(&[0; 975]);
    *rig.target.verdict.lock().unwrap() = eligible_at(2);
    rig.target.change(TargetChange::FocusMoved);
    rig.ctl.hotkey(KeyEdge::Released);
    rig.ctl.hotkey(KeyEdge::Pressed);
    let next = wait(&rig.ctl, |s| {
        s.phase == Phase::Listening && s.take.is_some_and(|take| take != first)
    })
    .await
    .take;
    assert_eq!(*rig.copied.0.lock().unwrap(), [FIRST]);
    *rig.target.verdict.lock().unwrap() = eligible();
    rig.ctl.cancel(next);
    rig.idle().await;
    sleep(WAIT_LOOKS).await;
    assert!(rig.inserted.0.lock().unwrap().is_empty());
    rig.close().await;
}

/// A caller that reads the state right away must not see the moment before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_take_started_in_sambler_is_in_the_answer() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let state = bounded(rig.ctl.start_in_sambler()).await;
    assert!(state.phase != Phase::Idle && state.take.is_some());
    rig.ctl.cancel(state.take);
    rig.idle().await;
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leaving_and_returning_inserts_once_into_the_original_field_in_either_mode() {
    for mode in [InsertionTarget::OriginalField, InsertionTarget::CursorAtEnd] {
        let rig = Rig::new(Gesture::Hold, false, None).await;
        rig.ctl.apply_settings(Settings {
            insertion_target: mode,
            ..Settings::default()
        });
        let take = rig.listening().await;
        *rig.target.verdict.lock().unwrap() = eligible_at(2);
        rig.target.change(TargetChange::FocusMoved);
        rig.mic.feed(&[0; 975]);
        *rig.target.verdict.lock().unwrap() = eligible();
        rig.ctl.hotkey(KeyEdge::Released);
        rig.ctl.finish(take);
        assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Inserted));
        assert_eq!(*rig.inserted.1.lock().unwrap(), [1]);
        assert_eq!(rig.target.captures.load(Ordering::SeqCst), 1);
        rig.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_at_end_inserts_once_after_an_eligible_or_uncertain_start() {
    for uncertain_start in [false, true] {
        let rig = Rig::new(Gesture::Hold, false, None).await;
        rig.ctl.apply_settings(Settings {
            insertion_target: InsertionTarget::CursorAtEnd,
            ..Settings::default()
        });
        if uncertain_start {
            *rig.target.verdict.lock().unwrap() = TargetVerdict::Uncertain {
                reason: UncertainReason::Selection,
            };
        }
        let take = rig.listening().await;
        *rig.target.verdict.lock().unwrap() = eligible_at(2);
        if !uncertain_start {
            rig.target.change(TargetChange::FocusMoved);
        }
        rig.mic.feed(&[0; 975]);
        rig.ctl.hotkey(KeyEdge::Released);
        rig.ctl.finish(take);
        assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Inserted));
        assert_eq!(*rig.inserted.1.lock().unwrap(), [2]);
        assert_eq!(rig.target.captures.load(Ordering::SeqCst), 2);
        rig.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_at_end_renders_once_for_the_new_app_and_counts_the_text_it_delivered() {
    use crate::{ipc::PersonalRules, text::LexiconEntry};
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let word = AppIdentity {
        id: "winword".into(),
        name: "Word".into(),
    };
    let settings = Settings {
        profile: RenderProfile::Faithful,
        insertion_target: InsertionTarget::CursorAtEnd,
        app_styles: vec![AppStyle {
            // Deliberately use an older display name: only the ID should match.
            app: AppIdentity {
                name: "Microsoft Word".into(),
                ..word.clone()
            },
            profile: Some(RenderProfile::Natural),
            text: None,
            rambler_instructions: None,
        }],
        ..Settings::default()
    };
    rig.ctl.apply_settings(settings.clone());
    rig.ctl.apply_personal_rules(Arc::new(PersonalRules {
        lexicon: vec![LexiconEntry {
            id: "test".into(),
            heard: "passage".into(),
            written: "résultat final".into(),
            enabled: true,
            apply_in_faithful: false,
        }],
        expressions: vec![],
        unreadable: false,
    }));
    let take = rig.listening().await;
    rig.ctl.apply_settings(Settings {
        app_styles: vec![],
        ..settings
    });
    *rig.target.verdict.lock().unwrap() = eligible_in(2, word.clone());
    rig.target.change(TargetChange::FocusMoved);
    rig.mic.feed(&[0; 975]);
    rig.ctl.hotkey(KeyEdge::Released);
    rig.ctl.finish(take);
    assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Inserted));
    let expected = "Premier résultat final.";
    assert_eq!(*rig.inserted.0.lock().unwrap(), [expected]);
    assert_eq!(*rig.inserted.1.lock().unwrap(), [2]);
    assert_eq!(
        rig.ctl.draft().await.unwrap().full_text.as_deref(),
        Some(expected)
    );
    assert_eq!(rig.ctl.known_apps().await.unwrap(), [word]);
    assert_eq!(
        rig.ctl.activity().await.unwrap().apps.unwrap(),
        [crate::ipc::AppWords {
            id: "winword".into(),
            app: "Word".into(),
            words: 3,
        }]
    );
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_at_end_never_retargets_an_explicit_sambler_destination() {
    for in_app in [false, true] {
        let rig = Rig::new(Gesture::Hold, false, None).await;
        rig.ctl.apply_settings(Settings {
            always_keep_in_sambler: !in_app,
            insertion_target: InsertionTarget::CursorAtEnd,
            ..Settings::default()
        });
        *rig.target.verdict.lock().unwrap() = TargetVerdict::Uncertain {
            reason: UncertainReason::Selection,
        };
        let take = if in_app {
            rig.ctl.dictate_in_sambler();
            let ui = wait(&rig.ctl, |s| {
                s.phase == Phase::Listening && s.destination.is_some()
            })
            .await;
            bounded(rig.mic.ready.notified()).await;
            ui.take.unwrap()
        } else {
            rig.listening().await
        };
        *rig.target.verdict.lock().unwrap() = eligible_at(2);
        rig.mic.feed(&[0; 975]);
        rig.ctl.finish(take);
        assert_eq!(
            rig.idle().await.last_outcome,
            Some(TakeOutcome::KeptInSambler {
                reason: KeptReason::UncertainTarget {
                    reason: UncertainReason::Selection
                },
            })
        );
        assert!(rig.inserted.1.lock().unwrap().is_empty());
        assert_eq!(rig.target.captures.load(Ordering::SeqCst), 1);
        rig.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_at_end_keeps_text_when_end_capture_has_no_eligible_field() {
    for verdict in [
        TargetVerdict::Sambler,
        TargetVerdict::Uncertain {
            reason: UncertainReason::ReadOnly,
        },
    ] {
        let rig = Rig::new(Gesture::Hold, false, None).await;
        rig.ctl.apply_settings(Settings {
            insertion_target: InsertionTarget::CursorAtEnd,
            ..Settings::default()
        });
        rig.listening().await;
        *rig.target.verdict.lock().unwrap() = verdict;
        rig.target.change(TargetChange::FocusMoved);
        rig.mic.feed(&[0; 975]);
        rig.ctl.hotkey(KeyEdge::Released);
        assert_eq!(
            rig.idle().await.last_outcome,
            Some(TakeOutcome::CopiedToClipboard)
        );
        assert_eq!(*rig.copied.0.lock().unwrap(), [FIRST]);
        assert_eq!(
            rig.ctl.draft().await.unwrap().full_text.as_deref(),
            Some(FIRST)
        );
        assert!(rig.inserted.1.lock().unwrap().is_empty());
        assert_eq!(rig.target.captures.load(Ordering::SeqCst), 2);
        rig.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn end_capture_respects_protected_focus_and_cancellation() {
    for cancel in [false, true] {
        let rig = Rig::new(Gesture::Hold, false, None).await;
        rig.ctl.apply_settings(Settings {
            insertion_target: InsertionTarget::CursorAtEnd,
            ..Settings::default()
        });
        let take = rig.listening().await;
        let release = rig.delay_target(eligible_at(2));
        rig.target.change(TargetChange::FocusMoved);
        rig.mic.feed(&[0; 975]);
        rig.ctl.hotkey(KeyEdge::Released);
        bounded(rig.target.capturing_delayed.notified()).await;
        if cancel {
            rig.ctl.cancel(Some(take));
            assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Cancelled));
            release.send(()).unwrap(); // An eligible result arrives for the stale take.
        } else {
            *rig.target.verdict.lock().unwrap() = TargetVerdict::Protected;
            release.send(()).unwrap();
            assert_eq!(
                rig.idle().await.last_outcome,
                Some(TakeOutcome::KeptInSambler {
                    reason: KeptReason::TargetChanged {
                        change: TargetChange::Protected
                    },
                })
            );
        }
        assert!(rig.ctl.recent_drafts().await.is_empty());
        assert_eq!(rig.ctl.stats().await.unwrap(), UsageStats::default());
        bounded(rig.ctl.shutdown()).await;
        assert!(rig.inserted.1.lock().unwrap().is_empty());
        assert_eq!(rig.target.captures.load(Ordering::SeqCst), 2);
        rig.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn toggle_ignores_repeat_then_finishes_on_next_physical_press() {
    let rig = Rig::new(Gesture::Toggle, false, None).await;
    rig.listening().await;
    rig.ctl.hotkey(KeyEdge::Pressed);
    rig.ctl.hotkey(KeyEdge::Released);
    // Ordered read as a barrier after both edges.
    assert!(rig.ctl.draft().await.is_none());
    assert_eq!(rig.ctl.state().borrow().phase, Phase::Listening);
    rig.mic.feed(&[0; 1000]);
    rig.ctl.hotkey(KeyEdge::Pressed);
    assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Inserted));
    assert_eq!(rig.mic.stop_count.load(Ordering::SeqCst), 1);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn consent_lock_and_protected_focus_interrupt_active_takes() {
    for (action, reason) in [
        (0, InterruptReason::ConsentWithdrawn),
        (1, InterruptReason::SystemInterrupted),
        (2, InterruptReason::SystemInterrupted),
    ] {
        let rig = Rig::new(Gesture::Hold, false, None).await;
        rig.listening().await;
        rig.mic.feed(&[0; 975]);
        rig.ctl.hotkey(KeyEdge::Released);
        assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Inserted));
        rig.listening().await;
        match action {
            0 => rig.ctl.set_consent(false),
            1 => rig.ctl.system(SystemEvent::SessionLocked),
            _ => rig.target.change(TargetChange::Protected),
        }
        assert_eq!(rig.idle().await.last_outcome, interrupted(reason, false));
        if action == 0 {
            assert_eq!(
                rig.ctl.state().borrow().availability,
                Availability::NeedsConsent
            );
        }
        if action == 1 {
            assert!(rig.ctl.draft().await.is_none());
        }
        bounded(rig.ctl.shutdown()).await;
        assert_eq!(rig.mic.abort_count.load(Ordering::SeqCst), 1);
        assert_eq!(rig.requests.load(Ordering::SeqCst), 1);
        rig.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn protected_verdict_aborts_buffered_mic_without_a_dictation_request() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let verdict = rig.delay_target(TargetVerdict::Protected);
    rig.hotkey_with_mic().await;
    rig.mic.feed(&[42; 4_800]);
    assert!(rig.ctl.state().borrow().destination.is_none());
    assert_eq!(rig.requests.load(Ordering::SeqCst), 0);
    verdict.send(()).unwrap();
    assert_eq!(
        rig.idle().await.last_outcome,
        Some(TakeOutcome::Refused {
            reason: RefusalReason::ProtectedField,
        })
    );
    assert!(rig.ctl.recent_drafts().await.is_empty());
    assert_eq!(rig.ctl.stats().await.unwrap(), UsageStats::default());
    bounded(rig.ctl.shutdown()).await;
    assert_eq!(rig.mic.abort_count.load(Ordering::SeqCst), 1);
    assert_eq!(rig.requests.load(Ordering::SeqCst), 0);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uncertain_verdict_and_explicit_start_keep_results_in_sambler() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    *rig.target.verdict.lock().unwrap() = TargetVerdict::Uncertain {
        reason: UncertainReason::Selection,
    };
    rig.listening().await;
    rig.mic.feed(&[0; 975]);
    rig.ctl.hotkey(KeyEdge::Released);
    assert_eq!(
        rig.idle().await.last_outcome,
        Some(TakeOutcome::CopiedToClipboard)
    );
    assert_eq!(*rig.copied.0.lock().unwrap(), [FIRST]);
    assert_eq!(
        rig.ctl.draft().await.unwrap().full_text.as_deref(),
        Some(FIRST)
    );

    let verdict = rig.delay_target(TargetVerdict::Sambler);
    rig.ctl.dictate_in_sambler();
    let id = wait(&rig.ctl, |s| {
        s.phase == Phase::Listening && s.destination.is_none()
    })
    .await
    .take
    .unwrap();
    bounded(rig.mic.ready.notified()).await;
    rig.mic.feed(&[0; 975]);
    verdict.send(()).unwrap();
    rig.ctl.finish(id);
    assert_eq!(
        rig.idle().await.last_outcome,
        Some(TakeOutcome::KeptInSambler {
            reason: KeptReason::SamblerDestination,
        })
    );
    assert_eq!(
        rig.ctl.draft().await.unwrap().full_text.as_deref(),
        Some(SECOND)
    );
    assert!(rig.inserted.0.lock().unwrap().is_empty());
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn release_stops_the_mic_without_waiting_for_the_target_and_preserves_its_tail() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let verdict = rig.delay_target(eligible());
    rig.hotkey_with_mic().await;
    rig.mic.feed(&[42; 1_033]); // 1,104 total: a full chunk and a partial tail.
    rig.ctl.hotkey(KeyEdge::Released);
    wait(&rig.ctl, |s| s.phase == Phase::Finalizing).await;
    bounded(async {
        while rig.mic.stop_count.load(Ordering::SeqCst) == 0 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(rig.requests.load(Ordering::SeqCst), 0);
    verdict.send(()).unwrap();
    assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Inserted));
    assert_eq!(rig.uploaded_samples.load(Ordering::SeqCst), 1_104 + PADDING);
    assert_eq!(*rig.inserted.0.lock().unwrap(), [FIRST]);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_before_the_verdict_drops_buffered_audio_and_ignores_the_late_result() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let verdict = rig.delay_target(eligible());
    let take = rig.hotkey_with_mic().await;
    rig.mic.feed(&[42; 4_800]);
    rig.ctl.cancel(Some(take));
    assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Cancelled));
    verdict.send(()).unwrap();
    bounded(rig.ctl.shutdown()).await;
    assert_eq!(rig.mic.abort_count.load(Ordering::SeqCst), 1);
    assert_eq!(rig.requests.load(Ordering::SeqCst), 0);
    assert!(rig.inserted.0.lock().unwrap().is_empty());
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_verdict_does_not_lose_the_first_frame_or_any_of_1500_ms_of_pcm() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let verdict = rig.delay_target(eligible());
    rig.hotkey_with_mic().await;
    for _ in 0..10 {
        rig.mic.feed(&[42; 7_200]);
        sleep(Duration::from_millis(150)).await;
        let ui = rig.ctl.state();
        assert_eq!(ui.borrow().phase, Phase::Listening);
        assert!(ui.borrow().destination.is_none());
    }
    rig.mic.feed(&[42]); // 72,072 samples including the fake mic's first callback.
    assert_eq!(rig.requests.load(Ordering::SeqCst), 0);
    verdict.send(()).unwrap();
    rig.ctl.hotkey(KeyEdge::Released);
    assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Inserted));
    assert_eq!(rig.requests.load(Ordering::SeqCst), 1);
    assert_eq!(
        rig.uploaded_samples.load(Ordering::SeqCst),
        72_072 + PADDING
    );
    let stats = rig.ctl.stats().await.unwrap();
    assert_eq!(stats.words_total, 2);
    assert_eq!(stats.takes_total, 1);
    assert!(stats.average_wpm.is_some_and(|wpm| (1..=80).contains(&wpm)));
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sdk_access_refusal_is_not_automatically_retried() {
    let rig = Rig::new(Gesture::Hold, true, Some(Code::PermissionDenied)).await;
    rig.listening().await;
    rig.mic.feed(&[0; 4800]);
    bounded(rig.second.notified()).await;
    rig.ctl.hotkey(KeyEdge::Released);
    assert_eq!(
        rig.idle().await.last_outcome,
        interrupted(InterruptReason::AccessRefused, true)
    );
    assert_eq!(
        rig.ctl.state().borrow().availability,
        Availability::Unavailable {
            reason: UnavailableReason::AccessRefused
        }
    );
    rig.ctl.hotkey(KeyEdge::Pressed);
    wait(&rig.ctl, |s| {
        s.last_outcome
            == Some(TakeOutcome::Refused {
                reason: RefusalReason::Unavailable {
                    reason: UnavailableReason::AccessRefused,
                },
            })
    })
    .await;
    assert_eq!(rig.mic.opened.load(Ordering::SeqCst), 1);
    rig.ctl.retry_connection();
    wait(&rig.ctl, |s| s.availability == Availability::Ready).await;
    assert_eq!(rig.peer.accepted_connections(), 2);
    assert_eq!(rig.requests.load(Ordering::SeqCst), 2);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn late_a_cannot_insert_or_cancel_b_and_duplicate_stop_inserts_b_once() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let a = rig.listening().await;
    let stale_callback = rig.target.change.lock().unwrap().clone().unwrap();
    let stale_callback = stale_callback.lock().unwrap().take().unwrap();
    rig.ctl.cancel(Some(a));
    rig.ctl.hotkey(KeyEdge::Released);
    assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Cancelled));
    let b = rig.listening().await;
    stale_callback(TargetChange::Protected);
    rig.ctl.inbox.send(Command::Input(Input::Delivered(
        a,
        segment(0, 0..160, "Too late"),
    )));
    rig.ctl
        .inbox
        .send(Command::Input(Input::Collection(a, Ok(()))));
    rig.ctl.finish(a);
    rig.ctl.cancel(Some(a));
    rig.mic.feed(&[0; 975]);
    rig.ctl.finish(b);
    rig.ctl.finish(b);
    assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Inserted));
    assert_eq!(*rig.inserted.0.lock().unwrap(), [FIRST]);
    assert_eq!(
        rig.ctl.draft().await.unwrap().full_text.as_deref(),
        Some(FIRST)
    );
    bounded(rig.ctl.shutdown()).await;
    assert_eq!(rig.mic.stop_count.load(Ordering::SeqCst), 1);
    assert_eq!(rig.mic.abort_count.load(Ordering::SeqCst), 1);
    assert_eq!(rig.requests.load(Ordering::SeqCst), 1);
    rig.close().await;
}

#[test]
fn original_app_overrides_the_profile_or_only_the_listed_text_options() {
    for (profile, text, expected, expected_profile) in [
        (
            Some(RenderProfile::Faithful),
            None,
            "bonjour,,monsieur",
            RenderProfile::Faithful,
        ),
        (
            None,
            Some(TextOptionsPatch {
                sentence_case: Some(false),
                ..Default::default()
            }),
            "bonjour, monsieur",
            RenderProfile::Natural,
        ),
    ] {
        let mut state = ready();
        state.use_profile(Arc::new(crate::ipc::PersonalRules {
            lexicon: vec![],
            expressions: vec![],
            unreadable: false,
        }));
        state.step(
            Input::Settings(Settings {
                app_styles: vec![AppStyle {
                    app: notepad(),
                    profile,
                    text,
                    rambler_instructions: None,
                }],
                ..Settings::default()
            }),
            at(0),
        );
        let id = start(&mut state, 0);
        state.step(
            Input::Delivered(id, segment(0, 0..100, "bonjour,,monsieur")),
            at(1),
        );
        state.step(Input::Finish(id), at(2));
        state.step(Input::MicFree(id), at(3));
        let effects = state.step(Input::Collection(id, Ok(())), at(4));
        let [Effect::Insert(_, request)] = effects.as_slice() else {
            panic!("expected insertion")
        };
        assert_eq!(&*request.initial.as_ref().unwrap().text, expected);
        let completed = state.step(attempt(id, request, InsertOutcome::Delivered), at(5));
        let [Effect::Completed(completion), Effect::Retire(_)] = completed.as_slice() else {
            panic!("expected completion")
        };
        assert_eq!(completion.delivered_app, Some(notepad()));
        assert_eq!(
            completion.archive.as_ref().unwrap().profile,
            expected_profile
        );
        assert_eq!(state.draft().unwrap().full_text.as_deref(), Some(expected));
    }
}

#[test]
fn incomplete_or_refused_insertion_does_not_attribute_words_to_the_app() {
    for outcome in [
        InsertOutcome::Partial,
        InsertOutcome::NotWritten {
            reason: crate::ports::NotWrittenReason::Refused,
        },
    ] {
        let mut state = ready();
        let id = start(&mut state, 0);
        state.step(Input::Delivered(id, segment(0, 0..100, FIRST)), at(1));
        state.step(Input::Finish(id), at(2));
        state.step(Input::MicFree(id), at(3));
        let effects = state.step(Input::Collection(id, Ok(())), at(4));
        let [Effect::Insert(_, request)] = effects.as_slice() else {
            panic!("expected insertion")
        };
        let completed = state.step(attempt(id, request, outcome), at(5));
        assert!(
            matches!(completed.as_slice(), [Effect::Completed(c), Effect::Retire(_)] if c.words == 2 && c.delivered_app.is_none())
        );
    }
}

#[test]
fn frozen_rules_render_the_draft_insertion_and_archive_identically() {
    use crate::{ipc::PersonalRules, text::LexiconEntry};
    let rules = |written: &str| {
        Arc::new(PersonalRules {
            lexicon: vec![LexiconEntry {
                id: "test".into(),
                heard: "texte".into(),
                written: written.into(),
                enabled: true,
                apply_in_faithful: true,
            }],
            expressions: vec![],
            unreadable: false,
        })
    };
    let mut state = ready();
    state.use_profile(rules("Ancienne règle"));
    let id = start(&mut state, 0);
    state.step(Input::PersonalRules(rules("Nouvelle règle")), at(1));
    state.step(Input::Delivered(id, segment(0, 0..100, "texte")), at(1));
    state.step(Input::Finish(id), at(2));
    state.step(Input::MicFree(id), at(3));
    let effects = state.step(Input::Collection(id, Ok(())), at(4));
    let [Effect::Insert(take, request)] = effects.as_slice() else {
        panic!("expected insertion")
    };
    let text = &request.initial.as_ref().unwrap().text;
    assert_eq!(*take, id);
    assert_eq!(&**text, "Ancienne règle");
    assert!(state.draft().is_none()); // Not committed until the one attempt settles.
    let completed = state.step(attempt(id, request, InsertOutcome::Delivered), at(5));
    let [Effect::Completed(completion), Effect::Retire(_)] = completed.as_slice() else {
        panic!("expected completion only after insertion settled");
    };
    assert_eq!(completion.words, 2);
    assert_eq!(completion.listening_ms, 2);
    let value = completion.archive.as_ref().unwrap();
    assert_eq!(value.id, id);
    assert_eq!(value.created, at(4).unix);
    assert!(Arc::ptr_eq(&value.text, text));
    assert_eq!(
        state.draft().unwrap().full_text.as_deref(),
        Some("Ancienne règle")
    );
    state.step(Input::Hotkey(KeyEdge::Released), at(5));
    let next = start(&mut state, 6);
    state.step(Input::Delivered(next, segment(0, 0..100, "texte")), at(7));
    state.step(Input::Finish(next), at(7));
    state.step(Input::MicFree(next), at(8));
    let effects = state.step(Input::Collection(next, Ok(())), at(9));
    let [Effect::Insert(_, request)] = effects.as_slice() else {
        panic!("expected insertion")
    };
    assert_eq!(&*request.initial.as_ref().unwrap().text, "Nouvelle règle");
    assert!(matches!(
        state.step(attempt(next, request, InsertOutcome::Delivered), at(10)).as_slice(),
        [Effect::Completed(completion), Effect::Retire(_)]
        if completion.archive.as_ref().is_some_and(|value| &*value.text == "Nouvelle règle")
    ));
}

fn attempt(id: TakeId, request: &InsertionRequest, outcome: InsertOutcome) -> Input {
    let InsertionPlan::Original(field) = &request.plan else {
        panic!("expected original field")
    };
    Input::Insertion(
        id,
        Ok(InsertionResult::Attempted {
            rendered: request.initial.as_ref().unwrap().clone(),
            outcome,
            app: field.app.clone(),
        }),
        Fallback::default(),
    )
}

fn at(mono: u64) -> Now {
    Now {
        mono,
        unix: 1_700_000_000_000 + mono,
    }
}

fn ready() -> State {
    let mut state = State::new(
        Settings {
            profile: RenderProfile::Faithful,
            ..Settings::default()
        },
        true,
        true,
    );
    state.step(Input::Retry, at(0));
    state.step(Input::Connected(1, Ok(())), at(0));
    state
}

fn start(state: &mut State, time: u64) -> TakeId {
    state.step(Input::Hotkey(KeyEdge::Pressed), at(time));
    let id = state.take_id().unwrap();
    state.step(Input::Target(id, Ok(eligible())), at(time));
    state.step(Input::MicOpened(id), at(time));
    state.step(
        Input::Tick {
            last_frame: Some(time),
        },
        at(time),
    );
    id
}

fn segment(index: usize, range: std::ops::Range<u64>, text: &str) -> Segment {
    Segment {
        index,
        range,
        part: crate::ipc::DraftPart {
            status: PartStatus::Admitted,
            text: Some(text.into()),
        },
        text_missing: false,
        level: 0,
    }
}

fn textless(index: usize, status: PartStatus, text_missing: bool) -> Segment {
    let start = index as u64 * 100;
    Segment {
        index,
        range: start..start + 100,
        part: crate::ipc::DraftPart { status, text: None },
        text_missing,
        level: 0,
    }
}

/// Deliver these segments to one take, then end it.
fn collect(segments: Vec<Segment>) -> (State, Vec<Effect>) {
    let mut state = ready();
    let id = start(&mut state, 0);
    state.step(Input::Finish(id), at(1));
    for segment in segments {
        state.step(Input::Delivered(id, segment), at(2));
    }
    state.step(Input::Collection(id, Ok(())), at(3));
    let effects = state.step(Input::MicFree(id), at(4));
    (state, effects)
}

#[test]
fn a_silent_segment_does_not_hold_back_the_text_of_the_others() {
    let silent = |index| textless(index, PartStatus::NoText, false);
    for segments in [
        vec![segment(0, 0..100, "Said."), silent(1)],
        vec![silent(0), segment(1, 100..200, "Said.")],
        vec![silent(0), segment(1, 100..200, "Said."), silent(2)],
    ] {
        let (_, effects) = collect(segments);
        let [Effect::Insert(_, request)] = effects.as_slice() else {
            panic!("expected insertion")
        };
        assert_eq!(&*request.initial.as_ref().unwrap().text, "Said.");
    }

    // Nothing was said at all.
    let (state, effects) = collect(vec![silent(0), silent(1)]);
    assert!(!effects.iter().any(|e| matches!(e, Effect::Insert(..))));
    assert_eq!(state.ui(at(4)).last_outcome, Some(TakeOutcome::NoText));
}

#[test]
fn a_segment_as_loud_as_the_voice_but_without_text_is_a_hole() {
    let leveled = |level, segment| Segment { level, ..segment };
    let silent = |level| leveled(level, textless(1, PartStatus::NoText, false));
    // (voice of the segment with text, the one without, is it a hole?)
    for (voice, other, hole) in [
        (1_000, 900, true),
        (1_000, 500, true),
        (1_000, 60, false),
        (1_000, 0, false),
        // Too short to compare with.
        (0, 60, false),
    ] {
        let (_, effects) = collect(vec![
            leveled(voice, segment(0, 0..100, "Said.")),
            silent(other),
        ]);
        let inserted = effects.iter().any(|e| matches!(e, Effect::Insert(..)));
        assert_eq!(inserted, !hole, "{voice} {other}");
    }
}

#[test]
fn a_line_break_said_alone_is_a_text() {
    let mut state = ready();
    // The spoken commands are off in the faithful profile.
    state.step(Input::Settings(Settings::default()), at(0));
    let id = start(&mut state, 0);
    state.step(
        Input::Delivered(id, segment(0, 0..100, "Nouvelle ligne.")),
        at(1),
    );
    state.step(Input::Finish(id), at(2));
    state.step(Input::MicFree(id), at(3));
    let effects = state.step(Input::Collection(id, Ok(())), at(4));
    let [Effect::Insert(_, request)] = effects.as_slice() else {
        panic!("expected insertion")
    };
    assert_eq!(&*request.initial.as_ref().unwrap().text, "\n");
}

/// Both fingers down, a sentence, both up, all while the last take was ending.
#[test]
fn a_sentence_said_too_soon_is_not_lost_without_a_word() {
    for (held, outcome) in [
        (
            1_200,
            TakeOutcome::Refused {
                reason: RefusalReason::Busy,
            },
        ),
        // A mere tap says nothing.
        (80, TakeOutcome::Inserted),
    ] {
        let mut state = ready();
        let id = start(&mut state, 0);
        state.step(Input::Delivered(id, segment(0, 0..100, "Un")), at(50));
        state.step(Input::Hotkey(KeyEdge::Released), at(100));
        state.step(Input::MicFree(id), at(110));
        state.step(Input::Hotkey(KeyEdge::Pressed), at(120));
        state.step(Input::Hotkey(KeyEdge::Released), at(120 + held));
        let effects = state.step(Input::Collection(id, Ok(())), at(1_400));
        let [Effect::Insert(_, request)] = effects.as_slice() else {
            panic!("expected insertion")
        };
        state.step(attempt(id, request, InsertOutcome::Delivered), at(1_410));
        assert_eq!(state.ui(at(1_410)).last_outcome, Some(outcome));
    }
}

/// The next take starts in the step that ends the first one: nobody could see
/// that its text went to the clipboard.
#[test]
fn a_text_not_written_before_a_chained_take_is_told_after_it() {
    for cancelled in [false, true] {
        chained_after_a_copy(cancelled);
    }
}

fn chained_after_a_copy(cancelled: bool) {
    let mut state = ready();
    let first = start(&mut state, 0);
    state.step(Input::Delivered(first, segment(0, 0..100, "Un")), at(50));
    state.step(Input::Hotkey(KeyEdge::Released), at(100));
    state.step(Input::MicFree(first), at(110));
    state.step(Input::Hotkey(KeyEdge::Pressed), at(120));
    state.step(Input::Collection(first, Ok(())), at(130));
    let held = Err(KeptReason::NotWritten {
        reason: crate::ports::NotWrittenReason::ModifiersHeld,
    });
    let copied = Fallback {
        copied: true,
        waiting: false,
    };
    state.step(Input::Insertion(first, held, copied), at(140));
    let next = state.take_id().unwrap();
    assert_ne!(next, first);
    assert_eq!(state.ui(at(140)).last_outcome, None);
    if cancelled {
        state.step(Input::Cancel(Some(next)), at(150));
        assert_eq!(
            state.ui(at(150)).last_outcome,
            Some(TakeOutcome::CopiedToClipboard)
        );
        return;
    }
    state.step(Input::Target(next, Ok(eligible())), at(150));
    state.step(Input::MicOpened(next), at(150));
    state.step(
        Input::Tick {
            last_frame: Some(150),
        },
        at(150),
    );
    state.step(Input::Delivered(next, segment(0, 0..100, "Deux")), at(160));
    state.step(Input::Hotkey(KeyEdge::Released), at(170));
    state.step(Input::MicFree(next), at(180));
    let effects = state.step(Input::Collection(next, Ok(())), at(190));
    let [Effect::Insert(_, request)] = effects.as_slice() else {
        panic!("expected insertion")
    };
    state.step(attempt(next, request, InsertOutcome::Delivered), at(200));
    assert_eq!(
        state.ui(at(200)).last_outcome,
        Some(TakeOutcome::CopiedToClipboard)
    );
}

#[test]
fn a_segment_that_may_hide_words_still_holds_the_take_back() {
    for (status, text_missing) in [
        (PartStatus::NoText, true),
        (PartStatus::Blocked, false),
        (PartStatus::NeedsReview, false),
        (PartStatus::Missing, false),
    ] {
        let (state, effects) = collect(vec![
            segment(0, 0..100, "Said."),
            textless(1, status, text_missing),
        ]);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Insert(..))));
        assert!(!effects.iter().any(|e| matches!(e, Effect::Completed(_))));
        let draft = state.draft().unwrap();
        assert_eq!(draft.full_text, None);
        assert_eq!(draft.parts[0].text.as_deref(), Some("Said."));
        assert_eq!(draft.parts.len(), 2);
    }
}

#[test]
fn the_microphone_gets_longer_to_open_while_the_user_is_asked_for_permission() {
    let tick = || Input::Tick { last_frame: None };
    for (asked, budget) in [(false, OPEN_MS), (true, OPEN_PERMISSION_MS)] {
        let mut state = ready();
        state.step(Input::Hotkey(KeyEdge::Pressed), at(0));
        let id = state.take_id().unwrap();
        if asked {
            // Someone else's question changes nothing.
            state.step(Input::PermissionPending(TakeId(id.0 + 1)), at(0));
            state.step(Input::PermissionPending(id), at(0));
        }
        state.step(tick(), at(budget - 1));
        assert_eq!(state.take_id(), Some(id), "{asked}");
        assert_eq!(state.ui(at(budget - 1)).phase, Phase::Preparing);
        state.step(tick(), at(budget));
        assert_ne!(state.ui(at(budget)).phase, Phase::Preparing);
        assert!(state.ui(at(budget)).last_outcome.is_some());
    }
    // 4 s to open and 3 s to deliver the first audio; 30 s to answer.
    const { assert!(OPEN_MS > 7_000 && OPEN_PERMISSION_MS > 30_000) };
}

#[test]
fn cancel_a_start_b_late_a_and_double_stop_b_produce_one_insertion_effect() {
    let mut state = ready();
    let a = start(&mut state, 0);
    state.step(Input::Delivered(a, segment(0, 0..100, "A")), at(1));
    state.step(Input::Cancel(Some(a)), at(1));
    state.step(Input::Hotkey(KeyEdge::Released), at(1));
    state.step(Input::MicFree(a), at(2));
    let b = start(&mut state, 3);
    for event in [
        Input::Delivered(a, segment(1, 100..200, "Too late")),
        Input::Collection(a, Ok(())),
        Input::TargetChanged(a, TargetChange::Protected),
        Input::MicFault(a, InterruptReason::MicrophoneStalled),
        Input::Cancel(Some(a)),
        Input::Finish(a),
    ] {
        assert!(state.step(event, at(4)).is_empty());
    }
    assert!(
        matches!(state.step(Input::Finish(b), at(4)).as_slice(), [Effect::Stop(id)] if *id == b)
    );
    assert!(state.step(Input::Finish(b), at(5)).is_empty());
    state.step(Input::Delivered(b, segment(0, 0..100, "Only B")), at(5));
    state.step(Input::Delivered(b, segment(0, 0..100, "Duplicate")), at(5));
    assert!(state.step(Input::Collection(b, Ok(())), at(5)).is_empty());
    let effects = state.step(Input::MicFree(b), at(6));
    let [Effect::Insert(id, request)] = effects.as_slice() else {
        panic!("expected insertion")
    };
    assert_eq!(*id, b);
    assert_eq!(&*request.initial.as_ref().unwrap().text, "Only B");
    assert!(state.step(Input::Collection(b, Ok(())), at(7)).is_empty());
    state.step(attempt(b, request, InsertOutcome::Delivered), at(7));
    assert_eq!(state.ui(at(7)).last_outcome, Some(TakeOutcome::Inserted));
    assert_eq!(state.draft().unwrap().full_text.as_deref(), Some("Only B"));
    state.step(Input::Tick { last_frame: None }, at(600_006));
    assert!(state.draft().is_some());
    state.step(Input::Tick { last_frame: None }, at(600_007));
    assert!(state.draft().is_none());
}

#[test]
fn cancelling_during_insertion_does_not_archive_or_keep_the_draft() {
    let mut state = ready();
    state.use_profile(Arc::new(crate::ipc::PersonalRules {
        lexicon: vec![],
        expressions: vec![],
        unreadable: false,
    }));
    let id = start(&mut state, 0);
    state.step(Input::Delivered(id, segment(0, 0..100, "Private")), at(1));
    state.step(Input::Finish(id), at(2));
    state.step(Input::MicFree(id), at(3));
    let effects = state.step(Input::Collection(id, Ok(())), at(4));
    let [Effect::Insert(take, request)] = effects.as_slice() else {
        panic!("expected insertion")
    };
    assert_eq!(*take, id);
    state.step(Input::Cancel(Some(id)), at(5));
    assert!(state.draft().is_none());
    assert!(
        state
            .step(attempt(id, request, InsertOutcome::Delivered), at(6))
            .is_empty()
    );
}

#[test]
fn always_keep_hotkey_still_watches_for_protected_focus() {
    let mut state = ready();
    state.step(
        Input::Settings(Settings {
            always_keep_in_sambler: true,
            ..Settings::default()
        }),
        at(0),
    );
    let effects = state.step(Input::Hotkey(KeyEdge::Pressed), at(1));
    let id = state.take_id().unwrap();
    assert_eq!(state.ui(at(1)).phase, Phase::Preparing);
    assert!(
        matches!(effects.as_slice(), [Effect::Probe(take), Effect::Open { .. }] if *take == id)
    );
    state.step(Input::Target(id, Ok(eligible())), at(2));
    state.step(Input::MicOpened(id), at(3));
    assert_eq!(state.ui(at(3)).phase, Phase::Listening);
    state.step(Input::TargetChanged(id, TargetChange::Protected), at(4));
    assert_eq!(
        state.ui(at(4)).last_outcome,
        interrupted(InterruptReason::SystemInterrupted, false)
    );
}

#[test]
fn recents_cap_at_five_expire_individually_and_clear_on_privacy_events() {
    use std::mem::discriminant;
    for clear in [
        Input::System(SystemEvent::SessionLocked),
        Input::System(SystemEvent::Suspending),
        Input::Shutdown,
    ] {
        let mut state = ready();
        state.step(
            Input::Settings(Settings {
                draft_minutes: 1,
                ..Settings::default()
            }),
            at(0),
        );
        let mut ids = Vec::new();
        for time in (0..6).map(|i| 1_000 * i) {
            state.step(Input::StartInternal, at(time));
            let id = state.take_id().unwrap();
            ids.push(id);
            state.step(Input::MicOpened(id), at(time));
            state.step(Input::Target(id, Ok(TargetVerdict::Sambler)), at(time));
            state.step(
                Input::Delivered(id, segment(0, 0..100, "L’été, 中文!")),
                at(time + 10),
            );
            state.step(Input::Finish(id), at(time + 20));
            state.step(Input::MicFree(id), at(time + 30));
            let effects = state.step(Input::Collection(id, Ok(())), at(time + 40));
            assert!(
                matches!(effects.as_slice(), [Effect::Completed(c), Effect::Retire(_)] if c.words == 3 && c.listening_ms == 20)
            );
        }
        let ids_in_ram = |state: &State| {
            state
                .recent_drafts()
                .into_iter()
                .map(|d| d.meta.take)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids_in_ram(&state), [ids[5], ids[4], ids[3], ids[2], ids[1]]);

        state.step(Input::StartInternal, at(6_000));
        state.step(Input::Cancel(None), at(6_010));
        assert_eq!(state.ui(at(6_010)).recent_count, 5);
        state.step(Input::Cancel(Some(ids[3])), at(6_020));
        assert_eq!(ids_in_ram(&state), [ids[5], ids[4], ids[2], ids[1]]);
        state.step(Input::Tick { last_frame: None }, at(61_040));
        assert_eq!(ids_in_ram(&state), [ids[5], ids[4], ids[2]]);
        assert_eq!(state.ui(at(61_040)).draft.unwrap().take, ids[5]);
        let kind = discriminant(&clear);
        state.step(clear, at(61_041));
        assert!(ids_in_ram(&state).is_empty(), "privacy event {kind:?}");
    }
}

#[test]
fn gaps_and_ambiguous_number_boundaries_never_insert() {
    for (index, begin) in [(2, 150), (1, 100)] {
        let mut state = ready();
        let id = start(&mut state, 0);
        state.step(Input::Delivered(id, segment(0, 0..100, "3.")), at(1));
        state.step(
            Input::Delivered(id, segment(index, begin..200, "14")),
            at(2),
        );
        state.step(Input::Finish(id), at(3));
        state.step(Input::MicFree(id), at(4));
        assert!(
            matches!(state.step(Input::Collection(id, Ok(())), at(5)).as_slice(), [Effect::Retire(take)] if *take == id)
        );
        assert_eq!(
            state.ui(at(5)).last_outcome,
            Some(TakeOutcome::KeptInSambler {
                reason: KeptReason::Incomplete
            })
        );
        assert_eq!(state.draft().unwrap().full_text, None);
    }
}

#[test]
fn duration_limit_finishes_and_never_mistakes_a_dead_mic_for_eof() {
    let mut state = ready();
    let id = start(&mut state, 0);
    assert!(
        matches!(state.step(Input::Tick { last_frame: Some(299_980) }, at(300_000)).as_slice(), [Effect::Stop(take)] if *take == id)
    );
    assert_eq!(
        state.ui(at(300_000)).last_outcome,
        interrupted(InterruptReason::DurationLimit, false)
    );
    let mut stalled = ready();
    let id = start(&mut stalled, 0);
    assert!(
        matches!(stalled.step(Input::Tick { last_frame: Some(299_000) }, at(300_000)).as_slice(), [Effect::Retire(take)] if *take == id)
    );
    assert_eq!(
        stalled.ui(at(300_000)).last_outcome,
        interrupted(InterruptReason::MicrophoneStalled, false)
    );
}

#[test]
fn preparing_transitions_to_listening_on_mic_opened_with_stable_ui_state() {
    let mut state = ready();
    state.step(Input::Hotkey(KeyEdge::Pressed), at(10));
    let id = state.take_id().unwrap();
    let prep = state.ui(at(10));
    assert_eq!(prep.phase, Phase::Preparing);
    assert_eq!(prep.listening_ms, None);
    assert_eq!(prep.listening_started_at_ms, None);

    state.step(Input::MicOpened(id), at(45));
    let listen_a = state.ui(at(45));
    assert_eq!(listen_a.phase, Phase::Listening);
    assert_eq!(listen_a.listening_ms, Some(0));
    assert_eq!(listen_a.listening_started_at_ms, Some(at(45).unix));

    // Subsequent ticks during Listening must NOT churn UiState.
    state.step(
        Input::Tick {
            last_frame: Some(250),
        },
        at(250),
    );
    let listen_b = state.ui(at(250));
    assert_eq!(listen_a, listen_b);

    state.step(Input::Finish(id), at(500));
    let fin = state.ui(at(500));
    assert_eq!(fin.phase, Phase::Finalizing);
    assert_eq!(fin.listening_ms, None);
    assert_eq!(fin.listening_started_at_ms, None);
}

#[test]
fn smart_gesture_quick_tap_promotes_to_toggle_and_hold_stops_on_release() {
    let mut state = ready();
    state.step(
        Input::Settings(Settings {
            gesture: Gesture::Smart,
            ..Settings::default()
        }),
        at(0),
    );
    // Quick tap (< 300 ms): promotes to Toggle and keeps listening until next press.
    state.step(Input::Hotkey(KeyEdge::Pressed), at(100));
    let id1 = state.take_id().unwrap();
    state.step(Input::MicOpened(id1), at(120));
    state.step(Input::Target(id1, Ok(eligible())), at(120));
    assert_eq!(state.ui(at(120)).gesture, Gesture::Smart);

    let effects = state.step(Input::Hotkey(KeyEdge::Released), at(280)); // 180 ms < 300 ms
    assert!(effects.is_empty());
    assert_eq!(state.ui(at(280)).phase, Phase::Listening);
    assert_eq!(state.ui(at(280)).gesture, Gesture::Toggle);

    let effects = state.step(Input::Hotkey(KeyEdge::Pressed), at(1_000));
    assert!(matches!(effects.as_slice(), [Effect::Stop(t)] if *t == id1));
    assert_eq!(state.ui(at(1_000)).phase, Phase::Finalizing);
    state.step(Input::Hotkey(KeyEdge::Released), at(1_050));
    state.step(Input::MicFree(id1), at(1_060));
    state.step(Input::Collection(id1, Ok(())), at(1_070));
    assert_eq!(state.ui(at(1_070)).phase, Phase::Idle);

    // Hold (>= 300 ms): finishes immediately on release.
    state.step(Input::Hotkey(KeyEdge::Pressed), at(2_000));
    let id2 = state.take_id().unwrap();
    state.step(Input::MicOpened(id2), at(2_020));
    state.step(Input::Target(id2, Ok(eligible())), at(2_020));
    let effects = state.step(Input::Hotkey(KeyEdge::Released), at(2_350)); // 350 ms >= 300 ms
    assert!(matches!(effects.as_slice(), [Effect::Stop(t)] if *t == id2));
    assert_eq!(state.ui(at(2_350)).phase, Phase::Finalizing);
}

#[test]
fn outcome_seq_increments_on_repeated_identical_refusals() {
    let mut state = State::new(Settings::default(), false, true);
    assert_eq!(state.ui(at(0)).outcome_seq, 0);

    state.step(Input::Hotkey(KeyEdge::Pressed), at(10));
    state.step(Input::Hotkey(KeyEdge::Released), at(20));
    let first = state.ui(at(20));
    assert_eq!(
        first.last_outcome,
        Some(TakeOutcome::Refused {
            reason: RefusalReason::NeedsConsent
        })
    );
    assert_eq!(first.outcome_seq, 1);

    state.step(Input::Hotkey(KeyEdge::Pressed), at(30));
    state.step(Input::Hotkey(KeyEdge::Released), at(40));
    let second = state.ui(at(40));
    assert_eq!(second.last_outcome, first.last_outcome);
    assert_eq!(second.outcome_seq, 2);
}

#[test]
fn chained_dictation_pending_start_launches_on_retire_for_hold_and_smart() {
    // Hold mode: press during Finalizing and keep holding -> starts immediately on retire.
    let mut state = ready();
    let id1 = start(&mut state, 0);
    state.step(Input::Delivered(id1, segment(0, 0..100, "Un")), at(50));
    state.step(Input::Hotkey(KeyEdge::Released), at(100));
    state.step(Input::MicFree(id1), at(110));
    assert_eq!(state.ui(at(110)).phase, Phase::Finalizing);

    // User presses hotkey while Take 1 is still Finalizing.
    state.step(Input::Hotkey(KeyEdge::Pressed), at(120));
    assert_eq!(state.take_id(), Some(id1));

    // Take 1 finishes collection -> Insert -> Insertion settles -> Take 2 starts automatically!
    let effects = state.step(Input::Collection(id1, Ok(())), at(130));
    let [Effect::Insert(_, request)] = effects.as_slice() else {
        panic!("expected insertion")
    };
    let effects = state.step(attempt(id1, request, InsertOutcome::Delivered), at(140));
    let id2 = state
        .take_id()
        .expect("chained take should start immediately");
    assert_ne!(id2, id1);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Probe(t) if *t == id2))
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Open { take, .. } if *take == id2))
    );

    // Hold mode: releasing while still Finalizing cancels pending_start instead.
    let mut hold_cancel = ready();
    let a = start(&mut hold_cancel, 0);
    hold_cancel.step(Input::Hotkey(KeyEdge::Released), at(50));
    hold_cancel.step(Input::MicFree(a), at(60));
    hold_cancel.step(Input::Hotkey(KeyEdge::Pressed), at(70));
    hold_cancel.step(Input::Hotkey(KeyEdge::Released), at(80));
    hold_cancel.step(Input::Collection(a, Ok(())), at(90));
    assert!(hold_cancel.take_id().is_none());

    // Smart mode: quick tap during Finalizing launches chained take in Toggle mode.
    let mut smart = ready();
    smart.step(
        Input::Settings(Settings {
            gesture: Gesture::Smart,
            ..Settings::default()
        }),
        at(0),
    );
    let s1 = start(&mut smart, 0);
    smart.step(Input::Hotkey(KeyEdge::Released), at(400)); // hold >= 300ms -> Finalizing
    smart.step(Input::MicFree(s1), at(410));
    smart.step(Input::Hotkey(KeyEdge::Pressed), at(420));
    smart.step(Input::Hotkey(KeyEdge::Released), at(500)); // 80ms quick tap during Finalizing
    smart.step(Input::Collection(s1, Ok(())), at(520));
    let s2 = smart
        .take_id()
        .expect("smart quick-tap chained take should start");
    assert_ne!(s2, s1);
    assert_eq!(smart.ui(at(520)).gesture, Gesture::Toggle);
}

#[test]
fn timeout_and_connection_lost_trigger_proactive_reconnect_and_resumed_checks_connection() {
    // Collection Timeout -> proactive Reconfigure(Some(epoch)), NOT passive Reconfigure(None).
    let mut state = ready();
    let id = start(&mut state, 0);
    let effects = state.step(
        Input::Collection(id, Err(InterruptReason::Timeout)),
        at(100),
    );
    assert_eq!(state.ui(at(100)).availability, Availability::Connecting);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Reconfigure(Some(_))))
    );

    // Idle ConnectionLost -> proactive Reconfigure(Some(epoch)).
    let mut idle = ready();
    let effects = idle.step(Input::ConnectionLost, at(10));
    assert_eq!(idle.ui(at(10)).availability, Availability::Connecting);
    assert!(matches!(effects.as_slice(), [Effect::Reconfigure(Some(_))]));

    // SystemEvent::Resumed while Ready -> CheckConnection.
    let mut resumed = ready();
    resumed.step(Input::System(SystemEvent::Suspending), at(10));
    let effects = resumed.step(Input::System(SystemEvent::Resumed), at(20));
    assert!(matches!(effects.as_slice(), [Effect::CheckConnection]));
}

#[test]
fn fast_protection_cleared_starts_collection_early_and_waits_for_target_before_insert() {
    let mut state = ready();
    state.step(Input::Hotkey(KeyEdge::Pressed), at(0));
    let id = state.take_id().unwrap();
    state.step(Input::MicOpened(id), at(10));
    assert!(state.ui(at(10)).destination.is_none());

    // ProtectionCleared unlocks Effect::Collect before full Target arrives.
    let effects = state.step(Input::ProtectionCleared(id, None), at(15));
    assert!(matches!(effects.as_slice(), [Effect::Collect { take, .. }] if *take == id));

    // Ultra-short take finishes collection before Input::Target arrives: must wait!
    state.step(Input::Delivered(id, segment(0, 0..100, "Vite.")), at(20));
    state.step(Input::Hotkey(KeyEdge::Released), at(25));
    state.step(Input::MicFree(id), at(30));
    let effects = state.step(Input::Collection(id, Ok(())), at(35));
    assert!(effects.is_empty(), "must wait for Target before inserting");
    assert_eq!(state.ui(at(35)).phase, Phase::Finalizing);

    // Target arrives -> immediately proceeds to Effect::Insert.
    let effects = state.step(Input::Target(id, Ok(eligible())), at(40));
    assert!(matches!(effects.as_slice(), [Effect::Insert(t, _)] if *t == id));
}

#[test]
fn collect_forwards_lexicon_bias_terms_and_per_app_rambler_instructions() {
    let mut state = ready();
    state.step(
        Input::PersonalRules(Arc::new(PersonalRules {
            lexicon: vec![
                crate::text::LexiconEntry {
                    id: "1".into(),
                    heard: "son blaire".into(),
                    written: "Sambler".into(),
                    enabled: true,
                    apply_in_faithful: true,
                },
                crate::text::LexiconEntry {
                    id: "2".into(),
                    heard: "tori".into(),
                    written: "Tauri".into(),
                    enabled: true,
                    apply_in_faithful: false,
                },
            ],
            expressions: vec![],
            unreadable: false,
        })),
        at(0),
    );
    state.step(
        Input::Settings(Settings {
            rambler_instructions: "Utilise des listes à puces propres.".into(),
            app_styles: vec![
                AppStyle {
                    app: AppIdentity {
                        id: "outlook".into(),
                        name: "Outlook".into(),
                    },
                    profile: None,
                    text: None,
                    rambler_instructions: Some("Ton professionnel et structuré.".into()),
                },
                AppStyle {
                    app: AppIdentity {
                        id: "code".into(),
                        name: "Visual Studio Code".into(),
                    },
                    profile: Some(RenderProfile::Faithful),
                    text: None,
                    rambler_instructions: Some(String::new()),
                },
            ],
            ..Settings::default()
        }),
        at(1),
    );

    // 1. Default app inherits global instruction and Natural lexicon bias terms.
    state.step(Input::Hotkey(KeyEdge::Pressed), at(10));
    let id1 = state.take_id().unwrap();
    state.step(Input::MicOpened(id1), at(15));
    let effects = state.step(
        Input::ProtectionCleared(id1, Some("notepad".into())),
        at(20),
    );
    let Some(Effect::Collect { hints, .. }) = effects.first() else {
        panic!("expected Effect::Collect");
    };
    assert_eq!(hints.bias_terms, vec!["Sambler", "Tauri"]);
    assert_eq!(
        hints.preferences,
        vec!["Utilise des listes à puces propres."]
    );
    state.step(Input::Cancel(Some(id1)), at(25));
    state.step(Input::MicFree(id1), at(26));

    // 2. Outlook uses its per-app instruction override.
    state.step(Input::Hotkey(KeyEdge::Pressed), at(30));
    let id2 = state.take_id().unwrap();
    state.step(Input::MicOpened(id2), at(35));
    let effects = state.step(
        Input::ProtectionCleared(id2, Some("outlook".into())),
        at(40),
    );
    let Some(Effect::Collect { hints, .. }) = effects.first() else {
        panic!("expected Effect::Collect");
    };
    assert_eq!(hints.bias_terms, vec!["Sambler", "Tauri"]);
    assert_eq!(hints.preferences, vec!["Ton professionnel et structuré."]);
    state.step(Input::Cancel(Some(id2)), at(45));
    state.step(Input::MicFree(id2), at(46));

    // 3. VS Code (Faithful + explicit empty instruction) suppresses global instruction
    //    and respects apply_in_faithful on lexicon entries.
    state.step(Input::Hotkey(KeyEdge::Pressed), at(50));
    let id3 = state.take_id().unwrap();
    state.step(Input::MicOpened(id3), at(55));
    let effects = state.step(Input::ProtectionCleared(id3, Some("code".into())), at(60));
    let Some(Effect::Collect { hints, .. }) = effects.first() else {
        panic!("expected Effect::Collect");
    };
    assert_eq!(hints.bias_terms, vec!["Sambler"]);
    assert!(hints.preferences.is_empty());
}

#[test]
fn faithful_never_sends_instructions_whichever_level_they_come_from() {
    let hints_for = |app: &str| {
        let mut state = ready();
        let style = |id: &str, profile| AppStyle {
            app: AppIdentity {
                id: id.into(),
                name: id.into(),
            },
            profile,
            text: None,
            rambler_instructions: Some("Ton familier.".into()),
        };
        state.step(
            Input::Settings(Settings {
                profile: RenderProfile::Faithful,
                rambler_instructions: "Fais des listes.".into(),
                app_styles: vec![
                    style("chat", None),
                    style("outlook", Some(RenderProfile::Natural)),
                ],
                ..Settings::default()
            }),
            at(1),
        );
        state.step(Input::Hotkey(KeyEdge::Pressed), at(10));
        let id = state.take_id().unwrap();
        state.step(Input::MicOpened(id), at(15));
        let effects = state.step(Input::ProtectionCleared(id, Some(app.into())), at(20));
        let Some(Effect::Collect { hints, .. }) = effects.first() else {
            panic!("expected Effect::Collect");
        };
        hints.preferences.clone()
    };
    assert!(hints_for("notepad").is_empty());
    assert!(hints_for("chat").is_empty());
    // An application with another profile gets its instructions.
    assert_eq!(hints_for("outlook"), ["Ton familier."]);
}

#[test]
fn a_press_while_the_session_is_locked_is_refused_aloud() {
    for (lock, unlock) in [
        (SystemEvent::SessionLocked, SystemEvent::SessionUnlocked),
        (SystemEvent::Suspending, SystemEvent::Resumed),
    ] {
        let mut state = ready();
        state.step(Input::System(lock), at(10));
        let before = state.ui(at(15)).outcome_seq;
        let effects = state.step(Input::Hotkey(KeyEdge::Pressed), at(20));
        assert!(effects.is_empty(), "nothing is opened");
        assert!(state.take_id().is_none());
        let ui = state.ui(at(20));
        assert_eq!(
            ui.last_outcome,
            Some(TakeOutcome::Refused {
                reason: RefusalReason::SessionLocked
            })
        );
        assert_ne!(ui.outcome_seq, before);
        state.step(Input::Hotkey(KeyEdge::Released), at(30));
        state.step(Input::System(unlock), at(40));
        state.step(Input::Hotkey(KeyEdge::Pressed), at(50));
        assert!(state.take_id().is_some());
    }
}

#[test]
fn a_second_press_takes_back_the_queued_take() {
    let press = |state: &mut State, time| {
        state.step(Input::Hotkey(KeyEdge::Pressed), at(time));
        state.step(Input::Hotkey(KeyEdge::Released), at(time + 20));
    };
    for gesture in [Gesture::Toggle, Gesture::Smart] {
        let mut state = ready();
        state.step(
            Input::Settings(Settings {
                gesture,
                ..Settings::default()
            }),
            at(0),
        );
        let id = start(&mut state, 0);
        state.step(Input::Hotkey(KeyEdge::Released), at(20));
        press(&mut state, 1000);
        state.step(Input::MicFree(id), at(1050));
        assert_eq!(state.ui(at(1050)).phase, Phase::Finalizing, "{gesture:?}");

        press(&mut state, 1100);
        assert!(state.has_pending_start());
        press(&mut state, 1200);
        assert!(!state.has_pending_start(), "{gesture:?}");
        press(&mut state, 1300);
        assert!(state.has_pending_start());
        press(&mut state, 1400);
        state.step(Input::Collection(id, Ok(())), at(1500));
        assert!(state.take_id().is_none(), "nothing starts on its own");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_driver_that_never_returns_does_not_keep_sambler_open() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let (release, wedged) = std_mpsc::channel::<()>();
    *rig.mic.wedged.lock().unwrap() = Some(wedged);
    rig.ctl.hotkey(KeyEdge::Pressed);
    bounded(rig.mic.opening.notified()).await;
    let started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(12), rig.ctl.shutdown())
        .await
        .expect("shutdown gives up on the driver");
    assert!(started.elapsed() >= Duration::from_secs(4));
    drop(release);
    bounded(rig.peer.close()).await;
}

#[test]
fn key_down_resets_on_shortcut_change_and_cancel() {
    let mut state = ready();
    let id = start(&mut state, 0);
    // Cancel active take without a matching Hotkey(Released).
    state.step(Input::Cancel(Some(id)), at(10));
    state.step(Input::MicFree(id), at(15));
    // Next Hotkey(Pressed) must start a new take instead of being stuck on key_down=true.
    state.step(Input::Hotkey(KeyEdge::Pressed), at(20));
    assert!(state.take_id().is_some_and(|next| next != id));

    // Changing shortcut while key is down also resets key_down.
    state.step(Input::Cancel(None), at(30));
    state.step(
        Input::Settings(Settings {
            shortcut: "RightCtrl".into(),
            ..Settings::default()
        }),
        at(35),
    );
    state.step(Input::Hotkey(KeyEdge::Pressed), at(40));
    assert!(state.take_id().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_skip_next_is_only_used_up_by_a_completed_take() {
    use crate::ports::{ProtectError, Protector};
    use crate::settings::HistoryOptions;
    use crate::storage::history::History;
    use zeroize::Zeroizing;

    struct XorProtector;
    impl Protector for XorProtector {
        fn protect(&self, plain: &[u8]) -> Result<Vec<u8>, ProtectError> {
            Ok(plain.iter().map(|b| b ^ 0x42).collect())
        }
        fn unprotect(&self, blob: &[u8]) -> Result<Zeroizing<Vec<u8>>, ProtectError> {
            Ok(Zeroizing::new(blob.iter().map(|b| b ^ 0x42).collect()))
        }
    }

    let dir = std::env::temp_dir().join(format!(
        "sambler-history-skip-test-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("history.sqlite3");

    let silent = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let heard_nothing = silent.clone();
    let peer = TestServer::new(move |request| {
        let text = if heard_nothing.load(Ordering::SeqCst) {
            ""
        } else {
            FIRST
        };
        async move {
            let mut body = request.into_inner();
            while body.message().await?.is_some() {}
            let hypothesis = b(3, &s(1, text).unwrap()).unwrap();
            let recognition = [v(1, 1).unwrap(), b(3, &hypothesis).unwrap()].concat();
            Ok(replies(stream::iter(vec![
                Ok(Bytes::from(
                    b(RECOGNITION_RESPONSE, &b(1, &recognition).unwrap()).unwrap(),
                )),
                Ok(Bytes::from_static(b"\x08\x01")),
            ])))
        }
    })
    .await;

    let mic = Arc::new(FakeMic::default());
    let target = Arc::new(Target {
        caret_moved: Default::default(),
        other_page: Default::default(),
        keys: Default::default(),
        verdict: Mutex::new(TargetVerdict::Protected),
        delayed: Default::default(),
        capturing_delayed: Notify::new(),
        captures: AtomicUsize::new(0),
        change: Default::default(),
    });
    let inserted = Arc::new(TextRecorder::default());
    let copied = Arc::new(TextRecorder::default());
    let history = History::spawn(
        Some(db_path),
        &HistoryOptions {
            enabled: true,
            retention_days: 7,
        },
        Arc::new(XorProtector),
        copied.clone(),
    );
    assert!(history.skip_next(true).skip_next);

    let deps = ControllerDeps {
        microphone: mic.clone(),
        target: target.clone(),
        inserter: inserted.clone(),
        clipboard: copied.clone(),
    };
    let init = ControllerInit {
        settings: Settings {
            gesture: Gesture::Hold,
            profile: RenderProfile::Faithful,
            history: HistoryOptions {
                enabled: true,
                retention_days: 7,
            },
            ..Settings::default()
        },
        consent: true,
        access: Some(
            RamblerAccess::new(
                &peer.address.to_string(),
                Zeroizing::new("test-key".into()),
                Zeroizing::new("example.test".into()),
                Zeroizing::new("test-cert".into()),
            )
            .unwrap(),
        ),
    };
    let ctl =
        super::runtime::spawn_loopback_with_history(deps, init, peer.address, history.clone());
    wait(&ctl, |s| s.availability == Availability::Ready).await;

    // 1. Trigger on Protected field -> refused, MUST NOT burn skip_next!
    ctl.hotkey(KeyEdge::Pressed);
    let refused = wait(&ctl, |s| {
        s.phase == Phase::Idle
            && s.last_outcome
                == Some(TakeOutcome::Refused {
                    reason: RefusalReason::ProtectedField,
                })
    })
    .await;
    assert_eq!(refused.outcome_seq, 1);
    ctl.hotkey(KeyEdge::Released);
    assert!(
        history.status().skip_next,
        "ProtectedField refusal must not consume skip_next"
    );

    // 2. Cancelled, interrupted and empty takes: the choice is still there.
    *target.verdict.lock().unwrap() = eligible();
    for case in ["cancelled", "interrupted", "empty"] {
        silent.store(case == "empty", Ordering::SeqCst);
        ctl.hotkey(KeyEdge::Pressed);
        let id = wait(&ctl, |s| {
            s.phase == Phase::Listening && s.destination.is_some()
        })
        .await
        .take;
        bounded(mic.ready.notified()).await;
        mic.feed(&[0; 975]);
        match case {
            "cancelled" => ctl.cancel(id),
            "interrupted" => target.change(TargetChange::Protected),
            _ => {}
        }
        ctl.hotkey(KeyEdge::Released);
        let ended = wait(&ctl, |s| s.phase == Phase::Idle).await;
        assert_ne!(ended.last_outcome, Some(TakeOutcome::Inserted), "{case}");
        assert!(history.status().skip_next, "{case}");
        assert_eq!(history.status().entry_count, 0, "{case}");
    }
    silent.store(false, Ordering::SeqCst);

    // 3. Real take on Eligible field -> consumes skip_next and does NOT archive.
    ctl.hotkey(KeyEdge::Pressed);
    wait(&ctl, |s| {
        s.phase == Phase::Listening && s.destination.is_some()
    })
    .await;
    bounded(mic.ready.notified()).await;
    mic.feed(&[0; 975]);
    ctl.hotkey(KeyEdge::Released);
    assert_eq!(
        wait(&ctl, |s| s.phase == Phase::Idle).await.last_outcome,
        Some(TakeOutcome::Inserted)
    );
    assert!(!history.status().skip_next);
    assert_eq!(history.status().entry_count, 0);

    // 4. Subsequent take IS archived normally.
    ctl.hotkey(KeyEdge::Pressed);
    wait(&ctl, |s| {
        s.phase == Phase::Listening && s.destination.is_some()
    })
    .await;
    bounded(mic.ready.notified()).await;
    mic.feed(&[0; 975]);
    ctl.hotkey(KeyEdge::Released);
    assert_eq!(
        wait(&ctl, |s| s.phase == Phase::Idle).await.last_outcome,
        Some(TakeOutcome::Inserted)
    );
    bounded(ctl.shutdown()).await;
    assert_eq!(history.status().entry_count, 1);
    drop(history);
    bounded(peer.close()).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn release_before_mic_opened_preserves_already_captured_preroll_audio() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let (pushed_tx, pushed_rx) = std_mpsc::channel();
    let (release_tx, release_rx) = std_mpsc::channel();
    *rig.mic.after_first_frame_delay.lock().unwrap() = Some((pushed_tx, release_rx));

    rig.ctl.hotkey(KeyEdge::Pressed);
    // Wait until the first frame / pre-roll has been pushed into CaptureSink
    // while `open()` has not yet returned `Work::Opened` to the actor.
    tokio::task::spawn_blocking(move || pushed_rx.recv_timeout(Duration::from_secs(3)))
        .await
        .unwrap()
        .unwrap();
    wait(&rig.ctl, |s| s.phase == Phase::Preparing).await;

    // Fast-Hold release arrives while `take.opened` is still None on the actor.
    rig.ctl.hotkey(KeyEdge::Released);
    wait(&rig.ctl, |s| s.phase == Phase::Finalizing).await;

    // Unblock `open()`: buffered PCM MUST NOT be discarded!
    release_tx.send(()).unwrap();
    assert_eq!(rig.idle().await.last_outcome, Some(TakeOutcome::Inserted));
    assert_eq!(rig.mic.stop_count.load(Ordering::SeqCst), 1);
    assert_eq!(rig.mic.abort_count.load(Ordering::SeqCst), 0);
    assert_eq!(rig.requests.load(Ordering::SeqCst), 1);
    assert_eq!(rig.uploaded_samples.load(Ordering::SeqCst), 960 + PADDING);
    assert_eq!(*rig.inserted.0.lock().unwrap(), [FIRST]);
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fast_tap_suppressed_before_open_still_waits_for_target_and_refuses_protected_field() {
    let rig = Rig::new(Gesture::Hold, false, None).await;
    let (open_tx, open_rx) = std_mpsc::channel();
    *rig.mic.delayed.lock().unwrap() = Some(open_rx);
    let target_release = rig.delay_target(TargetVerdict::Protected);

    rig.ctl.hotkey(KeyEdge::Pressed);
    bounded(rig.mic.opening.notified()).await;
    bounded(rig.target.capturing_delayed.notified()).await;
    wait(&rig.ctl, |s| s.phase == Phase::Preparing).await;

    // Release while both mic open and target probe are still in flight.
    rig.ctl.hotkey(KeyEdge::Released);
    wait(&rig.ctl, |s| s.phase == Phase::Finalizing).await;

    // Mic finishes and aborts BEFORE target resolves.
    open_tx.send(()).unwrap();
    bounded(async {
        while rig.mic.abort_count.load(Ordering::SeqCst) == 0 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    // Ordered read barrier: take must STILL wait for Input::Target, not end as NoText.
    let _ = rig.ctl.draft().await;
    assert_eq!(rig.ctl.state().borrow().phase, Phase::Finalizing);

    // Target resolves Protected -> must report ProtectedField, never NoText.
    target_release.send(()).unwrap();
    assert_eq!(
        rig.idle().await.last_outcome,
        Some(TakeOutcome::Refused {
            reason: RefusalReason::ProtectedField,
        })
    );
    assert_eq!(rig.mic.stop_count.load(Ordering::SeqCst), 0);
    assert_eq!(rig.requests.load(Ordering::SeqCst), 0);
    rig.close().await;
}

#[test]
fn session_unlocked_checks_or_reconnects_and_connection_lost_ignored_while_locked() {
    // ConnectionLost while locked or suspended must not trigger reconnect.
    let mut locked = ready();
    locked.step(Input::System(SystemEvent::SessionLocked), at(10));
    assert!(locked.step(Input::ConnectionLost, at(20)).is_empty());
    assert_eq!(locked.ui(at(20)).availability, Availability::Ready);
    // Unlocking while Ready triggers CheckConnection.
    let effects = locked.step(Input::System(SystemEvent::SessionUnlocked), at(30));
    assert!(matches!(effects.as_slice(), [Effect::CheckConnection]));

    // ConnectionLost while suspended is also ignored.
    let mut suspended = ready();
    suspended.step(Input::System(SystemEvent::Suspending), at(10));
    assert!(suspended.step(Input::ConnectionLost, at(20)).is_empty());

    // Unlocking after a network outage triggers proactive reconnect.
    let mut offline = ready();
    offline.step(Input::ConnectionLost, at(10));
    offline.step(Input::Connected(2, Err(UnavailableReason::Network)), at(20));
    offline.step(Input::System(SystemEvent::SessionLocked), at(30));
    let effects = offline.step(Input::System(SystemEvent::SessionUnlocked), at(40));
    assert_eq!(offline.ui(at(40)).availability, Availability::Connecting);
    assert!(matches!(effects.as_slice(), [Effect::Reconfigure(Some(_))]));

    // Locked + Suspended -> Resumed (still locked) waits -> SessionUnlocked checks connection.
    let mut both = ready();
    both.step(Input::System(SystemEvent::SessionLocked), at(10));
    both.step(Input::System(SystemEvent::Suspending), at(11));
    assert!(
        both.step(Input::System(SystemEvent::Resumed), at(20))
            .is_empty()
    );
    let effects = both.step(Input::System(SystemEvent::SessionUnlocked), at(30));
    assert!(matches!(effects.as_slice(), [Effect::CheckConnection]));
}

#[test]
fn has_pending_start_tracks_every_cancellation_and_consumption_path() {
    let setup_pending = || {
        let mut state = ready();
        let id = start(&mut state, 0);
        state.step(Input::Hotkey(KeyEdge::Released), at(50));
        state.step(Input::MicFree(id), at(60));
        assert!(!state.has_pending_start());
        state.step(Input::Hotkey(KeyEdge::Pressed), at(70));
        assert!(state.has_pending_start());
        (state, id)
    };

    // Cleared on Hold release during Finalizing.
    let (mut s, _) = setup_pending();
    s.step(Input::Hotkey(KeyEdge::Released), at(80));
    assert!(!s.has_pending_start());

    // Cleared on shortcut change.
    let (mut s, _) = setup_pending();
    s.step(
        Input::Settings(Settings {
            shortcut: "RightCtrl".into(),
            ..Settings::default()
        }),
        at(80),
    );
    assert!(!s.has_pending_start());

    // Cleared on Protected target change.
    let (mut s, id) = setup_pending();
    s.step(Input::TargetChanged(id, TargetChange::Protected), at(80));
    assert!(!s.has_pending_start());

    // Cleared on MicFault / interrupt.
    let (mut s, id) = setup_pending();
    s.step(
        Input::MicFault(id, InterruptReason::CaptureOverflow),
        at(80),
    );
    assert!(!s.has_pending_start());

    // Cleared on Access change, Consent(false), Cancel, SessionLocked.
    for input in [
        Input::Access(false),
        Input::Consent(false),
        Input::Cancel(None),
        Input::System(SystemEvent::SessionLocked),
    ] {
        let (mut s, _) = setup_pending();
        s.step(input, at(80));
        assert!(!s.has_pending_start());
    }

    // Consumed when Take 1 completes and launches Take 2.
    let (mut s, id) = setup_pending();
    s.step(Input::Collection(id, Ok(())), at(80));
    assert!(!s.has_pending_start());
    assert!(s.take_id().is_some_and(|next| next != id));
}

#[test]
fn standby_config_and_mic_owner_track_active_take_and_privacy_state() {
    let mut state = ready();
    assert!(!state.has_mic_owner());
    assert!(state.standby_config().3);

    // Active take owns mic until MicFree.
    let id = start(&mut state, 0);
    assert!(state.has_mic_owner());
    state.step(Input::Cancel(Some(id)), at(10));
    assert!(state.has_mic_owner());
    state.step(Input::MicFree(id), at(20));
    assert!(!state.has_mic_owner());

    // Lock/Suspend/Consent(false) disallow standby cleanly.
    state.step(Input::System(SystemEvent::SessionLocked), at(30));
    assert!(!state.standby_config().3);
    state.step(Input::System(SystemEvent::SessionUnlocked), at(40));
    assert!(state.standby_config().3);
    state.step(Input::Consent(false), at(50));
    assert!(!state.standby_config().3);
    let effects = state.step(Input::Consent(true), at(55));
    let [Effect::Reconfigure(Some(epoch))] = effects.as_slice() else {
        panic!("expected Reconfigure(Some(_)) after Consent(true)");
    };
    state.step(Input::Connected(*epoch, Ok(())), at(56));
    assert!(state.standby_config().3);

    // Missing access or AccessRefused also disallows standby.
    state.step(Input::Access(false), at(60));
    assert!(!state.standby_config().3);
    let effects = state.step(Input::Access(true), at(70));
    let [Effect::Reconfigure(Some(epoch))] = effects.as_slice() else {
        panic!("expected Reconfigure(Some(_)) after Access(true)");
    };
    assert!(state.standby_config().3);
    state.step(
        Input::Connected(*epoch, Err(UnavailableReason::AccessRefused)),
        at(75),
    );
    assert!(!state.standby_config().3);

    // Explicit Retry + Ready re-enables standby.
    let effects = state.step(Input::Retry, at(80));
    let [Effect::Reconfigure(Some(epoch))] = effects.as_slice() else {
        panic!("expected Reconfigure(Some(_)) after Retry");
    };
    state.step(Input::Connected(*epoch, Ok(())), at(85));
    assert!(state.standby_config().3);

    // AccessRefused during collection also disallows standby immediately.
    let id2 = start(&mut state, 90);
    state.step(
        Input::Collection(id2, Err(InterruptReason::AccessRefused)),
        at(100),
    );
    assert!(!state.standby_config().3);
}

#[test]
fn chord_aborted_cancels_preparing_or_listening_hotkey_take_but_preserves_finalizing_inserting_and_in_app()
 {
    // 1. Hotkey take in Preparing -> cancelled, key_down cleared.
    let mut state = ready();
    state.step(Input::Hotkey(KeyEdge::Pressed), at(0));
    let id1 = state.take_id().unwrap();
    assert_eq!(state.ui(at(0)).phase, Phase::Preparing);
    let effects = state.step(Input::ChordAborted, at(50));
    assert_eq!(state.ui(at(50)).phase, Phase::Idle);
    assert_eq!(state.ui(at(50)).last_outcome, Some(TakeOutcome::Cancelled));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Retire(t) if *t == id1))
    );
    state.step(Input::MicFree(id1), at(55));
    // key_down was cleared so next Hotkey(Pressed) starts a new take cleanly.
    state.step(Input::Hotkey(KeyEdge::Pressed), at(60));
    assert!(state.take_id().is_some_and(|next| next != id1));

    // 2. Hotkey take in Listening -> cancelled.
    let mut listening = ready();
    let id2 = start(&mut listening, 0);
    assert_eq!(listening.ui(at(10)).phase, Phase::Listening);
    let effects = listening.step(Input::ChordAborted, at(20));
    assert_eq!(listening.ui(at(20)).phase, Phase::Idle);
    assert_eq!(
        listening.ui(at(20)).last_outcome,
        Some(TakeOutcome::Cancelled)
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Retire(t) if *t == id2))
    );

    // 3. Toggle take in Finalizing (with pending_start queued) -> MUST NOT be destroyed!
    let mut finalizing = ready();
    finalizing.step(
        Input::Settings(Settings {
            gesture: Gesture::Toggle,
            ..Settings::default()
        }),
        at(0),
    );
    let id3 = start(&mut finalizing, 0);
    finalizing.step(Input::Hotkey(KeyEdge::Released), at(50));
    // Second tap stops Toggle take -> Finalizing.
    finalizing.step(Input::Hotkey(KeyEdge::Pressed), at(100));
    finalizing.step(Input::Hotkey(KeyEdge::Released), at(120));
    assert_eq!(finalizing.ui(at(120)).phase, Phase::Finalizing);
    // Accidental Ctrl+Win+D during Finalizing queues pending_start then sends ChordAborted:
    // clears pending_start & key_down, keeps Finalizing take intact!
    finalizing.step(Input::Hotkey(KeyEdge::Pressed), at(140));
    assert!(finalizing.has_pending_start());
    let effects = finalizing.step(Input::ChordAborted, at(150));
    assert!(effects.is_empty());
    assert!(!finalizing.has_pending_start());
    assert_eq!(finalizing.take_id(), Some(id3));
    assert_eq!(finalizing.ui(at(150)).phase, Phase::Finalizing);

    // 4. Take in Inserting -> MUST NOT be destroyed!
    finalizing.step(
        Input::Delivered(id3, segment(0, 0..100, "Bonjour.")),
        at(160),
    );
    finalizing.step(Input::MicFree(id3), at(165));
    let effects = finalizing.step(Input::Collection(id3, Ok(())), at(170));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Insert(t, _) if *t == id3))
    );
    let effects = finalizing.step(Input::ChordAborted, at(180));
    assert!(effects.is_empty());
    assert_eq!(finalizing.take_id(), Some(id3));

    // 5. In-app take (StartInternal, hotkey = false) in Listening -> MUST NOT be cancelled!
    let mut internal = ready();
    internal.step(Input::StartInternal, at(0));
    let id4 = internal.take_id().unwrap();
    internal.step(Input::MicOpened(id4), at(10));
    assert_eq!(internal.ui(at(10)).phase, Phase::Listening);
    let effects = internal.step(Input::ChordAborted, at(20));
    assert!(effects.is_empty());
    assert_eq!(internal.take_id(), Some(id4));
    assert_eq!(internal.ui(at(20)).phase, Phase::Listening);
}

#[test]
fn mid_hold_shortcut_change_finishes_hold_and_long_smart_takes() {
    // Hold mode: changing shortcut while key is held finishes the take and clears key_down.
    let mut hold = ready();
    let id = start(&mut hold, 0);
    assert_eq!(hold.ui(at(10)).phase, Phase::Listening);
    let effects = hold.step(
        Input::Settings(Settings {
            shortcut: "RightCtrl".into(),
            ..Settings::default()
        }),
        at(50),
    );
    assert_eq!(hold.ui(at(50)).phase, Phase::Finalizing);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Stop(t) if *t == id))
    );

    // Smart mode past SMART_TAP_MS (>= 300 ms): changing shortcut finishes the take.
    let mut smart_long = ready();
    smart_long.step(
        Input::Settings(Settings {
            gesture: Gesture::Smart,
            ..Settings::default()
        }),
        at(0),
    );
    let id_long = start(&mut smart_long, 0);
    let effects = smart_long.step(
        Input::Settings(Settings {
            gesture: Gesture::Smart,
            shortcut: "RightCtrl".into(),
            ..Settings::default()
        }),
        at(400),
    );
    assert_eq!(smart_long.ui(at(400)).phase, Phase::Finalizing);
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Stop(t) if *t == id_long))
    );

    // Smart mode before SMART_TAP_MS (< 300 ms): promotes to Toggle so next press stops it.
    let mut smart_short = ready();
    smart_short.step(
        Input::Settings(Settings {
            gesture: Gesture::Smart,
            ..Settings::default()
        }),
        at(0),
    );
    let id_short = start(&mut smart_short, 0);
    let effects = smart_short.step(
        Input::Settings(Settings {
            gesture: Gesture::Smart,
            shortcut: "RightCtrl".into(),
            ..Settings::default()
        }),
        at(100),
    );
    assert!(effects.is_empty());
    assert_eq!(smart_short.ui(at(100)).phase, Phase::Listening);
    assert_eq!(smart_short.ui(at(100)).gesture, Gesture::Toggle);
    // Next press stops the promoted Toggle take cleanly.
    let effects = smart_short.step(Input::Hotkey(KeyEdge::Pressed), at(150));
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Stop(t) if *t == id_short))
    );
}

#[test]
fn ui_language_updates_live_in_ui_state_when_settings_change() {
    use crate::i18n::Locale;
    use crate::model::UiLanguage;

    let mut state = ready();
    assert_eq!(state.ui(at(0)).ui_language, UiLanguage::System.resolve());

    state.step(
        Input::Settings(Settings {
            ui_language: UiLanguage::En,
            ..Settings::default()
        }),
        at(10),
    );
    let en = state.ui(at(10));
    assert_eq!(en.ui_language, Locale::En);
    assert_eq!(serde_json::to_value(&en).unwrap()["uiLanguage"], "en");

    state.step(
        Input::Settings(Settings {
            ui_language: UiLanguage::Fr,
            ..Settings::default()
        }),
        at(20),
    );
    let fr = state.ui(at(20));
    assert_eq!(fr.ui_language, Locale::Fr);
    assert_eq!(serde_json::to_value(&fr).unwrap()["uiLanguage"], "fr");
}
