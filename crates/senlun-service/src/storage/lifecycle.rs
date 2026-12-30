//! Managed generation directory layout, atomic `CURRENT` publishing,
//! cross-process `flock` ownership guards, and open entrypoint separation.

use std::{
    error::Error,
    fs::{self, File, OpenOptions, TryLockError},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    metrics::{configure_limit, configure_runtime_connection},
    schema::{CONTROL_SCHEMA_VERSION, METRICS_SCHEMA_VERSION, initialize_fresh_pair},
    unix_time_ms,
};

pub(crate) const LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const CONTROL_FILE_NAME: &str = "senlun.db";
pub(crate) const METRICS_FILE_NAME: &str = "senlun.metrics.db";
const SERVE_LOCK_NAME: &str = ".senlun.serve.lock";
const LIFECYCLE_LOCK_NAME: &str = ".senlun.lifecycle.lock";
const CURRENT_LINK_NAME: &str = "CURRENT";
const GENERATIONS_DIR_NAME: &str = "generations";
const INIT_READY_MARKER: &str = ".managed-init-ready";
const DEFAULT_KEEP_ROLLBACK_GENERATIONS: usize = 1;
const MAX_KEEP_ROLLBACK_GENERATIONS: usize = 64;

#[derive(Debug)]
pub(crate) enum LifecycleLockError {
    Timeout,
    Other(Box<dyn Error + Send + Sync>),
}

impl std::fmt::Display for LifecycleLockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => f.write_str("timed out waiting for database lifecycle lock"),
            Self::Other(err) => err.fmt(f),
        }
    }
}

impl Error for LifecycleLockError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Timeout => None,
            Self::Other(err) => Some(err.as_ref()),
        }
    }
}

