//! One native thread owns SQLite, DPAPI work, reads and writes. The controller
//! only issues a text-free authorization ticket and submits completed text.

use crate::{
    ipc::{HistoryEntry, HistoryPage, HistoryQuery, HistoryStatus},
    model::{Language, RenderProfile, TakeId},
    ports::{Clipboard, ClipboardError, Protector},
    settings::HistoryOptions,
};
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Name of the database in the data folder.
pub(crate) const HISTORY_FILE: &str = "history.sqlite3";

const ENABLED: u64 = 1;
const SKIP_NEXT: u64 = 2;
const NEXT_GENERATION: u64 = 4;
const DAY: u64 = 86_400_000;
const BATCH: u32 = 32;
const PURGE_INTERVAL: Duration = Duration::from_secs(3600);
const BUSY_TIMEOUT: Duration = Duration::from_millis(2000);
/// Each one waits for [`BUSY_TIMEOUT`].
const APPEND_TRIES: usize = 3;

#[derive(Clone, Copy)]
pub(crate) struct Ticket(u64);

struct Policy {
    flags: AtomicU64,
    retention: AtomicU16,
    available: AtomicBool,
    // Serialize policy revocation with the final INSERT, never with DPAPI,
    // decryption or reads. Issuing a ticket is lock-free on the actor.
    commit: Mutex<()>,
}

impl Policy {
    fn new(options: &HistoryOptions, available: bool) -> Self {
        Self {
            flags: AtomicU64::new(u64::from(options.enabled)),
            retention: AtomicU16::new(options.retention_days),
            available: AtomicBool::new(available),
            commit: Mutex::new(()),
        }
    }

    /// Permission to archive a take starting now. Whether that take is the one
    /// to leave out is told apart, by [`Self::peek_skip_next`].
    fn authorize(&self) -> Option<Ticket> {
        let flags = self.flags.load(Ordering::Acquire);
        (flags & ENABLED != 0 && self.available.load(Ordering::Acquire))
            .then_some(Ticket(flags & !SKIP_NEXT))
    }

    fn peek_skip_next(&self) -> bool {
        self.flags.load(Ordering::Acquire) & SKIP_NEXT != 0
    }

    fn consume_skip_next(&self) {
        self.flags.fetch_and(!SKIP_NEXT, Ordering::AcqRel);
    }

    /// What a take that starts and completes at once would get.
    #[cfg(test)]
    fn ticket(&self) -> Option<Ticket> {
        let skipped = self.peek_skip_next();
        self.consume_skip_next();
        self.authorize().filter(|_| !skipped)
    }

    fn admits(&self, ticket: Ticket) -> bool {
        self.available.load(Ordering::Acquire)
            && self.flags.load(Ordering::Acquire) & !SKIP_NEXT == ticket.0
    }

    fn days(&self) -> u16 {
        self.retention.load(Ordering::Acquire)
    }

    fn configure(&self, options: &HistoryOptions, erase: bool) {
        let _commit = self.commit.lock().unwrap();
        self.retention
            .store(options.retention_days, Ordering::Release);
        let mut flags = self.flags.load(Ordering::Acquire);
        loop {
            let revoke = erase || (flags & ENABLED != 0 && !options.enabled);
            let next = if revoke {
                flags + NEXT_GENERATION
            } else {
                flags
            };
            let next = (next & !ENABLED) | u64::from(options.enabled);
            match self
                .flags
                .compare_exchange_weak(flags, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(current) => flags = current,
            }
        }
    }

