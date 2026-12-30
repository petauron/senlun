//! Online dual-database consistent backup (outside-lock verification & SHA-256)
//! and offline atomic generation-switching restore.

use std::{
    error::Error,
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, OpenFlags, TransactionBehavior, backup::Backup};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    connections::Storage,
    lifecycle::{
        CONTROL_FILE_NAME, ExclusiveLifecycleGuard, LOCK_WAIT_TIMEOUT, METRICS_FILE_NAME,
        ServeLockGuard, StoreLayout, check_size_within_limit, create_private_file,
        ensure_private_dir, ensure_private_regular_file, fsync_dir,
        parse_keep_rollback_generations, publish_restored_generation, read_current_gen_id_lossy,
        resolve_active_generation, set_private_dir, validate_pair_files, verify_db_role,
    },
    schema::{CONTROL_SCHEMA_VERSION, METRICS_SCHEMA_VERSION},
    unix_time_ms,
};

pub(crate) const BACKUP_FORMAT_VERSION: u32 = 1;
const BACKUP_STEP_PAGES: i32 = 1024;
const BACKUP_MAX_DURATION: Duration = Duration::from_secs(120);
const BACKUP_NO_PROGRESS_LIMIT: u32 = 64;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BackupManifest {
    pub format_version: u32,
    pub store_id: String,
    pub control: String,
    pub metrics: String,
    pub control_schema: i64,
    pub metrics_schema: i64,
    pub control_sha256: String,
    pub metrics_sha256: String,
    pub control_bytes: u64,
    pub metrics_bytes: u64,
    pub created_at_unix_ms: u64,
}

/// Online backup entrypoint (CLI `open_for_backup` or `Storage::backup`):
/// Never acquires `.senlun.serve.lock` so it runs cleanly while `serve` is live.
pub(crate) fn backup_from_path(
    database_path: &Path,
    max_database_bytes: u64,
) -> Result<PathBuf, Box<dyn Error + Send + Sync>> {
    let t_start = std::time::Instant::now();
    let layout = StoreLayout::from_database_path(database_path)?;
    layout.verify_existing_root_and_locks()?;
    let lock = ExclusiveLifecycleGuard::acquire(&layout, LOCK_WAIT_TIMEOUT)?;
    let lock_wait_ms = t_start.elapsed().as_millis();
    let t_hold = std::time::Instant::now();
    let active = resolve_active_generation(&layout, &lock)?;
    let rw_flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut main_w = Connection::open_with_flags(&active.control_path, rw_flags)?;
    let mut metrics_w = Connection::open_with_flags(&active.metrics_path, rw_flags)?;
    main_w.busy_timeout(Duration::from_secs(10))?;
    metrics_w.busy_timeout(Duration::from_secs(10))?;
    let (target, lock_hold_ms) = run_backup_sequence(
        &layout,
        &active.control_path,
        &active.metrics_path,
        &mut main_w,
        &mut metrics_w,
        max_database_bytes,
        lock,
        t_hold,
    )?;
    tracing::info!(
        lock_wait_ms,
        lock_hold_ms,
        total_ms = t_start.elapsed().as_millis(),
        "online backup completed"
    );
    Ok(target)
}