pub(crate) fn parse_keep_rollback_generations() -> Result<usize, Box<dyn Error + Send + Sync>> {
    match std::env::var("SENLUN_KEEP_ROLLBACK_GENERATIONS") {
        Ok(raw) => {
            let parsed = raw.parse::<usize>().map_err(
                |_| "SENLUN_KEEP_ROLLBACK_GENERATIONS must be an integer between 1 and 64",
            )?;
            if !(1..=MAX_KEEP_ROLLBACK_GENERATIONS).contains(&parsed) {
                return Err("SENLUN_KEEP_ROLLBACK_GENERATIONS must be between 1 and 64".into());
            }
            Ok(parsed)
        }
        Err(std::env::VarError::NotPresent) => Ok(DEFAULT_KEEP_ROLLBACK_GENERATIONS),
        Err(err) => Err(Box::new(err)),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StoreLayout {
    pub database_path: PathBuf,
    pub parent_dir: PathBuf,
    pub state_root: PathBuf,
    pub serve_lock_path: PathBuf,
    pub lifecycle_lock_path: PathBuf,
    pub current_link: PathBuf,
    pub generations_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ActiveGeneration {
    pub gen_id: String,
    pub dir: PathBuf,
    pub control_path: PathBuf,
    pub metrics_path: PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InitReadyMarker {
    store_id: String,
    gen_id: String,
    created_at_ms: u64,
}

/// Exclusive process lock held by an active `serve` instance or offline `restore` / `initialize_fresh`.
pub(crate) struct ServeLockGuard {
    _file: File,
}

/// Cross-process shared lifecycle lock (`LOCK_SH`) backed by a dedicated open file description.
pub(crate) struct SharedLifecycleGuard {
    _file: File,
}

/// Cross-process exclusive lifecycle lock (`LOCK_EX`) backed by a dedicated open file description.
pub(crate) struct ExclusiveLifecycleGuard {
    _file: File,
}

/// Marker trait accepted by helpers that require at least a shared lifecycle lock.
pub(crate) trait LifecycleLockToken {}
impl LifecycleLockToken for SharedLifecycleGuard {}
impl LifecycleLockToken for ExclusiveLifecycleGuard {}

impl StoreLayout {
    pub(crate) fn from_database_path(
        database_path: &Path,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let file_name = database_path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty() && *name != "." && *name != "..")
            .ok_or("SENLUN_DATABASE_PATH must end in a valid UTF-8 file name")?;
        if file_name.contains('/') || file_name.contains('\0') {
            return Err("SENLUN_DATABASE_PATH contains invalid path characters".into());
        }
        let parent_dir = database_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let state_root = parent_dir.join(format!("{file_name}.store"));
        Ok(Self {
            database_path: database_path.to_path_buf(),
            parent_dir,
            serve_lock_path: state_root.join(SERVE_LOCK_NAME),
            lifecycle_lock_path: state_root.join(LIFECYCLE_LOCK_NAME),
            current_link: state_root.join(CURRENT_LINK_NAME),
            generations_dir: state_root.join(GENERATIONS_DIR_NAME),
            state_root,
        })
    }

    pub(crate) fn ensure_root_and_locks(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        if !self.parent_dir.exists() {
            fs::create_dir_all(&self.parent_dir)?;
            set_private_dir(&self.parent_dir)?;
        }
        let created_root = if self.state_root.exists() {
            ensure_private_dir(&self.state_root, "managed storage root")?;
            false
        } else {
            fs::create_dir(&self.state_root)?;
            set_private_dir(&self.state_root)?;
            true
        };
        if self.generations_dir.exists() {
            ensure_private_dir(&self.generations_dir, "generations directory")?;
        } else {
            fs::create_dir(&self.generations_dir)?;
            set_private_dir(&self.generations_dir)?;
        }
        ensure_lock_file(&self.serve_lock_path)?;
        ensure_lock_file(&self.lifecycle_lock_path)?;
        if created_root {
            fsync_dir(&self.state_root)?;
            fsync_dir(&self.parent_dir)?;
        }
        Ok(())
    }

    /// Verifies that an already-initialized managed storage root exists without creating
    /// any directories or lock files on nonexistent paths (used by online backup).
    pub(crate) fn verify_existing_root_and_locks(
        &self,
    ) -> Result<(), Box<dyn Error + Send + Sync>> {
        if !self.state_root.exists() {
            return Err(format!(
                "managed storage root does not exist: {}",
                self.state_root.display()
            )
            .into());
        }
        ensure_private_dir(&self.state_root, "managed storage root")?;
        ensure_private_dir(&self.generations_dir, "generations directory")?;
        ensure_private_regular_file(&self.serve_lock_path, "lock file")?;
        ensure_private_regular_file(&self.lifecycle_lock_path, "lock file")?;
        if !current_exists(self) {
            return Err(format!(
                "active generation link does not exist: {}",
                self.current_link.display()
            )
            .into());
        }
        Ok(())
    }
}

impl ServeLockGuard {
    pub(crate) fn try_acquire_nonblocking(
        layout: &StoreLayout,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let file = open_lock_fd(&layout.serve_lock_path)?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Err(
                "another Senlun Service instance is currently running on this storage root; stop it before running this operation"
                    .into(),
            ),
            Err(TryLockError::Error(error)) => Err(Box::new(error)),
        }
    }
}

impl SharedLifecycleGuard {
    pub(crate) fn acquire(
        layout: &StoreLayout,
        timeout: Duration,
    ) -> Result<Self, LifecycleLockError> {
        let file = acquire_flock_with_timeout(&layout.lifecycle_lock_path, false, timeout)?;
        Ok(Self { _file: file })
    }
}

impl ExclusiveLifecycleGuard {
    pub(crate) fn acquire(
        layout: &StoreLayout,
        timeout: Duration,
    ) -> Result<Self, LifecycleLockError> {
        let file = acquire_flock_with_timeout(&layout.lifecycle_lock_path, true, timeout)?;
        Ok(Self { _file: file })
    }
}

fn open_lock_fd(path: &Path) -> Result<File, Box<dyn Error + Send + Sync>> {
    ensure_private_regular_file(path, "lock file")?;
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    Ok(file)
}

fn acquire_flock_with_timeout(
    path: &Path,
    exclusive: bool,
    timeout: Duration,
) -> Result<File, LifecycleLockError> {
    let file = open_lock_fd(path).map_err(LifecycleLockError::Other)?;
    let deadline = Instant::now() + timeout;
    let mut backoff = Duration::from_millis(2);
    loop {
        let attempt = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match attempt {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(LifecycleLockError::Timeout);
                }
                std::thread::sleep(backoff.min(deadline.saturating_duration_since(now)));
                backoff = (backoff * 2).min(Duration::from_millis(15));
            }
            Err(TryLockError::Error(error)) => {
                return Err(LifecycleLockError::Other(Box::new(error)));
            }
        }
    }
}