    fn status(&self, entry_count: u32) -> HistoryStatus {
        let flags = self.flags.load(Ordering::Acquire);
        let available = self.available.load(Ordering::Acquire);
        HistoryStatus {
            enabled: available && flags & ENABLED != 0,
            retention_days: self.days(),
            entry_count,
            skip_next: available && flags & SKIP_NEXT != 0,
            available,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HistoryError {
    Unavailable,
    Database,
    Protection,
    NoText,
    Clipboard(ClipboardError),
}

/// Internal database error distinguishing transient SQLite locks from fatal
/// corruption or protection failures, without widening `HistoryError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DbError {
    Busy,
    Corrupt,
    Database,
    Protection,
    NoText,
    Clipboard(ClipboardError),
}

impl From<rusqlite::Error> for DbError {
    fn from(error: rusqlite::Error) -> Self {
        match error {
            rusqlite::Error::SqliteFailure(err, _) => match err.code {
                ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => Self::Busy,
                ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase => Self::Corrupt,
                _ => Self::Database,
            },
            _ => Self::Database,
        }
    }
}

impl DbError {
    fn into_public(self) -> HistoryError {
        match self {
            Self::Busy | Self::Corrupt | Self::Database => HistoryError::Database,
            Self::Protection => HistoryError::Protection,
            Self::NoText => HistoryError::NoText,
            Self::Clipboard(err) => HistoryError::Clipboard(err),
        }
    }

    fn disables_session(self) -> bool {
        matches!(self, Self::Corrupt | Self::Database | Self::Protection)
    }
}

type Result<T> = std::result::Result<T, HistoryError>;
type DbResult<T> = std::result::Result<T, DbError>;
type Reply<T> = mpsc::Sender<Result<T>>;

pub(crate) struct CompletedTake {
    pub id: TakeId,
    pub created: u64,
    pub language: Language,
    pub profile: RenderProfile,
    pub text: Arc<str>,
}

enum Request {
    Append(Ticket, CompletedTake),
    List(HistoryQuery, u64, Reply<HistoryPage>),
    Copy(String, Reply<()>),
    Delete(String, Reply<HistoryStatus>),
    Clear(Reply<HistoryStatus>),
    Retain(u16, Reply<()>),
    Status(Reply<HistoryStatus>),
}

#[derive(Clone)]
pub(crate) struct History(Arc<Handle>);

struct Handle {
    // Sender is dropped before joining, draining queued jobs at normal exit.
    sender: Option<SyncSender<Request>>,
    ephemeral: bool,
    worker: Mutex<Option<JoinHandle<()>>>,
    policy: Arc<Policy>,
    /// Monotonic generation incremented on every new `List` query or `Clear`
    /// so in-flight DPAPI search scans abort immediately when superseded.
    search_gen: Arc<AtomicU64>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.get_mut().unwrap().take() {
            let _ = worker.join();
        }
    }
}

impl History {
    pub(crate) fn spawn(
        path: Option<PathBuf>,
        options: &HistoryOptions,
        protector: Arc<dyn Protector>,
        clipboard: Arc<dyn Clipboard>,
    ) -> Self {
        let ephemeral = path.is_none();
        let policy = Arc::new(Policy::new(options, !ephemeral));
        let search_gen = Arc::new(AtomicU64::new(0));
        let (sender, worker) = if let Some(path) = path {
            let (tx, rx) = mpsc::sync_channel(32);
            let policy = policy.clone();
            let search_gen = search_gen.clone();
            match thread::Builder::new()
                .name("sambler-history".into())
                .spawn(move || {
                    let mut db = Database {
                        path,
                        conn: None,
                        session: Uuid::new_v4(),
                        protector,
                        clipboard,
                        policy,
                        search_gen,
                    };
                    db.run(rx);
                }) {
                Ok(worker) => (Some(tx), Some(worker)),
                Err(_) => (None, None),
            }
        } else {
            (None, None)
        };
        if sender.is_none() {
            policy.available.store(false, Ordering::Release);
        }
        Self(Arc::new(Handle {
            sender,
            ephemeral,
            worker: Mutex::new(worker),
            policy,
            search_gen,
        }))
    }

    pub(crate) fn authorize(&self) -> Option<Ticket> {
        self.0.policy.authorize()
    }

    /// Whether the user asked to leave the next dictation out. Reading it does
    /// not use it up: only a completed take does.
    pub(crate) fn peek_skip_next(&self) -> bool {
        self.0.policy.peek_skip_next()
    }

    /// The dictation to leave out is complete: archive the following ones.
    pub(crate) fn consume_skip_next(&self) {
        self.0.policy.consume_skip_next();
    }

    #[cfg(test)]
    fn ticket(&self) -> Option<Ticket> {
        self.0.policy.ticket()
    }

    pub(crate) fn archive(&self, ticket: Ticket, take: CompletedTake) {
        if let Some(sender) = &self.0.sender
            && sender.try_send(Request::Append(ticket, take)).is_err()
        {
            // An overloaded/disconnected writer cannot silently claim to be
            // archiving. Dictation and insertion remain independent.
            self.0.policy.available.store(false, Ordering::Release);
        }
    }

