//! Native file transcription. Independent of live takes, editor insertion,
//! clipboard and history. The only text destination is the injected Carnet sink.

mod decode;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod linux;
#[cfg(windows)]
mod native;
mod opus_file;
mod recognize;
mod resample;
mod wav;

use crate::i18n::{Locale, t};
use crate::ipc::{CommandError, FileTranscription, FileTranscriptionStatus as Status};
use crate::{rambler::RamblerAccess, text::TextRules};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

pub(super) type NoteSink = Arc<dyn Fn(&str, &str) -> Result<String, String> + Send + Sync>;
pub(super) type Emit = Arc<dyn Fn(FileTranscription) + Send + Sync>;

pub(super) struct Transcriptions {
    registry: Mutex<Registry>,
    note_sink: NoteSink,
}

#[derive(Default)]
struct Registry {
    allowed: HashSet<PathBuf>,
    jobs: Vec<Arc<Job>>,
    active: Option<Arc<Job>>,
    closed: bool,
}

fn normalize_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

impl Transcriptions {
    pub fn new(note_sink: NoteSink) -> Self {
        Self {
            registry: Mutex::default(),
            note_sink,
        }
    }

    pub fn allow(&self, path: &Path) -> Option<String> {
        if !path.is_absolute() || !decode::supported(path) {
            return None;
        }
        // Do not use a lossy spelling: it could name a different file.
        let display = path.to_str()?.to_owned();
        let canonical = normalize_path(path);
        if !decode::supported(&canonical) {
            return None;
        }
        lock(&self.registry).allowed.insert(canonical);
        Some(display)
    }

    fn admit(
        &self,
        path: String,
        locale: Locale,
        emit: Emit,
    ) -> Result<(PathBuf, Arc<Job>), CommandError> {
        let mut registry = lock(&self.registry);
        let raw_path = PathBuf::from(&path);
        let key = normalize_path(&raw_path);
        if !registry.allowed.contains(&key) {
            return Err(CommandError::new(
                "file-not-authorized",
                t(
                    locale,
                    "Choisissez ou déposez ce fichier dans Sambler avant de le transcrire.",
                    "Select or drop this file into Sambler before transcribing it.",
                ),
            ));
        }
        if registry.closed || registry.active.is_some() {
            return Err(CommandError::new(
                "transcription-busy",
                t(
                    locale,
                    "Une transcription est déjà en cours ou Sambler est en train de se fermer.",
                    "A transcription is already in progress or Sambler is closing.",
                ),
            ));
        }
        let file_name = raw_path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| {
                CommandError::new(
                    "file-not-authorized",
                    t(
                        locale,
                        "Le nom du fichier est illisible.",
                        "The file name cannot be read.",
                    ),
                )
            })?
            .to_owned();
        // Single-use allowlist: consume authorization as soon as the job starts.
        registry.allowed.remove(&key);
        let job = Arc::new(Job::new(file_name, emit));
        registry.jobs.push(job.clone());
        registry.active = Some(job.clone());
        Ok((key, job))
    }

    pub fn start(
        self: &Arc<Self>,
        path: String,
        access: RamblerAccess,
        rules: TextRules,
        rambler_instructions: String,
        locale: Locale,
        emit: Emit,
    ) -> Result<FileTranscription, CommandError> {
        let (path, job) = self.admit(path, locale, emit.clone())?;
        let initial = job.view();
        emit(initial.clone());
        let manager = self.clone();
        tauri::async_runtime::spawn(async move {
            let outcome = recognize::run(
                path,
                &job,
                access,
                rules,
                rambler_instructions,
                locale,
                manager.note_sink.clone(),
            )
            .await;
            let final_view = job.finish(outcome);
            lock(&manager.registry).active = None;
            emit(final_view);
            job.done.send_replace(true);
        });
        Ok(initial)
    }

    pub fn list(&self) -> Vec<FileTranscription> {
        lock(&self.registry)
            .jobs
            .iter()
            .rev()
            .map(|job| job.view())
            .collect()
    }

    pub async fn cancel(
        &self,
        id: &str,
        locale: Locale,
    ) -> Result<FileTranscription, CommandError> {
        let job = lock(&self.registry)
            .jobs
            .iter()
            .find(|job| lock(&job.state).view.id == id)
            .cloned()
            .ok_or_else(|| {
                CommandError::new(
                    "transcription-not-found",
                    t(
                        locale,
                        "Cette transcription n’existe pas dans cette session.",
                        "This transcription does not exist in this session.",
                    ),
                )
            })?;
        job.stop();
        job.wait().await;
        Ok(job.view())
    }

    pub fn cancel_active(&self) {
        if let Some(job) = &lock(&self.registry).active {
            job.stop();
        }
    }

    pub async fn shutdown(&self) {
        let job = {
            let mut registry = lock(&self.registry);
            registry.closed = true;
            registry.active.clone()
        };
        if let Some(job) = job {
            job.stop();
            // Bound exit wait so a hung UNC/USB read cannot block app shutdown.
            let _ = tokio::time::timeout(Duration::from_secs(5), job.wait()).await;
        }
    }
}

struct JobState {
    view: FileTranscription,
    last_emit: Instant,
    saving: bool,
    // Retained only while running: a Tauri emitter can own an AppHandle.
    emit: Option<Emit>,
}