/// Fault-tolerantly reads the `gen_id` referenced by `CURRENT` without opening or validating
/// files inside the target generation (used by offline disaster restore and fast admin checks).
pub(crate) fn read_current_gen_id_lossy(layout: &StoreLayout) -> Option<String> {
    let target = fs::read_link(&layout.current_link).ok()?;
    let target_str = target.to_str()?;
    let gen_id = target_str
        .strip_prefix("generations/")
        .filter(|id| is_valid_gen_id(id))?;
    Some(gen_id.to_owned())
}

/// Resolves `<state_root>/CURRENT` into canonical file paths while a lifecycle lock is held.
pub(crate) fn resolve_active_generation(
    layout: &StoreLayout,
    _lock: &dyn LifecycleLockToken,
) -> Result<ActiveGeneration, Box<dyn Error + Send + Sync>> {
    let target = fs::read_link(&layout.current_link)?;
    let target_str = target
        .to_str()
        .ok_or("CURRENT symlink contains non-UTF-8 characters")?;
    let gen_id = target_str
        .strip_prefix("generations/")
        .filter(|id| is_valid_gen_id(id))
        .ok_or("CURRENT symlink target violates generations/<32-hex> invariant")?;
    let dir = layout.generations_dir.join(gen_id);
    ensure_private_dir(&dir, "active generation directory")?;
    let control_path = dir.join(CONTROL_FILE_NAME);
    let metrics_path = dir.join(METRICS_FILE_NAME);
    ensure_private_regular_file(&control_path, "control database")?;
    ensure_private_regular_file(&metrics_path, "metrics database")?;
    Ok(ActiveGeneration {
        gen_id: gen_id.to_owned(),
        dir,
        control_path,
        metrics_path,
    })
}

pub(crate) fn current_exists(layout: &StoreLayout) -> bool {
    fs::symlink_metadata(&layout.current_link).is_ok()
}

