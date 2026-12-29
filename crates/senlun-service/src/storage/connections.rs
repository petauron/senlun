//! Dual-database connection management, bounded read-only pools, and open entrypoints.

use std::{
    error::Error,
    path::{Path, PathBuf},
    sync::{
        Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use rusqlite::{Connection, OpenFlags};

use super::{
    StorageError,
    lifecycle::{
        ActiveGeneration, ExclusiveLifecycleGuard, LOCK_WAIT_TIMEOUT, LifecycleLockError,
        LifecycleLockToken, ServeLockGuard, SharedLifecycleGuard, StoreLayout, current_exists,
        initialize_fresh, read_current_gen_id_lossy, resolve_active_generation,
        validate_pair_files,
    },
    metrics::{
        configure_readonly_connection, configure_runtime_connection, reconcile_orphans_with_locks,
    },
};

/// Executes a multi-statement read inside a single SQLite `BEGIN DEFERRED` read snapshot
/// (`query_only = ON`) and rolls it back cleanly on drop so concurrent WAL writes cannot
/// cause double-counting, missed rows, or histogram count mismatches.
pub(crate) fn with_read_snapshot<T>(
    conn: &Connection,
    operation: impl FnOnce(&Connection) -> Result<T, StorageError>,
) -> Result<T, StorageError> {
    struct ReadTxGuard<'a>(&'a Connection);
    impl Drop for ReadTxGuard<'_> {
        fn drop(&mut self) {
            let _ = self.0.execute_batch("ROLLBACK");
        }
    }
    if conn.is_autocommit() {
        conn.execute_batch("BEGIN DEFERRED")?;
        let _guard = ReadTxGuard(conn);
        operation(conn)
    } else {
        operation(conn)
    }
}

const READER_POOL_CAPACITY: usize = 4;

/// Bounded read-only SQLite connection pool (`query_only = ON`).
pub(crate) struct ReaderPool {
    path: PathBuf,
    state: Mutex<PoolState>,
    available: Condvar,
}

struct PoolState {
    idle: Vec<Connection>,
    checked_out: usize,
    closed: bool,
}

pub(crate) struct ReaderGuard<'a> {
    pool: &'a ReaderPool,
    connection: Option<Connection>,
}

impl std::ops::Deref for ReaderGuard<'_> {
    type Target = Connection;
    fn deref(&self) -> &Self::Target {
        self.connection
            .as_ref()
            .expect("reader guard always owns a connection until drop")
    }
}

impl Drop for ReaderGuard<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.connection.take() {
            let mut state = self
                .pool
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.checked_out = state.checked_out.saturating_sub(1);
            if !state.closed && state.idle.len() < READER_POOL_CAPACITY {
                state.idle.push(conn);
            }
            if state.closed && state.checked_out == 0 {
                self.pool.available.notify_all();
            } else {
                self.pool.available.notify_one();
            }
        }
    }
}

impl ReaderPool {
    pub(crate) fn new(path: PathBuf) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let initial = open_reader(&path)?;
        Ok(Self {
            path,
            state: Mutex::new(PoolState {
                idle: vec![initial],
                checked_out: 0,
                closed: false,
            }),
            available: Condvar::new(),
        })
    }

    pub(crate) fn get(&self) -> Result<ReaderGuard<'_>, StorageError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| StorageError::Database(rusqlite::Error::InvalidQuery))?;
        loop {
            if state.closed {
                return Err(StorageError::Conflict("storage reader pool is closed"));
            }
            if let Some(conn) = state.idle.pop() {
                state.checked_out += 1;
                return Ok(ReaderGuard {
                    pool: self,
                    connection: Some(conn),
                });
            }
            if state.checked_out < READER_POOL_CAPACITY {
                state.checked_out += 1;
                drop(state);
                match open_reader(&self.path) {
                    Ok(conn) => {
                        return Ok(ReaderGuard {
                            pool: self,
                            connection: Some(conn),
                        });
                    }
                    Err(error) => {
                        let mut state = self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.checked_out = state.checked_out.saturating_sub(1);
                        self.available.notify_one();
                        return Err(StorageError::Database(error));
                    }
                }
            }
            state = self
                .available
                .wait(state)
                .map_err(|_| StorageError::Database(rusqlite::Error::InvalidQuery))?;
        }
    }

    /// Closes all idle connections, prevents new checkouts, and waits up to
    /// `LOCK_WAIT_TIMEOUT` for all in-flight `ReaderGuard` handles to be returned
    /// before `wal_checkpoint(TRUNCATE)`.
    pub(crate) fn close_all(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        state.idle.clear();
        self.available.notify_all();
        let deadline = Instant::now() + LOCK_WAIT_TIMEOUT;
        while state.checked_out > 0 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(format!(
                    "timed out waiting for {} active reader connection(s) to close before checkpoint",
                    state.checked_out
                )
                .into());
            }
            let (next_state, _) = self
                .available
                .wait_timeout(state, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state = next_state;
        }
        Ok(())
    }
}