    fn request<T>(&self, request: impl FnOnce(Reply<T>) -> Request) -> Result<T> {
        let sender = self.0.sender.as_ref().ok_or(HistoryError::Unavailable)?;
        let (reply, result) = mpsc::channel();
        sender
            .send(request(reply))
            .map_err(|_| HistoryError::Unavailable)?;
        result.recv().map_err(|_| HistoryError::Unavailable)?
    }

    pub(crate) fn configure(&self, options: &HistoryOptions) -> Result<()> {
        let old_days = self.0.policy.days();
        self.0.policy.configure(options, false);
        if options.retention_days < old_days && self.0.sender.is_some() {
            self.request(|reply| Request::Retain(options.retention_days, reply))?;
        }
        Ok(())
    }

    pub(crate) fn invalidate_for_clear(&self, options: &HistoryOptions) {
        self.0.search_gen.fetch_add(1, Ordering::AcqRel);
        self.0.policy.configure(options, true);
    }

    pub(crate) fn clear(&self) -> Result<HistoryStatus> {
        self.0.search_gen.fetch_add(1, Ordering::AcqRel);
        match self.request(Request::Clear) {
            Err(HistoryError::Unavailable) if self.0.ephemeral => Ok(self.0.policy.status(0)),
            result => result,
        }
    }

    pub(crate) fn status(&self) -> HistoryStatus {
        self.request(Request::Status)
            .unwrap_or_else(|_| self.0.policy.status(0))
    }

    pub(crate) fn skip_next(&self, skip: bool) -> HistoryStatus {
        if self.0.policy.available.load(Ordering::Acquire) {
            if skip {
                self.0.policy.flags.fetch_or(SKIP_NEXT, Ordering::AcqRel);
            } else {
                self.0.policy.flags.fetch_and(!SKIP_NEXT, Ordering::AcqRel);
            }
        }
        self.status()
    }

    pub(crate) fn page(&self, query: HistoryQuery) -> Result<HistoryPage> {
        if self.0.ephemeral {
            return Ok(HistoryPage {
                entries: Vec::new(),
                next_cursor: None,
            });
        }
        let generation = self.0.search_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.request(|reply| Request::List(query, generation, reply))
    }

    pub(crate) fn delete(&self, id: String) -> Result<HistoryStatus> {
        self.request(|reply| Request::Delete(id, reply))
    }

    pub(crate) fn copy(&self, id: String) -> Result<()> {
        self.request(|reply| Request::Copy(id, reply))
    }
}

struct Database {
    path: PathBuf,
    conn: Option<Connection>,
    session: Uuid,
    protector: Arc<dyn Protector>,
    clipboard: Arc<dyn Clipboard>,
    policy: Arc<Policy>,
    search_gen: Arc<AtomicU64>,
}

/// A file that stays must be reported: the person asked for its erasure. Not a
/// reason to turn the history off, hence `Busy`.
fn remove_if_present(path: &Path) -> DbResult<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(DbError::Busy),
        _ => Ok(()),
    }
}