/// Initializes a brand-new generation or resumes a crash-interrupted `.managed-init-ready`
/// generation under exclusive serve + lifecycle locks.
#[allow(clippy::too_many_lines)]
pub(crate) fn initialize_fresh(
    layout: &StoreLayout,
    max_database_bytes: u64,
    _serve_lock: &ServeLockGuard,
    lifecycle_lock: &ExclusiveLifecycleGuard,
) -> Result<ActiveGeneration, Box<dyn Error + Send + Sync>> {
    if fs::symlink_metadata(&layout.database_path).is_ok() {
        return Err(format!(
            "refusing to initialize managed store while unmanaged file exists at {}",
            layout.database_path.display()
        )
        .into());
    }

    // 1. Clean ONLY verified managed temporary `.CURRENT.next-<32hex>` symlinks targeting
    //    `generations/<32hex>`. Preserve any regular file, foreign symlink, or forged name and refuse init.
    for entry in fs::read_dir(&layout.state_root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            SERVE_LOCK_NAME | LIFECYCLE_LOCK_NAME | GENERATIONS_DIR_NAME
        ) {
            continue;
        }
        if is_managed_temp_current_link(&entry, &name_str)? {
            fs::remove_file(entry.path())?;
            continue;
        }
        return Err(format!(
            "refusing to initialize non-empty storage root with unexpected entry: {name_str}"
        )
        .into());
    }

    let mut named_generations = Vec::new();
    for entry in fs::read_dir(&layout.generations_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let file_type = entry.file_type()?;
        if file_type.is_dir()
            && is_managed_init_partial_name(&name_str)
            && dir_contains_only_managed_files(&entry.path())
        {
            fs::remove_dir_all(entry.path())?;
            continue;
        }
        if is_valid_gen_id(&name_str) && file_type.is_dir() {
            named_generations.push((name_str.into_owned(), entry.path()));
            continue;
        }
        return Err(format!(
            "refusing to initialize generations directory with unexpected entry: {name_str}"
        )
        .into());
    }

    // 2. If exactly one generation has a valid `.managed-init-ready` marker, resume publish steps 4-6.
    if named_generations.len() == 1 {
        let (gen_id, gen_dir) = &named_generations[0];
        let marker_path = gen_dir.join(INIT_READY_MARKER);
        if marker_path.is_file() {
            let raw = fs::read_to_string(&marker_path)?;
            let marker: InitReadyMarker = serde_json::from_str(&raw)?;
            if marker.gen_id == *gen_id {
                let control_path = gen_dir.join(CONTROL_FILE_NAME);
                let metrics_path = gen_dir.join(METRICS_FILE_NAME);
                validate_pair_files(
                    &control_path,
                    &metrics_path,
                    max_database_bytes,
                    Some(&marker.store_id),
                )?;
                fsync_dir(&layout.generations_dir)?;
                switch_current_symlink(layout, gen_id)?;
                let _ = fs::remove_file(&marker_path);
                fsync_dir(gen_dir)?;
                return resolve_active_generation(layout, lifecycle_lock);
            }
        }
        return Err(
            "refusing to adopt unmanaged generation without CURRENT or valid init marker".into(),
        );
    }
    if !named_generations.is_empty() {
        return Err("refusing to initialize with multiple unnamed/unlinked generations".into());
    }

    // 3. Build fresh pair inside `generations/.init-<uuid>.partial/` and publish via 6-step protocol.
    let gen_id = Uuid::new_v4().simple().to_string();
    let partial_dir = layout
        .generations_dir
        .join(format!(".init-{}.partial", Uuid::new_v4().simple()));
    fs::create_dir(&partial_dir)?;
    set_private_dir(&partial_dir)?;

    let build_result = (|| -> Result<ActiveGeneration, Box<dyn Error + Send + Sync>> {
        let control_path = partial_dir.join(CONTROL_FILE_NAME);
        let metrics_path = partial_dir.join(METRICS_FILE_NAME);
        create_private_file(&control_path)?;
        create_private_file(&metrics_path)?;

        let now_ms = unix_time_ms().map_err(|e| -> Box<dyn Error + Send + Sync> { Box::new(e) })?;
        let now_i64 = i64::try_from(now_ms)?;
        let store_id = {
            let mut control = Connection::open(&control_path)?;
            let mut metrics = Connection::open(&metrics_path)?;
            control.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = DELETE;")?;
            metrics.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = DELETE;")?;
            configure_limit(&control, "main", max_database_bytes)?;
            configure_limit(&metrics, "main", max_database_bytes)?;
            let store_id = initialize_fresh_pair(&mut control, &mut metrics, now_i64)?;
            configure_runtime_connection(&control, false, max_database_bytes)?;
            configure_runtime_connection(&metrics, true, max_database_bytes)?;
            store_id
        };

        let marker_path = partial_dir.join(INIT_READY_MARKER);
        create_private_file(&marker_path)?;
        let marker = InitReadyMarker {
            store_id,
            gen_id: gen_id.clone(),
            created_at_ms: now_ms,
        };
        {
            let mut f = OpenOptions::new().write(true).open(&marker_path)?;
            f.write_all(serde_json::to_string(&marker)?.as_bytes())?;
            f.sync_all()?;
        }

        // 6-step atomic publish sequence.
        File::open(&control_path)?.sync_all()?;
        File::open(&metrics_path)?.sync_all()?;
        fsync_dir(&partial_dir)?;
        super::crash_sync("init_partial");

        let final_dir = layout.generations_dir.join(&gen_id);
        fs::rename(&partial_dir, &final_dir)?;
        fsync_dir(&layout.generations_dir)?;
        super::crash_sync("init_ready_before_current");

        switch_current_symlink(layout, &gen_id)?;

        let _ = fs::remove_file(final_dir.join(INIT_READY_MARKER));
        fsync_dir(&final_dir)?;

        resolve_active_generation(layout, lifecycle_lock)
    })();

    if build_result.is_err() {
        let _ = fs::remove_dir_all(&partial_dir);
    }
    build_result
}