fn open_reader(path: &Path) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    configure_readonly_connection(&conn)?;
    Ok(conn)
}

pub(crate) struct Storage {
    layout: StoreLayout,
    active_gen: ActiveGeneration,
    max_database_bytes: u64,
    audit_watermark_draining: AtomicBool,
    serve_lock: Option<ServeLockGuard>,
    main_writer: Mutex<Connection>,
    metrics_writer: Mutex<Connection>,
    main_readers: ReaderPool,
    metrics_readers: ReaderPool,
}

impl Storage {
    /// Server entrypoint: acquires `.senlun.serve.lock` exclusively for the entire server
    /// lifetime, initializes fresh store if needed, validates both databases, reconciles
    /// orphans under `LOCK_EX`, and opens dedicated writers + read-only pools.
    pub(crate) fn open_for_serve(
        database_path: &Path,
        max_database_bytes: u64,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let layout = StoreLayout::from_database_path(database_path)?;
        layout.ensure_root_and_locks()?;
        let serve_lock = ServeLockGuard::try_acquire_nonblocking(&layout)?;
        let lifecycle = ExclusiveLifecycleGuard::acquire(&layout, LOCK_WAIT_TIMEOUT)?;
        let active_gen = if current_exists(&layout) {
            resolve_active_generation(&layout, &lifecycle)?
        } else {
            initialize_fresh(&layout, max_database_bytes, &serve_lock, &lifecycle)?
        };
        let storage = Self::open_generation(
            layout,
            active_gen,
            max_database_bytes,
            Some(serve_lock),
            &lifecycle,
        )?;
        // Reconcile any interrupted Stage-1 delete orphans before serving HTTP.
        storage.reconcile_orphans_with_guard(&lifecycle)?;
        Ok(storage)
    }

    /// Online CLI admin entrypoint: never holds `.senlun.serve.lock` persistently so it
    /// works concurrently while `serve` is running. When pointed at an empty directory with
    /// no running server, falls back to `initialize_fresh` so standalone admin bootstrapping
    /// continues to work cleanly.
    pub(crate) fn open_for_admin(
        database_path: &Path,
        max_database_bytes: u64,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let layout = StoreLayout::from_database_path(database_path)?;
        layout.ensure_root_and_locks()?;
        if !current_exists(&layout) {
            let serve_lock = ServeLockGuard::try_acquire_nonblocking(&layout)?;
            let lifecycle = ExclusiveLifecycleGuard::acquire(&layout, LOCK_WAIT_TIMEOUT)?;
            let active_gen = if current_exists(&layout) {
                resolve_active_generation(&layout, &lifecycle)?
            } else {
                initialize_fresh(&layout, max_database_bytes, &serve_lock, &lifecycle)?
            };
            drop(serve_lock);
            return Self::open_generation(layout, active_gen, max_database_bytes, None, &lifecycle);
        }
        let lifecycle = SharedLifecycleGuard::acquire(&layout, LOCK_WAIT_TIMEOUT)?;
        let active_gen = resolve_active_generation(&layout, &lifecycle)?;
        Self::open_generation(layout, active_gen, max_database_bytes, None, &lifecycle)
    }