impl Storage {
    pub(crate) fn backup(&self) -> Result<PathBuf, Box<dyn Error + Send + Sync>> {
        let lock = ExclusiveLifecycleGuard::acquire(self.layout(), LOCK_WAIT_TIMEOUT)?;
        self.verify_generation_current(&lock)?;
        let active = resolve_active_generation(self.layout(), &lock)?;
        let mut main_w = self.main_writer(&lock)?;
        let mut metrics_w = self.metrics_writer(&lock)?;
        let layout = self.layout().clone();
        let max_database_bytes = self.max_database_bytes();
        // Copy under lock, then drop writers + LOCK_EX before verification/hashing.
        let target = backup_target_path(&layout.database_path)?;
        let partial = partial_backup_dir(&target)?;
        fs::create_dir(&partial)?;
        set_private_dir(&partial)?;

        let copy_result = copy_under_write_barrier(
            &active.control_path,
            &active.metrics_path,
            &mut main_w,
            &mut metrics_w,
            max_database_bytes,
            &partial,
        );
        // Release writers and LOCK_EX immediately after raw page copy!
        drop(metrics_w);
        drop(main_w);
        drop(lock);

        let (store_id, control_schema, metrics_schema) = match copy_result {
            Ok(meta) => meta,
            Err(error) => {
                let _ = fs::remove_dir_all(&partial);
                return Err(error);
            }
        };
        finalize_backup_outside_locks(
            &partial,
            &target,
            &store_id,
            control_schema,
            metrics_schema,
            max_database_bytes,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn run_backup_sequence(
    layout: &StoreLayout,
    control_path: &Path,
    metrics_path: &Path,
    main_w: &mut Connection,
    metrics_w: &mut Connection,
    max_database_bytes: u64,
    lock: ExclusiveLifecycleGuard,
    t_hold: std::time::Instant,
) -> Result<(PathBuf, u128), Box<dyn Error + Send + Sync>> {
    let target = backup_target_path(&layout.database_path)?;
    let partial = partial_backup_dir(&target)?;
    fs::create_dir(&partial)?;
    set_private_dir(&partial)?;

    let copy_result = copy_under_write_barrier(
        control_path,
        metrics_path,
        main_w,
        metrics_w,
        max_database_bytes,
        &partial,
    );
    drop(lock);
    let lock_hold_ms = t_hold.elapsed().as_millis();

    let (store_id, control_schema, metrics_schema) = match copy_result {
        Ok(meta) => meta,
        Err(error) => {
            let _ = fs::remove_dir_all(&partial);
            return Err(error);
        }
    };
    let final_path = finalize_backup_outside_locks(
        &partial,
        &target,
        &store_id,
        control_schema,
        metrics_schema,
        max_database_bytes,
    )?;
    Ok((final_path, lock_hold_ms))
}

fn copy_under_write_barrier(
    control_path: &Path,
    metrics_path: &Path,
    main_w: &mut Connection,
    metrics_w: &mut Connection,
    max_database_bytes: u64,
    partial: &Path,
) -> Result<(String, i64, i64), Box<dyn Error + Send + Sync>> {
    let main_tx = main_w.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let metrics_tx = metrics_w.transaction_with_behavior(TransactionBehavior::Immediate)?;

    verify_db_role(&main_tx, true)?;
    verify_db_role(&metrics_tx, false)?;
    check_size_within_limit(&main_tx, "control", max_database_bytes)?;
    check_size_within_limit(&metrics_tx, "metrics", max_database_bytes)?;

    let c_ver: i64 = main_tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let m_ver: i64 = metrics_tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if c_ver != CONTROL_SCHEMA_VERSION || m_ver != METRICS_SCHEMA_VERSION {
        return Err("unsupported schema version during backup".into());
    }
    let c_id: String = main_tx.query_row(
        "SELECT store_id FROM storage_identity WHERE id = 1",
        [],
        |r| r.get(0),
    )?;
    let m_id: String = metrics_tx.query_row(
        "SELECT store_id FROM storage_identity WHERE id = 1",
        [],
        |r| r.get(0),
    )?;
    if c_id != m_id {
        return Err("control and metrics store_id mismatch during backup".into());
    }

    let ro_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let main_src = Connection::open_with_flags(control_path, ro_flags)?;
    let metrics_src = Connection::open_with_flags(metrics_path, ro_flags)?;
    main_src.busy_timeout(Duration::from_secs(10))?;
    metrics_src.busy_timeout(Duration::from_secs(10))?;

    copy_sqlite_online(&main_src, &partial.join(CONTROL_FILE_NAME))?;
    copy_sqlite_online(&metrics_src, &partial.join(METRICS_FILE_NAME))?;

    // Explicitly roll back write reservations immediately after raw copy.
    metrics_tx.rollback()?;
    main_tx.rollback()?;
    Ok((c_id, c_ver, m_ver))
}

/// Copies a live SQLite database using the Online Backup API with 1024-page steps,
/// 0ms artificial sleep, and bounded timeout / no-progress protection.
pub(crate) fn copy_sqlite_online(
    source: &Connection,
    destination_path: &Path,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    create_private_file(destination_path)?;
    let mut destination = Connection::open(destination_path)?;
    destination.busy_timeout(Duration::from_secs(10))?;
    let backup = Backup::new(source, &mut destination)?;
    let deadline = Instant::now() + BACKUP_MAX_DURATION;
    let mut stalled = 0_u32;
    let mut last_remaining = i32::MAX;
    loop {
        match backup.step(BACKUP_STEP_PAGES)? {
            rusqlite::backup::StepResult::Done => break,
            rusqlite::backup::StepResult::More => {
                let remaining = backup.progress().remaining;
                if remaining >= last_remaining {
                    stalled += 1;
                    if stalled > BACKUP_NO_PROGRESS_LIMIT {
                        return Err("SQLite online backup made no progress".into());
                    }
                } else {
                    stalled = 0;
                    last_remaining = remaining;
                }
            }
            rusqlite::backup::StepResult::Busy | rusqlite::backup::StepResult::Locked => {
                stalled += 1;
                if stalled > BACKUP_NO_PROGRESS_LIMIT {
                    return Err("SQLite online backup blocked by busy/locked source".into());
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => return Err("unexpected SQLite backup step result".into()),
        }
        if Instant::now() >= deadline {
            return Err("SQLite online backup timed out".into());
        }
    }
    Ok(())
}

/// Performs all post-copy verification, standalone `journal_mode=DELETE` finalization,
/// `integrity_check`, `foreign_key_check`, SHA-256 hashing, manifest creation, and atomic publish
/// completely OUTSIDE production write locks.
fn finalize_backup_outside_locks(
    partial: &Path,
    target: &Path,
    store_id: &str,
    control_schema: i64,
    metrics_schema: i64,
    max_database_bytes: u64,
) -> Result<PathBuf, Box<dyn Error + Send + Sync>> {
    let result = (|| -> Result<PathBuf, Box<dyn Error + Send + Sync>> {
        let control_dst = partial.join(CONTROL_FILE_NAME);
        let metrics_dst = partial.join(METRICS_FILE_NAME);

        finalize_standalone_copy(&control_dst, true)?;
        finalize_standalone_copy(&metrics_dst, false)?;

        let (control_sha256, control_bytes) = hash_and_size(&control_dst)?;
        let (metrics_sha256, metrics_bytes) = hash_and_size(&metrics_dst)?;
        if control_bytes > max_database_bytes || metrics_bytes > max_database_bytes {
            return Err("backup file exceeds SENLUN_MAX_DATABASE_BYTES".into());
        }

        let manifest = BackupManifest {
            format_version: BACKUP_FORMAT_VERSION,
            store_id: store_id.to_owned(),
            control: CONTROL_FILE_NAME.to_owned(),
            metrics: METRICS_FILE_NAME.to_owned(),
            control_schema,
            metrics_schema,
            control_sha256,
            metrics_sha256,
            control_bytes,
            metrics_bytes,
            created_at_unix_ms: unix_time_ms()
                .map_err(|e| -> Box<dyn Error + Send + Sync> { Box::new(e) })?,
        };
        let manifest_path = partial.join("manifest.json");
        create_private_file(&manifest_path)?;
        {
            let mut f = OpenOptions::new().write(true).open(&manifest_path)?;
            f.write_all(serde_json::to_string_pretty(&manifest)?.as_bytes())?;
            f.sync_all()?;
        }

        File::open(&control_dst)?.sync_all()?;
        File::open(&metrics_dst)?.sync_all()?;
        fsync_dir(partial)?;

        if target.exists() {
            return Err("backup target directory already exists".into());
        }
        fs::rename(partial, target)?;
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fsync_dir(parent)?;
        Ok(target.to_path_buf())
    })();

    if result.is_err() {
        let _ = fs::remove_dir_all(partial);
    }
    result
}

fn finalize_standalone_copy(
    db_path: &Path,
    check_foreign_keys: bool,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    {
        let conn = Connection::open(db_path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let journal: String =
            conn.query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))?;
        if !journal.eq_ignore_ascii_case("delete") {
            return Err("SQLite backup could not switch to standalone DELETE journal mode".into());
        }
        let ic: String = conn.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
        if ic != "ok" {
            return Err(format!("SQLite backup integrity_check failed: {ic}").into());
        }
        if check_foreign_keys {
            conn.execute_batch("PRAGMA foreign_keys = ON;")?;
            let fk_err = conn
                .prepare("PRAGMA foreign_key_check")?
                .query_map([], |_| Ok(()))?
                .next()
                .is_some();
            if fk_err {
                return Err("SQLite backup foreign_key_check failed".into());
            }
        }
    }
    ensure_no_wal_sidecars(db_path)?;
    ensure_private_regular_file(db_path, "database backup")?;
    Ok(())
}

/// Offline atomic restore (`open_for_restore`):
/// 1. Acquires non-blocking `.senlun.serve.lock` (refuses while `serve` is running) + `LOCK_EX`.
/// 2. Validates backup dir permissions, manifest, SHA-256, sizes, integrity, FKs, schema & `store_id`.
/// 3. Copies into a brand-new `generations/.restore-<uuid>.partial/` (zero stale WAL contamination)
///    and atomically publishes `CURRENT` via the 6-step protocol, preserving `prev_gen_id`.
pub(crate) fn restore_from_backup(
    database_path: &Path,
    backup_dir: &Path,
    max_database_bytes: u64,
) -> Result<String, Box<dyn Error + Send + Sync>> {
    let keep_rollbacks = parse_keep_rollback_generations()?;
    let layout = StoreLayout::from_database_path(database_path)?;
    if fs::symlink_metadata(&layout.database_path).is_ok() {
        return Err(format!(
            "refusing to restore managed store while unmanaged file exists at {}",
            layout.database_path.display()
        )
        .into());
    }
    layout.ensure_root_and_locks()?;
    let serve_lock = ServeLockGuard::try_acquire_nonblocking(&layout)?;
    let lifecycle_lock = ExclusiveLifecycleGuard::acquire(&layout, LOCK_WAIT_TIMEOUT)?;

    // 1. Validate backup directory permissions, absence of sidecars, and manifest.
    ensure_private_dir(backup_dir, "backup directory")?;
    let manifest_path = backup_dir.join("manifest.json");
    ensure_private_regular_file(&manifest_path, "backup manifest")?;
    let manifest: BackupManifest = serde_json::from_str(&fs::read_to_string(&manifest_path)?)?;
    if manifest.format_version != BACKUP_FORMAT_VERSION
        || manifest.control != CONTROL_FILE_NAME
        || manifest.metrics != METRICS_FILE_NAME
        || manifest.control_schema != CONTROL_SCHEMA_VERSION
        || manifest.metrics_schema != METRICS_SCHEMA_VERSION
        || Uuid::parse_str(&manifest.store_id).is_err()
        || manifest.control_bytes > max_database_bytes
        || manifest.metrics_bytes > max_database_bytes
    {
        return Err(
            "backup manifest format, schema version, size, or store_id is unsupported".into(),
        );
    }

    let src_control = backup_dir.join(&manifest.control);
    let src_metrics = backup_dir.join(&manifest.metrics);
    ensure_private_regular_file(&src_control, "backup control database")?;
    ensure_private_regular_file(&src_metrics, "backup metrics database")?;
    ensure_no_wal_sidecars(&src_control)?;
    ensure_no_wal_sidecars(&src_metrics)?;

    // Fault-tolerantly read previous active generation ID directly from `CURRENT` symlink
    // so missing or corrupt active generation files never block disaster recovery.
    let prev_gen_id = read_current_gen_id_lossy(&layout);

    // 2. Stage into a brand-new private generation directory (guaranteed zero stale WAL/SHM),
    //    then verify SHA-256, exact byte sizes, SQLite integrity, FKs, roles, and store_id
    //    directly on the staged files so published bytes are cryptographically bound to manifest.
    let new_gen_id = Uuid::new_v4().simple().to_string();
    let partial_dir = layout
        .generations_dir
        .join(format!(".restore-{}.partial", Uuid::new_v4().simple()));
    fs::create_dir(&partial_dir)?;
    set_private_dir(&partial_dir)?;

    let stage_result = (|| -> Result<String, Box<dyn Error + Send + Sync>> {
        let dst_control = partial_dir.join(CONTROL_FILE_NAME);
        let dst_metrics = partial_dir.join(METRICS_FILE_NAME);
        let (control_sha, control_bytes) =
            copy_private_file_and_hash(&src_control, &dst_control, max_database_bytes)?;
        let (metrics_sha, metrics_bytes) =
            copy_private_file_and_hash(&src_metrics, &dst_metrics, max_database_bytes)?;

        if control_bytes != manifest.control_bytes
            || metrics_bytes != manifest.metrics_bytes
            || control_sha != manifest.control_sha256
            || metrics_sha != manifest.metrics_sha256
        {
            return Err("backup SHA-256 checksum or byte size mismatch".into());
        }

        // Verify staged files directly before publishing CURRENT.
        validate_pair_files(
            &dst_control,
            &dst_metrics,
            max_database_bytes,
            Some(&manifest.store_id),
        )?;
        // Re-check final staged hashes after SQLite read-only open to rule out any modification.
        let (re_control_sha, re_control_bytes) = hash_and_size(&dst_control)?;
        let (re_metrics_sha, re_metrics_bytes) = hash_and_size(&dst_metrics)?;
        if re_control_bytes != manifest.control_bytes
            || re_metrics_bytes != manifest.metrics_bytes
            || re_control_sha != manifest.control_sha256
            || re_metrics_sha != manifest.metrics_sha256
        {
            return Err("staged backup SHA-256 checksum changed before publish".into());
        }

        let published = publish_restored_generation(
            &layout,
            &partial_dir,
            &new_gen_id,
            prev_gen_id.as_deref(),
            &manifest.store_id,
            keep_rollbacks,
            &serve_lock,
            &lifecycle_lock,
        )?;
        tracing::warn!(
            generation = %published.gen_id,
            "Database restored from backup. Sessions, enrollment tokens, and node credentials revoked after the backup timestamp may be active again; rotate sensitive credentials as needed."
        );
        Ok(published.gen_id)
    })();

    if stage_result.is_err() {
        let _ = fs::remove_dir_all(&partial_dir);
    }
    stage_result
}

fn copy_private_file_and_hash(
    src: &Path,
    dst: &Path,
    max_bytes: u64,
) -> Result<(String, u64), Box<dyn Error + Send + Sync>> {
    create_private_file(dst)?;
    let mut reader = File::open(src)?;
    let mut writer = OpenOptions::new().write(true).open(dst)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; 64 * 1024].into_boxed_slice();
    let mut total = 0_u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(u64::try_from(n).unwrap_or(0));
        if total > max_bytes {
            return Err("backup file exceeds SENLUN_MAX_DATABASE_BYTES".into());
        }
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n])?;
    }
    writer.sync_all()?;
    ensure_private_regular_file(dst, "restored database file")?;
    let mut hex = String::with_capacity(64);
    for byte in hasher.finalize() {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok((hex, total))
}

fn ensure_no_wal_sidecars(db_path: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(suffix);
        if fs::symlink_metadata(PathBuf::from(os)).is_ok() {
            return Err(format!(
                "unexpected SQLite sidecar ({suffix}) next to {}",
                db_path.display()
            )
            .into());
        }
    }
    Ok(())
}

fn hash_and_size(path: &Path) -> Result<(String, u64), Box<dyn Error + Send + Sync>> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; 64 * 1024].into_boxed_slice();
    let mut total = 0_u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(u64::try_from(n).unwrap_or(0));
    }
    let mut hex = String::with_capacity(64);
    for byte in hasher.finalize() {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok((hex, total))
}

fn backup_target_path(database_path: &Path) -> Result<PathBuf, Box<dyn Error + Send + Sync>> {
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let file_name = database_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("database path must end in a valid UTF-8 file name")?;
    Ok(database_path.with_file_name(format!(
        "{file_name}.backup-{timestamp}-{}",
        Uuid::new_v4().simple()
    )))
}

fn partial_backup_dir(target: &Path) -> Result<PathBuf, Box<dyn Error + Send + Sync>> {
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid backup target name")?;
    Ok(target.with_file_name(format!(".{name}.partial")))
}