/// Publishes a pre-validated temporary generation directory (used by `restore`) via the 6-step
/// atomic sequence and prunes excess rollback generations while explicitly protecting `prev_gen_id`
/// and preserving any unmanaged entries.
#[allow(clippy::too_many_arguments)]
pub(crate) fn publish_restored_generation(
    layout: &StoreLayout,
    partial_dir: &Path,
    gen_id: &str,
    prev_gen_id: Option<&str>,
    active_store_id: &str,
    keep_rollbacks: usize,
    _serve_lock: &ServeLockGuard,
    lifecycle_lock: &ExclusiveLifecycleGuard,
) -> Result<ActiveGeneration, Box<dyn Error + Send + Sync>> {
    File::open(partial_dir.join(CONTROL_FILE_NAME))?.sync_all()?;
    File::open(partial_dir.join(METRICS_FILE_NAME))?.sync_all()?;
    fsync_dir(partial_dir)?;

    let final_dir = layout.generations_dir.join(gen_id);
    fs::rename(partial_dir, &final_dir)?;
    fsync_dir(&layout.generations_dir)?;
    super::crash_sync("restore_before_current_swap");

    switch_current_symlink(layout, gen_id)?;
    super::crash_sync("restore_after_current_swap_before_prune");

    prune_rollback_generations(layout, gen_id, prev_gen_id, active_store_id, keep_rollbacks)?;
    resolve_active_generation(layout, lifecycle_lock)
}

fn switch_current_symlink(
    layout: &StoreLayout,
    gen_id: &str,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let temp_link = layout
        .state_root
        .join(format!(".CURRENT.next-{}", Uuid::new_v4().simple()));
    let target = format!("{GENERATIONS_DIR_NAME}/{gen_id}");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &temp_link)?;
    #[cfg(not(unix))]
    return Err("Senlun Service database storage is supported only on Unix platforms".into());
    #[cfg(unix)]
    {
        fs::rename(&temp_link, &layout.current_link)?;
        fsync_dir(&layout.state_root)?;
    }
    Ok(())
}

fn prune_rollback_generations(
    layout: &StoreLayout,
    active_gen_id: &str,
    prev_gen_id: Option<&str>,
    active_store_id: &str,
    keep: usize,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let mut inactive = Vec::new();
    let mut modified_dir = false;
    for entry in fs::read_dir(&layout.generations_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy().into_owned();
        if name_str == active_gen_id {
            continue;
        }
        if prev_gen_id.is_some_and(|prev| prev == name_str) {
            continue;
        }
        let file_type = entry.file_type()?;
        if !file_type.is_dir() {
            tracing::warn!(
                entry = %name_str,
                "preserving unmanaged non-directory entry in generations/"
            );
            continue;
        }
        if is_managed_partial_name(&name_str) {
            if dir_contains_only_managed_files(&entry.path()) {
                let _ = fs::remove_dir_all(entry.path());
                modified_dir = true;
            } else {
                tracing::warn!(
                    entry = %name_str,
                    "preserving partial directory containing unexpected files in generations/"
                );
            }
            continue;
        }
        if !is_valid_gen_id(&name_str) {
            tracing::warn!(
                entry = %name_str,
                "preserving unmanaged directory in generations/"
            );
            continue;
        }
        if !is_managed_generation_dir(&entry.path(), active_store_id) {
            tracing::warn!(
                entry = %name_str,
                "preserving unverified generation directory in generations/"
            );
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        inactive.push((mtime, name_str, entry.path()));
    }

    // Reserve 1 slot for `prev_gen_id` if present.
    let remaining_slots = if prev_gen_id.is_some() {
        keep.saturating_sub(1)
    } else {
        keep
    };
    if inactive.len() > remaining_slots {
        inactive.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let to_remove = inactive.len() - remaining_slots;
        for (_, _, path) in inactive.into_iter().take(to_remove) {
            let _ = fs::remove_dir_all(path);
            modified_dir = true;
        }
    }
    if modified_dir {
        fsync_dir(&layout.generations_dir)?;
    }
    Ok(())
}

fn is_managed_temp_current_link(
    entry: &fs::DirEntry,
    name: &str,
) -> Result<bool, Box<dyn Error + Send + Sync>> {
    let Some(suffix) = name.strip_prefix(".CURRENT.next-") else {
        return Ok(false);
    };
    if !is_valid_gen_id(suffix) {
        return Ok(false);
    }
    if !entry.file_type()?.is_symlink() {
        return Ok(false);
    }
    let target = fs::read_link(entry.path())?;
    let Some(target_str) = target.to_str() else {
        return Ok(false);
    };
    Ok(target_str
        .strip_prefix("generations/")
        .is_some_and(is_valid_gen_id))
}

fn is_managed_init_partial_name(name: &str) -> bool {
    name.strip_prefix(".init-")
        .and_then(|rest| rest.strip_suffix(".partial"))
        .is_some_and(is_valid_gen_id)
}

fn is_managed_partial_name(name: &str) -> bool {
    is_managed_init_partial_name(name)
        || name
            .strip_prefix(".restore-")
            .and_then(|rest| rest.strip_suffix(".partial"))
            .is_some_and(is_valid_gen_id)
}

fn dir_contains_only_managed_files(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let Ok(ft) = entry.file_type() else {
            return false;
        };
        if !ft.is_file() {
            return false;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return false;
        };
        let allowed = matches!(
            name_str,
            CONTROL_FILE_NAME
                | METRICS_FILE_NAME
                | INIT_READY_MARKER
                | "senlun.db-wal"
                | "senlun.db-shm"
                | "senlun.db-journal"
                | "senlun.metrics.db-wal"
                | "senlun.metrics.db-shm"
                | "senlun.metrics.db-journal"
        );
        if !allowed {
            return false;
        }
    }
    true
}