impl Database {
    fn run(&mut self, requests: Receiver<Request>) {
        let result = self.maintain_db(now_ms());
        let _ = self.record_failure(result);
        let mut next_purge = Instant::now() + PURGE_INTERVAL;
        loop {
            if Instant::now() >= next_purge {
                let result = self.maintain_db(now_ms());
                let _ = self.record_failure(result);
                next_purge = Instant::now() + PURGE_INTERVAL;
            }
            match requests.recv_timeout(next_purge.saturating_duration_since(Instant::now())) {
                Ok(request) => self.process(request, now_ms()),
                Err(RecvTimeoutError::Timeout) => (),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn record_failure<T>(&self, result: DbResult<T>) -> Result<T> {
        match result {
            Ok(value) => Ok(value),
            Err(err) => {
                // Transient SQLITE_BUSY / SQLITE_LOCKED errors must not
                // permanently disable history for the remainder of the session.
                if err.disables_session() {
                    self.policy.available.store(false, Ordering::Release);
                }
                Err(err.into_public())
            }
        }
    }

    fn process(&mut self, request: Request, now: u64) {
        match request {
            Request::Append(ticket, value) => {
                // Nobody waits for the answer: insist rather than lose the text.
                let mut result = self.append_db(ticket, &value, now);
                for _ in 1..APPEND_TRIES {
                    if !matches!(result, Err(DbError::Busy)) {
                        break;
                    }
                    result = self.append_db(ticket, &value, now);
                }
                let _ = self.record_failure(result);
            }
            Request::List(query, generation, reply) => {
                let result = self.page_for_gen(query, generation, now);
                let _ = reply.send(self.record_failure(result));
            }
            Request::Copy(id, reply) => {
                let result = self.copy_db(&id, now);
                let _ = reply.send(self.record_failure(result));
            }
            Request::Delete(id, reply) => {
                let result = self.delete_db(Some(&id)).and_then(|()| self.status_db(now));
                let _ = reply.send(self.record_failure(result));
            }
            Request::Clear(reply) => {
                let result = self.delete_db(None).and_then(|()| self.status_db(now));
                let _ = reply.send(self.record_failure(result));
            }
            Request::Status(reply) => {
                let result = self.status_db(now);
                let _ = reply.send(self.record_failure(result));
            }
            Request::Retain(days, reply) => {
                let result = self.retain_db(days, now);
                let _ = reply.send(self.record_failure(result));
            }
        }
    }

    fn open(&mut self, create: bool) -> DbResult<Option<&Connection>> {
        if self.conn.is_none()
            && (create || self.path.try_exists().map_err(|_| DbError::Database)?)
        {
            let conn = Connection::open(&self.path)?;
            conn.busy_timeout(BUSY_TIMEOUT)?;
            conn.execute_batch(
                "PRAGMA auto_vacuum = INCREMENTAL;
                PRAGMA secure_delete = ON;
                CREATE TABLE IF NOT EXISTS history (
                    id TEXT PRIMARY KEY NOT NULL,
                    created_at_ms INTEGER NOT NULL,
                    expires_at_ms INTEGER NOT NULL,
                    language INTEGER NOT NULL,
                    profile INTEGER NOT NULL,
                    protected_text BLOB NOT NULL
                );
                CREATE INDEX IF NOT EXISTS history_newest ON history(created_at_ms DESC, id DESC);
                CREATE INDEX IF NOT EXISTS history_expiration ON history(expires_at_ms);",
            )?;
            self.conn = Some(conn);
        }
        Ok(self.conn.as_ref())
    }

    fn wipe_and_recreate(&mut self) -> DbResult<()> {
        self.conn = None;
        // Explicit user clear must never retain a `.bad` backup of old history
        // data on disk: delete the corrupt database, any legacy `.bad` file,
        // and all SQLite sidecars before recreating an empty database.
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(DbError::Database),
        }
        let mut removed = Ok(());
        for suffix in [".bad", "-wal", "-shm", "-journal"] {
            removed = removed.and(remove_if_present(&append_extension(&self.path, suffix)));
        }
        removed = removed.and(self.remove_archives());
        self.open(true)?;
        self.policy.available.store(true, Ordering::Release);
        removed
    }

    /// Delete the databases set aside when their key was lost
    /// (`Store::quarantine_unreadable_protected_files`), sidecars included.
    fn remove_archives(&self) -> DbResult<()> {
        let (Some(folder), Some(name)) = (
            self.path.parent(),
            self.path.file_name().and_then(|name| name.to_str()),
        ) else {
            return Ok(());
        };
        let mut removed = Ok(());
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let archived = entry
                .file_name()
                .to_str()
                .and_then(|found| found.strip_prefix(name))
                .is_some_and(|rest| rest.contains(".unreadable-"));
            if archived {
                removed = removed.and(remove_if_present(&entry.path()));
            }
        }
        removed
    }

    fn maintain_db(&mut self, now: u64) -> DbResult<()> {
        self.retain_db(self.policy.days(), now)
    }

    fn retain_db(&mut self, days: u16, now: u64) -> DbResult<()> {
        if let Some(conn) = self.open(false)? {
            let deleted = conn.execute(
                "DELETE FROM history WHERE expires_at_ms <= ?1 OR created_at_ms + ?2 <= ?1",
                params![now, days_ms(days)],
            )?;
            conn.execute(
                "UPDATE history SET expires_at_ms = created_at_ms + ?1 WHERE expires_at_ms > created_at_ms + ?1",
                [days_ms(days)],
            )?;
            if deleted > 0 {
                let _ = conn.execute_batch("PRAGMA incremental_vacuum;");
            }
        }
        Ok(())
    }

    fn append_db(&mut self, ticket: Ticket, take: &CompletedTake, now: u64) -> DbResult<()> {
        if !self.policy.admits(ticket) {
            return Ok(());
        }
        let sealed = self
            .protector
            .protect(take.text.as_bytes())
            .map_err(|_| DbError::Protection)?;
        let id = format!("{}-{:016x}", self.session.simple(), take.id.0);
        let policy = self.policy.clone();
        let _commit = policy.commit.lock().unwrap();
        if !policy.admits(ticket) {
            return Ok(());
        }
        let expires = take.created.saturating_add(days_ms(policy.days()));
        if expires <= now {
            return Ok(());
        }
        self.open(true)?.unwrap().execute(
            "INSERT INTO history (id, created_at_ms, expires_at_ms, language, profile, protected_text)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(id) DO NOTHING",
            params![id, take.created, expires, encode_language(take.language), encode_profile(take.profile), sealed],
        )?;
        Ok(())
    }

    fn page_for_gen(
        &mut self,
        query: HistoryQuery,
        generation: u64,
        now: u64,
    ) -> DbResult<HistoryPage> {
        if self.search_gen.load(Ordering::Acquire) != generation {
            return Ok(HistoryPage {
                entries: Vec::new(),
                next_cursor: None,
            });
        }
        let days = days_ms(self.policy.days());
        let protector = self.protector.clone();
        let search_gen = self.search_gen.clone();
        let mut entries = Vec::new();
        let mut next_cursor = None;
        let page_len = query.limit.unwrap_or(50).clamp(1, 200) as usize;
        let search = query
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| Zeroizing::new(s.to_lowercase()));
        let Some(conn) = self.open(false)? else {
            return Ok(HistoryPage {
                entries,
                next_cursor,
            });
        };
        let mut cursor = query.cursor.as_deref().and_then(parse_cursor);
        loop {
            if search_gen.load(Ordering::Acquire) != generation {
                return Ok(HistoryPage {
                    entries: Vec::new(),
                    next_cursor: None,
                });
            }
            let (before, before_id) = cursor.take().unwrap_or((i64::MAX as u64, String::new()));
            let mut statement = conn.prepare_cached("SELECT id, created_at_ms, MIN(expires_at_ms, created_at_ms + ?1), language, profile, protected_text
                FROM history WHERE expires_at_ms > ?2 AND created_at_ms + ?1 > ?2
                    AND (created_at_ms, id) < (?3, ?4)
                ORDER BY created_at_ms DESC, id DESC LIMIT ?5")?;
            // Only this batch of ciphertext is read before decryption.
            let rows = statement
                .query_map(params![days, now, before, before_id, BATCH], read_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let count = rows.len();
            for (mut entry, sealed) in rows {
                if search_gen.load(Ordering::Acquire) != generation {
                    return Ok(HistoryPage {
                        entries: Vec::new(),
                        next_cursor: None,
                    });
                }
                let decrypted = decrypt_zeroizing(&*protector, &sealed);
                cursor = Some((entry.created_at_ms, entry.id.clone()));
                let matches = match (&search, &decrypted) {
                    (None, _) => true,
                    (Some(pattern), Some(text)) => {
                        let lowered = Zeroizing::new(text.to_lowercase());
                        lowered.contains(pattern.as_str())
                    }
                    (Some(_), None) => false,
                };
                if matches {
                    if entries.len() == page_len {
                        next_cursor = entries.last().map(|last: &HistoryEntry| {
                            format!("{}:{}", last.created_at_ms, last.id)
                        });
                        return Ok(HistoryPage {
                            entries,
                            next_cursor,
                        });
                    }
                    entry.text = decrypted.map(|plain| (*plain).clone());
                    entries.push(entry);
                }
            }
            if count < BATCH as usize {
                return Ok(HistoryPage {
                    entries,
                    next_cursor,
                });
            }
        }
    }

    fn copy_db(&mut self, id: &str, now: u64) -> DbResult<()> {
        let days = days_ms(self.policy.days());
        let sealed: Vec<u8> = self
            .open(false)?
            .ok_or(DbError::NoText)?
            .query_row(
                "SELECT protected_text FROM history WHERE id = ?1 AND expires_at_ms > ?2 AND created_at_ms + ?3 > ?2",
                params![id, now, days],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(DbError::NoText)?;
        let plain = self
            .protector
            .unprotect(&sealed)
            .map_err(|_| DbError::NoText)?;
        let text = std::str::from_utf8(&plain).map_err(|_| DbError::NoText)?;
        self.clipboard
            .copy_private(text)
            .map_err(DbError::Clipboard)
    }

    fn delete_db(&mut self, id: Option<&str>) -> DbResult<()> {
        match id {
            Some(id) => {
                if let Some(conn) = self.open(false)? {
                    conn.execute("DELETE FROM history WHERE id = ?1", [id])?;
                }
                Ok(())
            }
            None => {
                let cleared = (|| -> DbResult<()> {
                    if let Some(conn) = self.open(false)? {
                        conn.execute("DELETE FROM history", [])?;
                        conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;")?;
                    }
                    Ok(())
                })();
                match cleared {
                    Ok(()) => {
                        let backup = remove_if_present(&append_extension(&self.path, ".bad"));
                        let archives = self.remove_archives();
                        self.policy.available.store(true, Ordering::Release);
                        backup.and(archives)
                    }
                    Err(DbError::Corrupt | DbError::Database) => self.wipe_and_recreate(),
                    Err(err) => Err(err),
                }
            }
        }
    }

    fn status_db(&mut self, now: u64) -> DbResult<HistoryStatus> {
        let days = days_ms(self.policy.days());
        let count = match self.open(false)? {
            Some(conn) => conn.query_row(
                "SELECT COUNT(*) FROM history WHERE expires_at_ms > ?1 AND created_at_ms + ?2 > ?1",
                params![now, days],
                |row| row.get::<_, u64>(0),
            )?,
            None => 0,
        };
        Ok(self.policy.status(u32::try_from(count).unwrap_or(u32::MAX)))
    }

    #[cfg(test)]
    fn maintain(&mut self, now: u64) -> Result<()> {
        let result = self.maintain_db(now);
        self.record_failure(result)
    }

    #[cfg(test)]
    fn retain(&mut self, days: u16, now: u64) -> Result<()> {
        let result = self.retain_db(days, now);
        self.record_failure(result)
    }

    #[cfg(test)]
    fn append(&mut self, ticket: Ticket, take: CompletedTake, now: u64) -> Result<()> {
        let result = self.append_db(ticket, &take, now);
        self.record_failure(result)
    }

    #[cfg(test)]
    fn page(&mut self, query: HistoryQuery, now: u64) -> Result<HistoryPage> {
        let generation = self.search_gen.load(Ordering::Acquire);
        let result = self.page_for_gen(query, generation, now);
        self.record_failure(result)
    }

    #[cfg(test)]
    fn copy(&mut self, id: &str, now: u64) -> Result<()> {
        let result = self.copy_db(id, now);
        self.record_failure(result)
    }

    #[cfg(test)]
    fn delete(&mut self, id: Option<&str>) -> Result<()> {
        let result = self.delete_db(id);
        self.record_failure(result)
    }

    #[cfg(test)]
    fn status(&mut self, now: u64) -> Result<HistoryStatus> {
        let result = self.status_db(now);
        self.record_failure(result)
    }
}

fn append_extension(path: &Path, suffix: &str) -> PathBuf {
    let mut os = OsString::from(path.as_os_str());
    os.push(suffix);
    PathBuf::from(os)
}

fn read_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(HistoryEntry, Vec<u8>)> {
    Ok((
        HistoryEntry {
            id: row.get(0)?,
            created_at_ms: row.get(1)?,
            expires_at_ms: row.get(2)?,
            language: Language::from_storage_id(row.get::<_, u8>(3)?),
            profile: if row.get::<_, u8>(4)? == 0 {
                RenderProfile::Natural
            } else {
                RenderProfile::Faithful
            },
            text: None,
        },
        row.get(5)?,
    ))
}

fn decrypt_zeroizing(protector: &dyn Protector, sealed: &[u8]) -> Option<Zeroizing<String>> {
    let plain = protector.unprotect(sealed).ok()?;
    std::str::from_utf8(&plain)
        .ok()
        .map(|text| Zeroizing::new(text.to_owned()))
}

fn encode_language(value: Language) -> u8 {
    value.to_storage_id()
}
fn encode_profile(value: RenderProfile) -> u8 {
    match value {
        RenderProfile::Natural => 0,
        RenderProfile::Faithful => 1,
    }
}
fn days_ms(days: u16) -> u64 {
    u64::from(days) * DAY
}
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn parse_cursor(cursor: &str) -> Option<(u64, String)> {
    let (time, id) = cursor.split_once(':')?;
    let time: i64 = time.parse().ok()?;
    if id.len() != 49 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return None;
    }
    Some((u64::try_from(time).ok()?, id.to_owned()))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod archive_tests {
    use super::*;
    use crate::ports::ProtectError;

    struct Plain;
    impl Protector for Plain {
        fn protect(&self, plain: &[u8]) -> std::result::Result<Vec<u8>, ProtectError> {
            Ok(plain.to_vec())
        }
        fn unprotect(&self, blob: &[u8]) -> std::result::Result<Zeroizing<Vec<u8>>, ProtectError> {
            Ok(Zeroizing::new(blob.to_vec()))
        }
    }

    struct NoClipboard;
    impl Clipboard for NoClipboard {
        fn copy_private(&self, _: &str) -> std::result::Result<(), ClipboardError> {
            Err(ClipboardError::Other)
        }
    }

    #[test]
    fn skipping_is_only_used_up_on_request() {
        let policy = Policy::new(
            &HistoryOptions {
                enabled: true,
                retention_days: 7,
            },
            true,
        );
        policy.flags.fetch_or(SKIP_NEXT, Ordering::AcqRel);
        for _ in 0..3 {
            assert!(policy.peek_skip_next());
            assert!(policy.authorize().is_some());
        }
        let before = policy.authorize().unwrap();
        policy.consume_skip_next();
        assert!(!policy.peek_skip_next());
        // A ticket issued while the flag was set is still valid.
        assert!(policy.admits(before));
    }

    #[cfg(windows)]
    #[test]
    fn an_archive_that_cannot_be_deleted_is_reported() {
        use std::os::windows::fs::OpenOptionsExt;
        let folder = std::env::temp_dir().join(format!("sambler-history-held-{}", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        let archive = folder.join("history.sqlite3.unreadable-1700000000");
        fs::write(&archive, b"old").unwrap();
        let held = fs::File::options()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ only: it cannot be deleted.
            .open(&archive)
            .unwrap();
        let options = HistoryOptions {
            enabled: true,
            retention_days: 7,
        };
        let history = History::spawn(
            Some(folder.join(HISTORY_FILE)),
            &options,
            Arc::new(Plain),
            Arc::new(NoClipboard),
        );
        assert!(history.clear().is_err());
        drop(held);
        // The history itself still works, and the next try succeeds.
        assert!(history.clear().unwrap().available);
        assert!(!archive.exists());
        drop(history);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn clearing_the_history_also_deletes_the_archived_databases() {
        for corrupt in [false, true] {
            let folder =
                std::env::temp_dir().join(format!("sambler-history-archive-{}", Uuid::new_v4()));
            fs::create_dir(&folder).unwrap();
            let path = folder.join(HISTORY_FILE);
            if corrupt {
                fs::write(&path, b"this is definitely not a sqlite database").unwrap();
            }
            let archives = [
                "history.sqlite3.unreadable-1700000000",
                "history.sqlite3-wal.unreadable-1700000000",
            ];
            let kept = ["notes.bin.unreadable-1700000000", "settings.json"];
            for name in archives.iter().chain(&kept) {
                fs::write(folder.join(name), b"old").unwrap();
            }
            let options = HistoryOptions {
                enabled: true,
                retention_days: 7,
            };
            let history =
                History::spawn(Some(path), &options, Arc::new(Plain), Arc::new(NoClipboard));
            assert!(history.clear().unwrap().available);
            for name in archives {
                assert!(!folder.join(name).exists(), "{name} ({corrupt})");
            }
            for name in kept {
                assert!(folder.join(name).exists(), "{name}");
            }
            drop(history);
            fs::remove_dir_all(&folder).unwrap();
        }
    }
}