    /// Default helper retained for tests.
    #[cfg(test)]
    pub(crate) fn open(
        database_path: &Path,
        max_database_bytes: u64,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        Self::open_for_admin(database_path, max_database_bytes)
    }

    fn open_generation(
        layout: StoreLayout,
        active_gen: ActiveGeneration,
        max_database_bytes: u64,
        serve_lock: Option<ServeLockGuard>,
        _lifecycle: &dyn LifecycleLockToken,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        validate_pair_files(
            &active_gen.control_path,
            &active_gen.metrics_path,
            max_database_bytes,
            None,
        )?;
        let rw_flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let main_writer = Connection::open_with_flags(&active_gen.control_path, rw_flags)?;
        configure_runtime_connection(&main_writer, false, max_database_bytes)?;
        let metrics_writer = Connection::open_with_flags(&active_gen.metrics_path, rw_flags)?;
        configure_runtime_connection(&metrics_writer, true, max_database_bytes)?;
        let main_readers = ReaderPool::new(active_gen.control_path.clone())?;
        let metrics_readers = ReaderPool::new(active_gen.metrics_path.clone())?;
        Ok(Self {
            layout,
            active_gen,
            max_database_bytes,
            audit_watermark_draining: AtomicBool::new(false),
            serve_lock,
            main_writer: Mutex::new(main_writer),
            metrics_writer: Mutex::new(metrics_writer),
            main_readers,
            metrics_readers,
        })
    }

    pub(crate) fn layout(&self) -> &StoreLayout {
        &self.layout
    }

    pub(crate) fn control_path(&self) -> &Path {
        &self.active_gen.control_path
    }

    pub(crate) fn max_database_bytes(&self) -> u64 {
        self.max_database_bytes
    }

    pub(crate) fn audit_watermark_draining(&self) -> bool {
        self.audit_watermark_draining.load(Ordering::Acquire)
    }

    pub(crate) fn set_audit_watermark_draining(&self, draining: bool) {
        self.audit_watermark_draining
            .store(draining, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn active_generation(&self) -> &ActiveGeneration {
        &self.active_gen
    }

    #[cfg(test)]
    pub(crate) fn active_control_path(&self) -> &Path {
        &self.active_gen.control_path
    }

    #[cfg(test)]
    pub(crate) fn active_metrics_path(&self) -> &Path {
        &self.active_gen.metrics_path
    }

    pub(crate) fn acquire_shared_lock(&self) -> Result<SharedLifecycleGuard, StorageError> {
        let guard = SharedLifecycleGuard::acquire(&self.layout, LOCK_WAIT_TIMEOUT).map_err(
            |err| match err {
                LifecycleLockError::Timeout => {
                    StorageError::Busy("timed out waiting for database lifecycle lock")
                }
                LifecycleLockError::Other(_) => {
                    StorageError::Conflict("database lifecycle lock unavailable")
                }
            },
        )?;
        self.verify_generation_current(&guard)?;
        Ok(guard)
    }

    pub(crate) fn acquire_exclusive_lock(&self) -> Result<ExclusiveLifecycleGuard, StorageError> {
        let guard =
            ExclusiveLifecycleGuard::acquire(&self.layout, LOCK_WAIT_TIMEOUT).map_err(|err| {
                match err {
                    LifecycleLockError::Timeout => {
                        StorageError::Busy("timed out waiting for database lifecycle lock")
                    }
                    LifecycleLockError::Other(_) => {
                        StorageError::Conflict("database lifecycle lock unavailable")
                    }
                }
            })?;
        self.verify_generation_current(&guard)?;
        Ok(guard)
    }

    pub(crate) fn verify_generation_current(
        &self,
        lock: &dyn LifecycleLockToken,
    ) -> Result<(), StorageError> {
        let current = resolve_active_generation(&self.layout, lock)
            .map_err(|_| StorageError::Conflict("active storage generation unavailable"))?;
        if current.gen_id != self.active_gen.gen_id {
            return Err(StorageError::Conflict(
                "storage generation changed; reopen handle",
            ));
        }
        Ok(())
    }

    fn verify_admin_read_generation(&self) -> Result<(), StorageError> {
        if self.serve_lock.is_some() {
            return Ok(());
        }
        let Some(current_id) = read_current_gen_id_lossy(&self.layout) else {
            return Err(StorageError::Conflict(
                "active storage generation unavailable",
            ));
        };
        if current_id != self.active_gen.gen_id {
            return Err(StorageError::Conflict(
                "storage generation changed; reopen handle",
            ));
        }
        Ok(())
    }

    pub(crate) fn main_writer(
        &self,
        _lock: &dyn LifecycleLockToken,
    ) -> Result<MutexGuard<'_, Connection>, StorageError> {
        self.main_writer
            .lock()
            .map_err(|_| StorageError::Database(rusqlite::Error::InvalidQuery))
    }

    pub(crate) fn metrics_writer(
        &self,
        _lock: &dyn LifecycleLockToken,
    ) -> Result<MutexGuard<'_, Connection>, StorageError> {
        self.metrics_writer
            .lock()
            .map_err(|_| StorageError::Database(rusqlite::Error::InvalidQuery))
    }