fn is_managed_generation_dir(dir: &Path, expected_store_id: &str) -> bool {
    if !dir_contains_only_managed_files(dir) {
        return false;
    }
    let control_path = dir.join(CONTROL_FILE_NAME);
    let metrics_path = dir.join(METRICS_FILE_NAME);
    if !control_path.is_file() || !metrics_path.is_file() {
        return false;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(control) = Connection::open_with_flags(&control_path, flags) else {
        return false;
    };
    let Ok(metrics) = Connection::open_with_flags(&metrics_path, flags) else {
        return false;
    };
    let _ = control.busy_timeout(Duration::from_secs(2));
    let _ = metrics.busy_timeout(Duration::from_secs(2));
    if verify_db_role(&control, true).is_err() || verify_db_role(&metrics, false).is_err() {
        return false;
    }
    let c_id: Result<String, _> = control.query_row(
        "SELECT store_id FROM storage_identity WHERE id = 1",
        [],
        |r| r.get(0),
    );
    let m_id: Result<String, _> = metrics.query_row(
        "SELECT store_id FROM storage_identity WHERE id = 1",
        [],
        |r| r.get(0),
    );
    matches!((c_id, m_id), (Ok(c), Ok(m)) if c == expected_store_id && m == expected_store_id)
}

/// Verifies that a SQLite connection actually matches the expected database role
/// (control vs. metrics) so swapping `senlun.db` and `senlun.metrics.db` is impossible
/// even though both share `user_version == 1` and `store_id`.
pub(crate) fn verify_db_role(
    db: &Connection,
    is_control: bool,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let table_exists = |name: &str| -> Result<bool, rusqlite::Error> {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |r| r.get(0),
        )
    };
    if is_control {
        for required in ["storage_identity", "nodes", "auth_admin", "audit_events"] {
            if !table_exists(required)? {
                return Err(format!("control database missing required table {required}").into());
            }
        }
        for forbidden in ["node_live_state", "hot_snapshots", "traffic_periods"] {
            if table_exists(forbidden)? {
                return Err(format!("control database contains metrics table {forbidden}").into());
            }
        }
    } else {
        for required in [
            "storage_identity",
            "node_live_state",
            "hot_snapshots",
            "traffic_periods",
        ] {
            if !table_exists(required)? {
                return Err(format!("metrics database missing required table {required}").into());
            }
        }
        for forbidden in ["nodes", "auth_admin", "audit_events"] {
            if table_exists(forbidden)? {
                return Err(format!("metrics database contains control table {forbidden}").into());
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_pair_files(
    control_path: &Path,
    metrics_path: &Path,
    max_database_bytes: u64,
    expected_store_id: Option<&str>,
) -> Result<String, Box<dyn Error + Send + Sync>> {
    ensure_private_regular_file(control_path, "control database")?;
    ensure_private_regular_file(metrics_path, "metrics database")?;

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let control = Connection::open_with_flags(control_path, flags)?;
    let metrics = Connection::open_with_flags(metrics_path, flags)?;
    control.busy_timeout(Duration::from_secs(5))?;
    metrics.busy_timeout(Duration::from_secs(5))?;
    control.execute_batch("PRAGMA foreign_keys = ON; PRAGMA query_only = ON;")?;
    metrics.execute_batch("PRAGMA foreign_keys = ON; PRAGMA query_only = ON;")?;

    let c_ver: i64 = control.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if c_ver != CONTROL_SCHEMA_VERSION {
        return Err(format!(
            "unsupported control database schema version {c_ver}; expected {CONTROL_SCHEMA_VERSION}"
        )
        .into());
    }
    let m_ver: i64 = metrics.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if m_ver != METRICS_SCHEMA_VERSION {
        return Err(format!(
            "unsupported metrics database schema version {m_ver}; expected {METRICS_SCHEMA_VERSION}"
        )
        .into());
    }

    verify_db_role(&control, true)?;
    verify_db_role(&metrics, false)?;

    check_size_within_limit(&control, "control", max_database_bytes)?;
    check_size_within_limit(&metrics, "metrics", max_database_bytes)?;

    let c_id: String = control.query_row(
        "SELECT store_id FROM storage_identity WHERE id = 1",
        [],
        |r| r.get(0),
    )?;
    let m_id: String = metrics.query_row(
        "SELECT store_id FROM storage_identity WHERE id = 1",
        [],
        |r| r.get(0),
    )?;
    if Uuid::parse_str(&c_id).is_err() || c_id != m_id {
        return Err("control and metrics databases do not belong to the same store".into());
    }
    if let Some(expected) = expected_store_id
        && c_id != expected
    {
        return Err("database store_id does not match expected identity".into());
    }

    let control_integrity: String =
        control.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
    if control_integrity != "ok" {
        return Err(format!("control database integrity_check failed: {control_integrity}").into());
    }
    let metrics_integrity: String =
        metrics.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
    if metrics_integrity != "ok" {
        return Err(format!("metrics database integrity_check failed: {metrics_integrity}").into());
    }
    let fk_err = control
        .prepare("PRAGMA foreign_key_check")?
        .query_map([], |_| Ok(()))?
        .next()
        .is_some();
    if fk_err {
        return Err("control database foreign_key_check failed".into());
    }
    Ok(c_id)
}

pub(crate) fn check_size_within_limit(
    db: &Connection,
    label: &str,
    max_bytes: u64,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let page_size = u64::try_from(db.query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0))?)?;
    let pages = u64::try_from(db.query_row("PRAGMA page_count", [], |r| r.get::<_, i64>(0))?)?;
    if page_size == 0 || max_bytes < page_size {
        return Err("SENLUN_MAX_DATABASE_BYTES must contain at least one SQLite page".into());
    }
    if pages.saturating_mul(page_size) > max_bytes {
        return Err(format!(
            "{label} database already exceeds SENLUN_MAX_DATABASE_BYTES ({max_bytes} bytes)"
        )
        .into());
    }
    Ok(())
}

pub(crate) fn is_valid_gen_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn fsync_dir(path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    File::open(path)?.sync_all()?;
    Ok(())
}

fn ensure_lock_file(path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    if fs::symlink_metadata(path).is_ok() {
        ensure_private_regular_file(path, "lock file")?;
        return Ok(());
    }
    create_private_file(path)
}

#[cfg(unix)]
pub(crate) fn create_private_file(path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    drop(options.open(path)?);
    ensure_private_regular_file(path, "private file")
}

#[cfg(not(unix))]
pub(crate) fn create_private_file(_path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    Err("Senlun Service database storage is supported only on Unix platforms".into())
}

#[cfg(unix)]
pub(crate) fn set_private_dir(path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn set_private_dir(_path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    Err("Senlun Service database storage is supported only on Unix platforms".into())
}

#[cfg(unix)]
pub(crate) fn ensure_private_dir(
    path: &Path,
    label: &str,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_dir() {
        return Err(format!("{label} {} must be a real directory", path.display()).into());
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!(
            "{label} {} must have mode 0700 or stricter; fix permissions before starting Senlun",
            path.display()
        )
        .into());
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn ensure_private_dir(
    _path: &Path,
    _label: &str,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    Err("Senlun Service database storage is supported only on Unix platforms".into())
}

#[cfg(unix)]
pub(crate) fn ensure_private_regular_file(
    path: &Path,
    label: &str,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(format!("{label} {} must be a regular file", path.display()).into());
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!(
            "{label} {} must have mode 0600 or stricter; fix permissions before starting Senlun",
            path.display()
        )
        .into());
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn ensure_private_regular_file(
    _path: &Path,
    _label: &str,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    Err("Senlun Service database storage is supported only on Unix platforms".into())
}