struct Job {
    state: Mutex<JobState>,
    cancelled: CancellationToken,
    done: watch::Sender<bool>,
}

impl Job {
    fn new(file_name: String, emit: Emit) -> Self {
        let view = FileTranscription {
            id: uuid::Uuid::new_v4().to_string(),
            file_name,
            duration_ms: None,
            status: Status::Running,
            progress: 0.0,
            words: 0,
            note_id: None,
            error: None,
            started_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
        };
        Self {
            state: Mutex::new(JobState {
                view,
                last_emit: Instant::now(),
                saving: false,
                emit: Some(emit),
            }),
            cancelled: CancellationToken::new(),
            done: watch::channel(false).0,
        }
    }

    fn view(&self) -> FileTranscription {
        lock(&self.state).view.clone()
    }

    fn update(&self, update: impl FnOnce(&mut FileTranscription)) {
        self.update_inner(update, false);
    }

    fn update_immediate(&self, update: impl FnOnce(&mut FileTranscription)) {
        self.update_inner(update, true);
    }

    fn update_inner(&self, update: impl FnOnce(&mut FileTranscription), immediate: bool) {
        let (emit, view) = {
            let mut state = lock(&self.state);
            if self.cancelled.is_cancelled() || state.view.status != Status::Running {
                return;
            }
            update(&mut state.view);
            if !immediate && state.last_emit.elapsed() < Duration::from_millis(250) {
                return;
            }
            state.last_emit = Instant::now();
            (state.emit.clone(), state.view.clone())
        };
        if let Some(emit) = emit {
            emit(view);
        }
    }

    fn stop(&self) {
        // After starting the note commit, let the save resolve rather than
        // reporting cancellation while still writing a note behind the UI.
        let state = lock(&self.state);
        if state.view.status == Status::Running && !state.saving {
            self.cancelled.cancel();
        }
    }

    fn begin_save(&self) -> bool {
        let mut state = lock(&self.state);
        if self.cancelled.is_cancelled() {
            return false;
        }
        state.saving = true;
        true
    }

    async fn wait(&self) {
        let _ = self.done.subscribe().wait_for(|&done| done).await;
    }

    fn finish(&self, outcome: recognize::Outcome) -> FileTranscription {
        let mut state = lock(&self.state);
        state.emit = None;
        let view = &mut state.view;
        if self.cancelled.is_cancelled() {
            view.status = Status::Cancelled;
            view.words = 0;
        } else {
            view.duration_ms = outcome.duration_ms.or(view.duration_ms);
            view.status = if outcome.error.is_some() {
                Status::Failed
            } else {
                Status::Done
            };
            if outcome.audio_complete {
                view.progress = 1.0;
            }
            view.words = outcome.words;
            view.note_id = outcome.note_id;
            view.error = outcome.error;
        }
        view.clone()
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn picker_error(locale: Locale) -> CommandError {
    CommandError::new(
        "audio-picker",
        t(
            locale,
            "Impossible d’ouvrir la boîte de dialogue de sélection audio.",
            "Could not open the audio file selection dialog.",
        ),
    )
}

#[cfg(windows)]
pub(super) fn pick(owner: isize, locale: Locale) -> Result<Option<PathBuf>, CommandError> {
    native::pick(owner, locale).map_err(|_| picker_error(locale))
}

#[cfg(target_os = "linux")]
pub(super) fn pick(locale: Locale) -> Result<Option<PathBuf>, CommandError> {
    Ok(linux::pick(locale))
}

/// The panel is an AppKit sheet, which answers through the main run loop. Await
/// it from an async command: blocking the main thread would deadlock.
#[cfg(target_os = "macos")]
pub(super) async fn pick_macos<R: tauri::Runtime>(
    window: tauri::WebviewWindow<R>,
    locale: Locale,
) -> Result<Option<PathBuf>, CommandError> {
    linux::pick_macos(window, locale)
        .await
        .map_err(|()| picker_error(locale))
}

pub(super) fn supported(path: &Path) -> bool {
    decode::supported(path)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod allowlist_tests {
    use super::*;

    struct TempAudio(PathBuf);
    impl TempAudio {
        fn new(ext: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "sambler-allowlist-test-{}.{}",
                uuid::Uuid::new_v4(),
                ext
            ));
            std::fs::write(&path, b"").unwrap();
            Self(path)
        }
    }
    impl Drop for TempAudio {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn allowlist_entry_is_single_use_and_canonicalized() {
        let registry = Transcriptions::new(Arc::new(|_, _| Ok("note".into())));
        let file = TempAudio::new("wav");
        let allowed = registry.allow(&file.0).expect("path allowed");
        let noop_emit: Emit = Arc::new(|_| {});

        // Non-canonical spelling pointing to the same file resolves to the same key.
        let alias = file
            .0
            .parent()
            .unwrap()
            .join(".")
            .join(file.0.file_name().unwrap());
        let (_resolved, _job) = registry
            .admit(
                alias.to_str().unwrap().to_owned(),
                Locale::Fr,
                noop_emit.clone(),
            )
            .expect("first admission succeeds");

        // Simulate job completion; the path must not remain allowlisted.
        lock(&registry.registry).active = None;
        let second = registry.admit(allowed, Locale::Fr, noop_emit);
        assert_eq!(
            second.err().map(|e| e.code).as_deref(),
            Some("file-not-authorized")
        );
    }
}