    /// Test-only direct accessors for white-box schema/trigger fault injection tests.
    #[cfg(test)]
    pub(crate) fn main_writer_raw(&self) -> Result<MutexGuard<'_, Connection>, StorageError> {
        self.main_writer
            .lock()
            .map_err(|_| StorageError::Database(rusqlite::Error::InvalidQuery))
    }

    #[cfg(test)]
    pub(crate) fn metrics_writer_raw(&self) -> Result<MutexGuard<'_, Connection>, StorageError> {
        self.metrics_writer
            .lock()
            .map_err(|_| StorageError::Database(rusqlite::Error::InvalidQuery))
    }

    pub(crate) fn main_reader(&self) -> Result<ReaderGuard<'_>, StorageError> {
        self.verify_admin_read_generation()?;
        self.main_readers.get()
    }

    pub(crate) fn metrics_reader(&self) -> Result<ReaderGuard<'_>, StorageError> {
        self.verify_admin_read_generation()?;
        self.metrics_readers.get()
    }

    pub(crate) fn reconcile_orphans_with_guard(
        &self,
        lock: &ExclusiveLifecycleGuard,
    ) -> Result<usize, StorageError> {
        let main_r = self.main_reader()?;
        let mut metrics_w = self.metrics_writer(lock)?;
        let mut total = 0;
        loop {
            let removed = reconcile_orphans_with_locks(&main_r, &mut metrics_w)?;
            total += removed;
            if removed == 0 {
                break;
            }
        }
        Ok(total)
    }

    /// Graceful shutdown checkpoint: closes all reader pools, acquires global lock order
    /// (`LOCK_EX -> main_writer -> metrics_writer`), executes `wal_checkpoint(TRUNCATE)` on
    /// both files, and verifies `busy == 0` and 0-byte WAL files.
    pub(crate) fn shutdown_checkpoint(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        self.main_readers.close_all()?;
        self.metrics_readers.close_all()?;
        let lock = ExclusiveLifecycleGuard::acquire(&self.layout, LOCK_WAIT_TIMEOUT)?;
        let main_w = self.main_writer(&lock)?;
        let metrics_w = self.metrics_writer(&lock)?;
        checkpoint_truncate(&main_w, &self.active_gen.control_path, "control")?;
        checkpoint_truncate(&metrics_w, &self.active_gen.metrics_path, "metrics")?;
        Ok(())
    }
}

fn checkpoint_truncate(
    conn: &Connection,
    db_path: &Path,
    label: &str,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let (busy, log, checkpointed): (i64, i64, i64) =
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
    if busy != 0 {
        return Err(format!(
            "{label} wal_checkpoint(TRUNCATE) reported busy={busy} (log={log}, checkpointed={checkpointed})"
        )
        .into());
    }
    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_path = PathBuf::from(wal_os);
    if let Ok(meta) = std::fs::metadata(&wal_path)
        && meta.len() != 0
    {
        return Err(format!(
            "{label} WAL file {} is still {} bytes after TRUNCATE checkpoint",
            wal_path.display(),
            meta.len()
        )
        .into());
    }
    Ok(())
}
