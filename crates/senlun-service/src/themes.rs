//! Installed Komari-style theme bundles. Bundles are trusted administrator code.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Cursor, Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;
use uuid::Uuid;
use zip::ZipArchive;

use crate::{ApiError, AppState};

const MAX_ARCHIVE_BYTES: usize = 16 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 32 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 512;
const MAX_THEMES: usize = 32;
const MAX_SCAN_ENTRIES: usize = MAX_THEMES * 4;
const MAX_SETTINGS_BYTES: usize = 16 * 1024;
const MAX_DELETE_BODY_BYTES: usize = 4 * 1024;
const MAX_IN_FLIGHT_DELETES: usize = 4;
const ACTIVE_SELECTOR_FILE: &str = "active";
const INSTALL_STAGING_PREFIX: &str = ".install-";
const DELETE_STAGING_PREFIX: &str = ".delete-";
const WRITE_TEMP_PREFIX: &str = ".write-";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ThemeManifest {
    pub name: Value,
    pub short: String,
    pub version: String,
    #[serde(default)]
    pub description: Value,
    #[serde(default)]
    pub author: Value,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub configuration: Value,
}

#[derive(Debug, Serialize)]
pub(crate) struct ThemeListing {
    pub active: String,
    pub themes: Vec<ThemeManifest>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ThemeError {
    InvalidInput(String),
    NotFound(String),
    Conflict(String),
    Unavailable(String),
    CleanupFailed(String),
}

impl ThemeError {
    fn invalid(message: &'static str) -> Self {
        Self::InvalidInput(message.to_owned())
    }

    fn not_found(message: &'static str) -> Self {
        Self::NotFound(message.to_owned())
    }

    fn conflict(message: &'static str) -> Self {
        Self::Conflict(message.to_owned())
    }

    fn unavailable(message: &'static str) -> Self {
        Self::Unavailable(message.to_owned())
    }

    fn cleanup_failed(message: &'static str) -> Self {
        Self::CleanupFailed(message.to_owned())
    }

    fn into_message(self) -> String {
        match self {
            Self::InvalidInput(message)
            | Self::NotFound(message)
            | Self::Conflict(message)
            | Self::Unavailable(message)
            | Self::CleanupFailed(message) => message,
        }
    }

    fn into_api_error(self) -> ApiError {
        match self {
            Self::InvalidInput(message) => ApiError::bad_request(message),
            Self::NotFound(message) => ApiError::not_found(message),
            Self::Conflict(message) => ApiError::conflict(message),
            Self::Unavailable(message) | Self::CleanupFailed(message) => {
                ApiError::unavailable(message)
            }
        }
    }
}

pub(crate) struct ThemeStore {
    root: PathBuf,
    active: RwLock<String>,
    mutation_lock: Mutex<()>,
    read_permits: Arc<Semaphore>,
    delete_permits: Arc<Semaphore>,
}

fn valid_short(short: &str) -> bool {
    !short.is_empty()
        && short.len() <= 64
        && short
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !short.starts_with('.')
}

pub(crate) fn is_builtin_short(short: &str) -> bool {
    short.eq_ignore_ascii_case("emerald")
}

fn is_reserved_short(short: &str) -> bool {
    is_builtin_short(short) || short == ACTIVE_SELECTOR_FILE
}

fn is_canonical_uuid(value: &str) -> bool {
    value.len() == 36 && Uuid::parse_str(value).is_ok_and(|uuid| uuid.to_string() == value)
}

fn is_install_staging_name(name: &str) -> bool {
    name.strip_prefix(INSTALL_STAGING_PREFIX)
        .is_some_and(is_canonical_uuid)
}

fn is_stale_staging_dir(name: &str) -> bool {
    name.starts_with(DELETE_STAGING_PREFIX) || is_install_staging_name(name)
}

fn safe_file_path(path: &Path) -> bool {
    path.components()
        .all(|component| matches!(component, Component::Normal(_)))
}

fn private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|_| "cannot create theme directory".to_owned())?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|_| "cannot secure theme directory".to_owned())
}

fn sync_dir(path: &Path) -> Result<(), String> {
    File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| "cannot sync theme directory".to_owned())
}

fn atomic_private_file(path: &Path, contents: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("invalid theme path")?;
    let temporary = parent.join(format!("{WRITE_TEMP_PREFIX}{}", Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|_| "cannot create theme settings")?;
        file.write_all(contents)
            .map_err(|_| "cannot write theme settings")?;
        file.sync_all().map_err(|_| "cannot sync theme settings")?;
        fs::rename(&temporary, path).map_err(|_| "cannot publish theme settings")?;
        sync_dir(parent)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn read_bounded_file(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if metadata.len() > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let size = usize::try_from(metadata.len()).map_err(|_| io::ErrorKind::FileTooLarge)?;
    let mut bytes = vec![0; size];
    let mut reader = file.take(limit.saturating_add(1));
    reader.read_exact(&mut bytes)?;
    // Published files are replaced atomically. Reject in-place growth without growing the buffer.
    if reader.read(&mut [0])? != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

fn verified_theme_dir(root: &Path, short: &str) -> Result<(PathBuf, ThemeManifest), ThemeError> {
    let canonical_root = root
        .canonicalize()
        .map_err(|_| ThemeError::unavailable("cannot resolve theme root"))?;
    verified_theme_dir_with_root(root, &canonical_root, short)
}

fn verified_theme_dir_with_root(
    root: &Path,
    canonical_root: &Path,
    short: &str,
) -> Result<(PathBuf, ThemeManifest), ThemeError> {
    if !valid_short(short) {
        return Err(ThemeError::invalid("invalid theme short name"));
    }
    if is_reserved_short(short) {
        return Err(ThemeError::invalid("invalid or reserved theme short name"));
    }
    let target = root.join(short);
    let metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ThemeError::not_found("theme not installed"));
        }
        Err(_) => {
            return Err(ThemeError::unavailable("cannot inspect theme directory"));
        }
    };
    if metadata.file_type().is_symlink() {
        return Err(ThemeError::invalid("invalid theme directory"));
    }
    let canonical_target = target
        .canonicalize()
        .map_err(|_| ThemeError::unavailable("cannot resolve theme directory"))?;
    if canonical_target.parent() != Some(canonical_root)
        || canonical_target.file_name().and_then(|name| name.to_str()) != Some(short)
    {
        return Err(ThemeError::not_found("theme not installed"));
    }
    if !metadata.file_type().is_dir() {
        return Err(ThemeError::invalid("invalid theme directory"));
    }
    let manifest_path = target.join("komari-theme.json");
    let bytes = match read_bounded_file(&manifest_path, MAX_SETTINGS_BYTES as u64) {
        Ok(bytes) => bytes,
        Err(error) => {
            return Err(match error.kind() {
                io::ErrorKind::NotFound => ThemeError::invalid("theme manifest unavailable"),
                io::ErrorKind::InvalidData => ThemeError::invalid("invalid theme manifest"),
                io::ErrorKind::FileTooLarge => ThemeError::invalid("theme manifest too large"),
                _ => ThemeError::unavailable("cannot read theme manifest"),
            });
        }
    };
    let manifest: ThemeManifest = serde_json::from_slice(&bytes)
        .map_err(|_| ThemeError::invalid("invalid theme manifest"))?;
    if manifest.short != short {
        return Err(ThemeError::invalid(
            "theme manifest does not match directory",
        ));
    }
    Ok((target, manifest))
}

fn inspect_listed_theme(
    root: &Path,
    canonical_root: &Path,
    path: &Path,
    name: &str,
) -> Result<Option<ThemeManifest>, ThemeError> {
    let manifest_path = path.join("komari-theme.json");
    match fs::symlink_metadata(&manifest_path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            for marker in ["dist", "settings.json"] {
                match fs::symlink_metadata(path.join(marker)) {
                    Err(marker_error) if marker_error.kind() == std::io::ErrorKind::NotFound => {}
                    _ => {
                        return Err(ThemeError::unavailable(
                            "installed theme manifest is missing or unreadable",
                        ));
                    }
                }
            }
            return Ok(None);
        }
        Err(_) => {
            return Err(ThemeError::unavailable("cannot inspect theme manifest"));
        }
    }
    verified_theme_dir_with_root(root, canonical_root, name)
        .map(|(_, manifest)| Some(manifest))
        .map_err(|error| match error {
            ThemeError::Unavailable(message) => ThemeError::Unavailable(message),
            _ => ThemeError::unavailable("cannot read installed theme manifest"),
        })
}

fn cleanup_stale_staging(root: &Path) {
    let Ok(canonical_root) = root.canonicalize() else {
        return;
    };
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten().take(MAX_SCAN_ENTRIES) {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !is_stale_staging_dir(name) {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
            continue;
        }
        let Ok(canonical_entry) = path.canonicalize() else {
            continue;
        };
        if canonical_entry.parent() != Some(canonical_root.as_path())
            || canonical_entry.file_name().and_then(|value| value.to_str()) != Some(name)
        {
            continue;
        }
        if let Err(error) = fs::remove_dir_all(&path) {
            tracing::warn!(
                entry = name,
                %error,
                "failed to clean up stale theme staging directory"
            );
        }
    }
}

impl ThemeStore {
    pub(crate) fn open(database_path: &Path) -> Result<Self, String> {
        let parent = database_path.parent().ok_or("database has no parent")?;
        let root = parent.join("themes");
        private_dir(&root)?;
        cleanup_stale_staging(&root);
        let active_path = root.join(ACTIVE_SELECTOR_FILE);
        let active = if fs::symlink_metadata(&active_path)
            .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_file())
        {
            fs::read_to_string(&active_path)
                .unwrap_or_else(|_| "emerald".to_owned())
                .trim()
                .to_owned()
        } else {
            "emerald".to_owned()
        };
        let active = if active == "emerald" || verified_theme_dir(&root, &active).is_ok() {
            active
        } else {
            "emerald".to_owned()
        };
        Ok(Self {
            root,
            active: RwLock::new(active),
            mutation_lock: Mutex::new(()),
            read_permits: Arc::new(Semaphore::new(8)),
            delete_permits: Arc::new(Semaphore::new(MAX_IN_FLIGHT_DELETES)),
        })
    }

    pub(crate) fn active(&self) -> String {
        self.active
            .read()
            .map_or_else(|_| "emerald".to_owned(), |value| value.clone())
    }

    fn has_theme_dir(&self, short: &str) -> bool {
        valid_short(short)
            && !is_reserved_short(short)
            && fs::symlink_metadata(self.root.join(short))
                .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
    }

    #[cfg(test)]
    pub(crate) fn installed(&self, short: &str) -> bool {
        verified_theme_dir(&self.root, short).is_ok()
    }

    #[cfg(test)]
    pub(crate) fn lock_mutations_for_test(&self) -> std::sync::MutexGuard<'_, ()> {
        self.mutation_lock.lock().unwrap()
    }

    #[cfg(test)]
    pub(crate) fn mutation_lock_available(&self) -> bool {
        self.mutation_lock.try_lock().is_ok()
    }

    #[cfg(test)]
    pub(crate) fn delete_permits_for_test(&self) -> Arc<Semaphore> {
        Arc::clone(&self.delete_permits)
    }

    #[cfg(test)]
    pub(crate) fn max_in_flight_deletes_for_test() -> usize {
        MAX_IN_FLIGHT_DELETES
    }

    fn manifest(&self, short: &str) -> Result<ThemeManifest, String> {
        verified_theme_dir(&self.root, short)
            .map(|(_, manifest)| manifest)
            .map_err(ThemeError::into_message)
    }

    pub(crate) fn list(&self) -> Result<ThemeListing, ThemeError> {
        let _guard = self
            .mutation_lock
            .try_lock()
            .map_err(|_| ThemeError::unavailable("theme mutation lock unavailable"))?;
        self.list_locked()
    }

    fn list_locked(&self) -> Result<ThemeListing, ThemeError> {
        let active = self
            .active
            .read()
            .map_err(|_| ThemeError::unavailable("theme lock unavailable"))?
            .clone();
        let canonical_root = self
            .root
            .canonicalize()
            .map_err(|_| ThemeError::unavailable("cannot resolve theme root"))?;
        let entries = fs::read_dir(&self.root)
            .map_err(|_| ThemeError::unavailable("cannot read theme directory"))?;
        let mut themes = vec![ThemeManifest {
            name: Value::String("Emerald".to_owned()),
            short: "emerald".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: Value::String("Senlun built-in theme".to_owned()),
            author: Value::String("Petauron".to_owned()),
            preview: String::new(),
            configuration: Value::Null,
        }];
        for (scanned, entry) in entries.enumerate() {
            if scanned >= MAX_SCAN_ENTRIES {
                return Err(ThemeError::unavailable(
                    "theme directory exceeds scan limit",
                ));
            }
            let entry =
                entry.map_err(|_| ThemeError::unavailable("cannot read theme directory"))?;
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if !valid_short(name) || is_reserved_short(name) {
                continue;
            }
            let file_type = entry
                .file_type()
                .map_err(|_| ThemeError::unavailable("cannot inspect theme directory"))?;
            if !file_type.is_dir() {
                continue;
            }
            let manifest = inspect_listed_theme(&self.root, &canonical_root, &entry.path(), name)?;
            if let Some(manifest) = manifest {
                if themes.len() >= MAX_THEMES {
                    return Err(ThemeError::unavailable(
                        "installed theme count exceeds limit",
                    ));
                }
                themes.push(manifest);
            }
        }
        if !themes.iter().any(|theme| theme.short == active) {
            return Err(ThemeError::unavailable("active theme is unavailable"));
        }
        themes.sort_by(|a, b| a.short.cmp(&b.short));
        Ok(ThemeListing { active, themes })
    }

    // Keep validation, staging, publication and cleanup in one auditable transaction.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn install(&self, archive_bytes: &[u8]) -> Result<ThemeManifest, String> {
        let _guard = self
            .mutation_lock
            .lock()
            .map_err(|_| "theme mutation lock unavailable")?;
        // Serialize theme mutations so package count, target, activation and delete checks stay coherent.
        if archive_bytes.is_empty() || archive_bytes.len() > MAX_ARCHIVE_BYTES {
            return Err("theme ZIP must be at most 16 MiB".to_owned());
        }
        let installed = self.list_locked().map_err(ThemeError::into_message)?;
        if installed.themes.len() >= MAX_THEMES {
            return Err("theme limit reached".to_owned());
        }
        let mut archive =
            ZipArchive::new(Cursor::new(archive_bytes)).map_err(|_| "invalid theme ZIP")?;
        if archive.is_empty() || archive.len() > MAX_ENTRIES {
            return Err("invalid theme ZIP entry count".to_owned());
        }
        let manifest_bytes = {
            let entry = archive
                .by_name("komari-theme.json")
                .map_err(|_| "missing root komari-theme.json")?;
            if entry.size() > MAX_SETTINGS_BYTES as u64 {
                return Err("theme manifest too large".to_owned());
            }
            let mut bytes = Vec::new();
            entry
                .take(MAX_SETTINGS_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| "cannot read theme manifest")?;
            bytes
        };
        if manifest_bytes.len() > MAX_SETTINGS_BYTES {
            return Err("theme manifest too large".to_owned());
        }
        let manifest: ThemeManifest =
            serde_json::from_slice(&manifest_bytes).map_err(|_| "invalid theme manifest")?;
        if !valid_short(&manifest.short) || is_reserved_short(&manifest.short) {
            return Err("invalid or reserved theme short name".to_owned());
        }
        if manifest.version.trim().is_empty() || manifest.version.len() > 64 {
            return Err("invalid theme version".to_owned());
        }
        if manifest.preview.len() > 256
            || (!manifest.preview.is_empty() && !safe_file_path(Path::new(&manifest.preview)))
        {
            return Err("invalid theme preview path".to_owned());
        }
        if installed
            .themes
            .iter()
            .any(|theme| theme.short.eq_ignore_ascii_case(&manifest.short))
        {
            return Err("theme name already installed".to_owned());
        }

        let stage = self
            .root
            .join(format!("{INSTALL_STAGING_PREFIX}{}", Uuid::new_v4()));
        private_dir(&stage)?;
        let result = (|| {
            let mut unpacked = 0u64;
            let mut has_index = false;
            let mut seen = std::collections::HashSet::new();
            for index in 0..archive.len() {
                let entry = archive
                    .by_index(index)
                    .map_err(|_| "cannot read ZIP entry")?;
                let name = entry.name().map_err(|_| "invalid ZIP entry name")?;
                let path = Path::new(name.as_ref());
                if !safe_file_path(path) || name.contains('\\') || name.contains('\0') {
                    return Err("unsafe ZIP path".to_owned());
                }
                if !seen.insert(name.to_ascii_lowercase()) {
                    return Err("duplicate ZIP path".to_owned());
                }
                let mode = entry.unix_mode().unwrap_or(0o100_644) & 0o170_000;
                if mode != 0 && mode != 0o100_000 && mode != 0o040_000 {
                    return Err("theme ZIP may not contain links or special files".to_owned());
                }
                if name == "komari-theme.json" {
                    continue;
                }
                let preview = name == manifest.preview
                    && matches!(
                        path.extension().and_then(|ext| ext.to_str()),
                        Some("png" | "jpg" | "jpeg" | "webp")
                    );
                if name != "dist" && !name.starts_with("dist/") && !preview {
                    return Err("theme ZIP must contain only manifest, preview and dist".to_owned());
                }
                if preview && entry.is_dir() {
                    return Err("theme preview must be a file".to_owned());
                }
                let target = stage.join(path);
                if entry.is_dir() {
                    private_dir(&target)?;
                    continue;
                }
                if entry.size() > MAX_FILE_BYTES
                    || unpacked.saturating_add(entry.size()) > MAX_UNPACKED_BYTES
                {
                    return Err("theme ZIP expands beyond limit".to_owned());
                }
                if name == "dist/index.html" {
                    has_index = true;
                }
                let parent = target.parent().ok_or("invalid theme path")?;
                private_dir(parent)?;
                let mut output = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&target)
                    .map_err(|_| "duplicate or invalid theme file")?;
                let written = std::io::copy(&mut entry.take(MAX_FILE_BYTES + 1), &mut output)
                    .map_err(|_| "cannot unpack theme file")?;
                if written > MAX_FILE_BYTES {
                    return Err("theme file exceeds limit".to_owned());
                }
                unpacked = unpacked.saturating_add(written);
                if unpacked > MAX_UNPACKED_BYTES {
                    return Err("theme ZIP expands beyond limit".to_owned());
                }
                output.sync_all().map_err(|_| "cannot sync theme file")?;
            }
            if !has_index {
                return Err("missing dist/index.html".to_owned());
            }
            atomic_private_file(&stage.join("komari-theme.json"), &manifest_bytes)?;
            fs::rename(&stage, self.root.join(&manifest.short))
                .map_err(|_| "cannot publish theme")?;
            sync_dir(&self.root)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&stage);
        }
        result.map(|()| manifest)
    }

    pub(crate) fn activate(&self, short: &str) -> Result<(), String> {
        let _guard = self
            .mutation_lock
            .lock()
            .map_err(|_| "theme mutation lock unavailable")?;
        if short != "emerald" && verified_theme_dir(&self.root, short).is_err() {
            return Err("theme not installed".to_owned());
        }
        atomic_private_file(&self.root.join(ACTIVE_SELECTOR_FILE), short.as_bytes())?;
        short.clone_into(&mut *self.active.write().map_err(|_| "theme lock unavailable")?);
        Ok(())
    }

    pub(crate) fn delete(&self, short: &str) -> Result<(), ThemeError> {
        let _guard = self
            .mutation_lock
            .lock()
            .map_err(|_| ThemeError::unavailable("theme mutation lock unavailable"))?;
        if !valid_short(short) {
            return Err(ThemeError::invalid("invalid theme short name"));
        }
        if is_builtin_short(short) {
            return Err(ThemeError::invalid(
                "built-in emerald theme cannot be deleted",
            ));
        }
        if is_reserved_short(short) {
            return Err(ThemeError::invalid("invalid or reserved theme short name"));
        }
        if self.active().eq_ignore_ascii_case(short) {
            return Err(ThemeError::conflict(
                "cannot delete the active theme; switch to another theme first",
            ));
        }
        let (target, _manifest) = verified_theme_dir(&self.root, short)?;
        let staging = self
            .root
            .join(format!("{DELETE_STAGING_PREFIX}{}", Uuid::new_v4()));
        fs::rename(&target, &staging)
            .map_err(|_| ThemeError::unavailable("cannot remove theme package"))?;
        let sync_after_unpublish = sync_dir(&self.root);
        if let Err(error) = fs::remove_dir_all(&staging) {
            tracing::warn!(
                theme = short,
                %error,
                "theme unpublished but staged directory cleanup failed"
            );
            return Err(ThemeError::cleanup_failed(
                "theme was removed from the installed list, but file cleanup did not finish; refresh the list",
            ));
        }
        if sync_after_unpublish.is_err() || sync_dir(&self.root).is_err() {
            return Err(ThemeError::cleanup_failed(
                "theme was removed, but syncing the theme directory failed; refresh the list",
            ));
        }
        Ok(())
    }

    pub(crate) fn settings(&self) -> Value {
        self.settings_for(&self.active())
    }

    pub(crate) async fn settings_for_async(
        self: &Arc<Self>,
        short: &str,
    ) -> Result<Value, ApiError> {
        if is_builtin_short(short) {
            return Ok(Value::Null);
        }
        tokio::time::timeout(crate::HANDLER_TIMEOUT, async {
            let permit = self
                .read_permits
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| ApiError::unavailable("theme reader unavailable"))?;
            let store = Arc::clone(self);
            let short = short.to_owned();
            let session_lease = crate::session_gate::current();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let _session_lease = session_lease;
                store.settings_for(&short)
            })
            .await
            .map_err(|_| ApiError::unavailable("theme reader failed"))
        })
        .await
        .map_err(|_| ApiError::unavailable("theme read timed out"))?
    }

    pub(crate) fn settings_for(&self, short: &str) -> Value {
        if is_builtin_short(short) {
            return Value::Null;
        }
        let Ok(manifest) = self.manifest(short) else {
            return Value::Null;
        };
        let mut settings = Map::new();
        if manifest
            .configuration
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("managed")
            == "managed"
            && let Some(fields) = manifest.configuration.get("data").and_then(Value::as_array)
        {
            for field in fields.iter().take(64) {
                if let (Some(key), Some(default)) = (
                    field.get("key").and_then(Value::as_str),
                    field.get("default"),
                ) && !key.is_empty()
                    && key.len() <= 64
                {
                    settings.insert(key.to_owned(), default.clone());
                }
            }
        }
        let settings_path = self.root.join(short).join("settings.json");
        if let Ok(bytes) = read_bounded_file(&settings_path, MAX_SETTINGS_BYTES as u64)
            && let Ok(Value::Object(saved)) = serde_json::from_slice::<Value>(&bytes)
        {
            settings.extend(saved);
        }
        Value::Object(settings)
    }

    pub(crate) fn save_settings(&self, short: &str, settings: &Value) -> Result<(), String> {
        let _guard = self
            .mutation_lock
            .lock()
            .map_err(|_| "theme mutation lock unavailable")?;
        if verified_theme_dir(&self.root, short).is_err() || !settings.is_object() {
            return Err("invalid theme settings".to_owned());
        }
        let bytes = serde_json::to_vec(settings).map_err(|_| "invalid theme settings")?;
        if bytes.len() > MAX_SETTINGS_BYTES {
            return Err("theme settings too large".to_owned());
        }
        atomic_private_file(&self.root.join(short).join("settings.json"), &bytes)
    }

    pub(crate) fn read_asset(&self, request_path: &str) -> Option<(String, Vec<u8>)> {
        let short = self.active();
        if is_builtin_short(&short) || !self.has_theme_dir(&short) {
            return None;
        }
        let relative = if request_path.is_empty()
            || request_path == "index.html"
            || request_path
                .rsplit('/')
                .next()
                .is_some_and(|segment| !segment.contains('.'))
        {
            PathBuf::from("index.html")
        } else {
            PathBuf::from(request_path)
        };
        if !safe_file_path(&relative) {
            return None;
        }
        let root = self.root.canonicalize().ok()?;
        let target = root.join(short).join("dist").join(&relative);
        if target.canonicalize().ok()? != target {
            return None;
        }
        read_bounded_file(&target, MAX_FILE_BYTES)
            .ok()
            .map(|bytes| (relative.to_string_lossy().into_owned(), bytes))
    }
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/admin/theme/list", get(list_themes))
        .route(
            "/api/admin/theme/set",
            post(set_theme).layer(DefaultBodyLimit::max(crate::MAX_REQUEST_BYTES)),
        )
        .route(
            "/api/admin/theme/settings",
            post(save_theme_settings).layer(DefaultBodyLimit::max(crate::MAX_REQUEST_BYTES)),
        )
        .route(
            "/api/admin/theme/delete",
            post(delete_theme).layer(DefaultBodyLimit::max(MAX_DELETE_BODY_BYTES)),
        )
        .route(
            "/api/admin/theme/install",
            post(install_theme).layer(DefaultBodyLimit::max(MAX_ARCHIVE_BYTES)),
        )
}

async fn list_themes(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let store = state.themes.clone();
    let session_lease = crate::session_gate::current();
    let listing = tokio::task::spawn_blocking(move || {
        let _session_lease = session_lease;
        store.list()
    })
    .await
    .map_err(|_| ApiError::unavailable("theme listing failed"))?
    .map_err(ThemeError::into_api_error)?;
    Ok(Json(
        json!({"status":"success","message":"","data":listing}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetTheme {
    theme: String,
}

async fn set_theme(
    State(state): State<AppState>,
    Json(input): Json<SetTheme>,
) -> Result<Json<Value>, ApiError> {
    let store = state.themes.clone();
    let theme = input.theme.clone();
    let session_lease = crate::session_gate::current();
    tokio::task::spawn_blocking(move || {
        let _session_lease = session_lease;
        store.activate(&theme)
    })
    .await
    .map_err(|_| ApiError::unavailable("theme activation failed"))?
    .map_err(ApiError::bad_request)?;
    Ok(Json(
        json!({"status":"success","message":"","data":{"theme":input.theme}}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteTheme {
    theme: String,
}

async fn delete_theme(
    State(state): State<AppState>,
    Json(input): Json<DeleteTheme>,
) -> Result<Json<Value>, ApiError> {
    let permit = Arc::clone(&state.themes.delete_permits)
        .try_acquire_owned()
        .map_err(|_| ApiError::unavailable("too many theme deletions in progress; retry later"))?;
    let session_lease = crate::session_gate::current();
    let theme = input.theme;
    let response_theme = theme.clone();
    // Run deletion and its post-unpublish audit inside a bounded, detached task so
    // an HTTP timeout or client disconnect cannot skip auditing an unpublished package,
    // while keeping the session lease active until the audit attempt completes.
    let task = tokio::spawn(crate::session_gate::scope(session_lease, async move {
        let _permit = permit;
        execute_delete_and_audit(&state, &theme).await
    }));
    match task.await {
        Ok(Ok(())) => Ok(Json(
            json!({"status":"success","message":"","data":{"theme":response_theme}}),
        )),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(ApiError::unavailable("theme deletion failed")),
    }
}

async fn execute_delete_and_audit(state: &AppState, theme: &str) -> Result<(), ApiError> {
    let store = state.themes.clone();
    let target_theme = theme.to_owned();
    let session_lease = crate::session_gate::current();
    let delete_result = tokio::task::spawn_blocking(move || {
        let _session_lease = session_lease;
        store.delete(&target_theme)
    })
    .await
    .map_err(|_| ApiError::unavailable("theme deletion failed"))?;
    let cleanup_error = match delete_result {
        Ok(()) => None,
        Err(ThemeError::CleanupFailed(message)) => Some(message),
        Err(error) => return Err(error.into_api_error()),
    };
    let audit_theme = theme.to_owned();
    let audit = state
        .database(move |storage| storage.record_configuration_audit("theme.delete", &audit_theme))
        .await;
    if let Err(error) = &audit {
        tracing::warn!(
            theme,
            error = %error.message,
            "theme unpublished but audit recording failed"
        );
    }
    if let Some(message) = cleanup_error {
        return Err(ApiError::unavailable(message));
    }
    audit.map_err(|_| {
        ApiError::unavailable(
            "theme was removed, but recording the audit log failed; refresh the list",
        )
    })
}

#[derive(Deserialize)]
struct ThemeQuery {
    theme: String,
}

async fn save_theme_settings(
    State(state): State<AppState>,
    Query(query): Query<ThemeQuery>,
    Json(value): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let store = state.themes.clone();
    let theme = query.theme.clone();
    let session_lease = crate::session_gate::current();
    tokio::task::spawn_blocking(move || {
        let _session_lease = session_lease;
        store.save_settings(&theme, &value)
    })
    .await
    .map_err(|_| ApiError::unavailable("theme settings save failed"))?
    .map_err(ApiError::bad_request)?;
    Ok(Json(
        json!({"status":"success","message":"","data":{"theme":query.theme}}),
    ))
}

async fn install_theme(
    State(state): State<AppState>,
    archive: Bytes,
) -> Result<Json<Value>, ApiError> {
    if archive.len() > MAX_ARCHIVE_BYTES {
        return Err(ApiError::bad_request("theme ZIP exceeds 16 MiB"));
    }
    let store = state.themes.clone();
    let session_lease = crate::session_gate::current();
    let manifest = tokio::task::spawn_blocking(move || {
        let _session_lease = session_lease;
        store.install(&archive)
    })
    .await
    .map_err(|_| ApiError::unavailable("theme installation failed"))?
    .map_err(ApiError::bad_request)?;
    Ok(Json(
        json!({"status":"success","message":"","data":manifest}),
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    use super::*;

    #[test]
    fn short_names_and_paths_are_bounded() {
        assert!(valid_short("hello-world_2"));
        assert!(!valid_short("../evil"));
        assert!(!valid_short(""));
        assert!(!safe_file_path(Path::new("../escape")));
        assert!(!safe_file_path(Path::new("/absolute")));
    }

    fn theme_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        use zip::{ZipWriter, write::SimpleFileOptions};
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, contents) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(contents).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn synthetic_theme_archive(short: &str, title: &str) -> Vec<u8> {
        let manifest = json!({
            "name": title,
            "short": short,
            "version": "1.0.0",
            "configuration": {
                "type": "managed",
                "data": [{"key": "title", "default": format!("Default {title}")}]
            }
        })
        .to_string();
        let html = format!("<html>{title}</html>");
        theme_zip(&[
            ("komari-theme.json", manifest.as_bytes()),
            ("dist/index.html", html.as_bytes()),
            ("dist/assets/app.js", b"console.log('ok')"),
        ])
    }

    #[test]
    fn saved_settings_accept_exact_limit_and_fall_back_above_it() {
        let directory = tempfile::tempdir().unwrap();
        let store = ThemeStore::open(&directory.path().join("senlun.db")).unwrap();
        store
            .install(&synthetic_theme_archive("alpha", "Alpha"))
            .unwrap();
        let path = store.root.join("alpha/settings.json");
        let mut bytes = br#"{"title":"Saved"}"#.to_vec();
        bytes.resize(MAX_SETTINGS_BYTES, b' ');
        fs::write(&path, &bytes).unwrap();
        assert_eq!(store.settings_for("alpha")["title"], "Saved");
        bytes.push(b' ');
        fs::write(path, bytes).unwrap();
        assert_eq!(store.settings_for("alpha")["title"], "Default Alpha");
    }

    #[cfg(unix)]
    #[test]
    fn saved_settings_ignore_symlink() {
        let directory = tempfile::tempdir().unwrap();
        let store = ThemeStore::open(&directory.path().join("senlun.db")).unwrap();
        store
            .install(&synthetic_theme_archive("alpha", "Alpha"))
            .unwrap();
        let outside = directory.path().join("outside.json");
        fs::write(&outside, br#"{"title":"Outside"}"#).unwrap();
        std::os::unix::fs::symlink(outside, store.root.join("alpha/settings.json")).unwrap();
        assert_eq!(store.settings_for("alpha")["title"], "Default Alpha");
    }

    #[tokio::test]
    async fn only_custom_settings_wait_for_a_read_permit() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(ThemeStore::open(&directory.path().join("senlun.db")).unwrap());
        store
            .install(&synthetic_theme_archive("alpha", "Alpha"))
            .unwrap();
        let count = u32::try_from(store.read_permits.available_permits()).unwrap();
        let permits = store.read_permits.try_acquire_many(count).unwrap();
        tokio::select! {
            biased;
            result = store.settings_for_async("emerald") => {
                assert_eq!(result.unwrap(), Value::Null);
            },
            () = std::future::ready(()) => panic!("built-in settings should be ready immediately"),
        }
        let custom = store.settings_for_async("alpha");
        tokio::pin!(custom);
        tokio::select! {
            biased;
            result = &mut custom => panic!("unexpected read with permits exhausted: {result:?}"),
            () = std::future::ready(()) => {}
        }
        drop(permits);
        assert_eq!(custom.await.unwrap()["title"], "Default Alpha");
        store.read_permits.close();
        let error = store.settings_for_async("alpha").await.unwrap_err();
        assert_eq!(error.status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn install_activate_settings_and_fallback_survive_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("senlun.db");
        let store = ThemeStore::open(&path).unwrap();
        let archive = theme_zip(&[
            (
                "komari-theme.json",
                br#"{"name":"Test","short":"test","version":"1.0.0","configuration":{"type":"managed","data":[{"key":"title","default":"Hello"}]}}"#,
            ),
            ("dist/index.html", b"<html>Theme</html>"),
            ("dist/assets/app.js", b"console.log('ok')"),
        ]);
        assert_eq!(store.install(&archive).unwrap().short, "test");
        assert_eq!(store.list().unwrap().themes.len(), 2);
        store.activate("test").unwrap();
        assert_eq!(store.active(), "test");
        assert_eq!(store.settings()["title"], "Hello");
        store
            .save_settings("test", &json!({"title":"Changed"}))
            .unwrap();
        assert_eq!(store.settings()["title"], "Changed");
        assert_eq!(store.read_asset("").unwrap().1, b"<html>Theme</html>");
        assert!(store.read_asset("../senlun.db").is_none());
        let restored = ThemeStore::open(&path).unwrap();
        assert_eq!(restored.active(), "test");
        restored.activate("emerald").unwrap();
        assert!(restored.read_asset("").is_none());
        assert_eq!(restored.settings_for("test")["title"], "Changed");
    }

    #[test]
    fn luminaplus_sized_archive_is_within_bounded_entry_limit() {
        use zip::{ZipWriter, write::SimpleFileOptions};
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        writer.start_file("komari-theme.json", options).unwrap();
        writer
            .write_all(
                br#"{"name":"LuminaPlus","short":"LuminaPlus","version":"1.3.5","preview":"preview.png"}"#,
            )
            .unwrap();
        writer.start_file("preview.png", options).unwrap();
        writer.write_all(b"preview").unwrap();
        writer.start_file("dist/index.html", options).unwrap();
        writer.write_all(b"<html>Theme</html>").unwrap();
        for index in 0..319 {
            writer
                .start_file(format!("dist/assets/{index}.svg"), options)
                .unwrap();
            writer.write_all(b"<svg/>").unwrap();
        }
        let archive = writer.finish().unwrap().into_inner();
        let directory = tempfile::tempdir().unwrap();
        let store = ThemeStore::open(&directory.path().join("senlun.db")).unwrap();
        assert_eq!(store.install(&archive).unwrap().short, "LuminaPlus");
    }

    #[test]
    fn bundled_luminaplus_package_installs_and_serves_assets() {
        let archive = include_bytes!("../../../compat/luminaplus/LuminaPlus-v1.3.5-senlun.zip");
        let directory = tempfile::tempdir().unwrap();
        let store = ThemeStore::open(&directory.path().join("senlun.db")).unwrap();
        let manifest = store.install(archive).unwrap();
        assert_eq!(manifest.short, "LuminaPlus");
        store.activate("LuminaPlus").unwrap();
        let (served, html) = store.read_asset("").unwrap();
        assert_eq!(served, "index.html");
        assert!(std::str::from_utf8(&html).unwrap().contains("<html"));
    }

    #[test]
    fn invalid_archive_cannot_escape_theme_directory() {
        let directory = tempfile::tempdir().unwrap();
        let store = ThemeStore::open(&directory.path().join("senlun.db")).unwrap();
        let archive = theme_zip(&[
            (
                "komari-theme.json",
                br#"{"name":"Bad","short":"bad","version":"1"}"#,
            ),
            ("dist/index.html", b"<html></html>"),
            ("../escape", b"bad"),
        ]);
        assert!(store.install(&archive).is_err());
        assert!(!directory.path().join("escape").exists());
        assert!(!store.installed("bad"));
    }

    #[test]
    fn delete_protects_builtin_and_active_removes_settings_and_preserves_siblings() {
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("senlun.db");
        fs::write(&db_path, b"sentinel-db").unwrap();
        let store = ThemeStore::open(&db_path).unwrap();

        for protected in ["emerald", "Emerald", "active"] {
            let err = store.delete(protected).unwrap_err();
            assert!(matches!(err, ThemeError::InvalidInput(_)));
        }
        let missing_err = store.delete("missing").unwrap_err();
        assert!(matches!(missing_err, ThemeError::NotFound(_)));

        let alpha = synthetic_theme_archive("alpha", "Alpha");
        let beta = synthetic_theme_archive("beta", "Beta");
        store.install(&alpha).unwrap();
        store.install(&beta).unwrap();
        let alpha_settings = json!({"title": "Saved Alpha"});
        let beta_settings = json!({"title": "Saved Beta"});
        store.save_settings("alpha", &alpha_settings).unwrap();
        store.save_settings("beta", &beta_settings).unwrap();

        store.activate("alpha").unwrap();
        let active_err = store.delete("alpha").unwrap_err();
        assert!(matches!(active_err, ThemeError::Conflict(_)));
        let active_ci_err = store.delete("ALPHA").unwrap_err();
        assert!(matches!(active_ci_err, ThemeError::Conflict(_)));
        let builtin_err = store.delete("emerald").unwrap_err();
        assert!(matches!(builtin_err, ThemeError::InvalidInput(_)));
        assert!(store.installed("alpha"));
        assert_eq!(store.settings()["title"], "Saved Alpha");

        store.activate("beta").unwrap();
        let beta_active_err = store.delete("beta").unwrap_err();
        assert!(matches!(beta_active_err, ThemeError::Conflict(_)));
        store.delete("alpha").unwrap();
        assert!(!store.installed("alpha"));
        assert!(!directory.path().join("themes").join("alpha").exists());
        assert!(store.activate("alpha").is_err());
        assert!(store.save_settings("alpha", &alpha_settings).is_err());
        let repeat_err = store.delete("alpha").unwrap_err();
        assert!(matches!(repeat_err, ThemeError::NotFound(_)));

        assert_eq!(store.active(), "beta");
        assert!(store.installed("beta"));
        assert_eq!(store.settings()["title"], "Saved Beta");
        assert_eq!(fs::read(&db_path).unwrap(), b"sentinel-db");

        // Reinstalling a previously deleted theme starts cleanly with manifest defaults.
        store.install(&alpha).unwrap();
        store.activate("alpha").unwrap();
        assert_eq!(store.settings()["title"], "Default Alpha");

        let restored = ThemeStore::open(&db_path).unwrap();
        assert_eq!(restored.active(), "alpha");
        let shorts: Vec<String> = restored
            .list()
            .unwrap()
            .themes
            .into_iter()
            .map(|theme| theme.short)
            .collect();
        assert_eq!(shorts, vec!["alpha", "beta", "emerald"]);
    }

    #[test]
    fn delete_rejects_symlinks_traversal_and_non_theme_directories() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let store = ThemeStore::open(&directory.path().join("senlun.db")).unwrap();
        let themes_root = directory.path().join("themes");

        let outside = directory.path().join("outside-target");
        fs::create_dir(&outside).unwrap();
        let outside_manifest = outside.join("komari-theme.json");
        let linked_manifest = br#"{"name":"Linked","short":"linked","version":"1.0.0"}"#;
        fs::write(&outside_manifest, linked_manifest).unwrap();
        fs::write(outside.join("sentinel.txt"), b"keep-outside").unwrap();
        symlink(&outside, themes_root.join("linked")).unwrap();

        let unrelated = themes_root.join("unrelated-dir");
        fs::create_dir(&unrelated).unwrap();
        fs::write(unrelated.join("notes.txt"), b"keep-unrelated").unwrap();

        let mismatched = themes_root.join("mismatched");
        fs::create_dir(&mismatched).unwrap();
        let bad_manifest = mismatched.join("komari-theme.json");
        let other_manifest = br#"{"name":"Other","short":"other","version":"1.0.0"}"#;
        fs::write(&bad_manifest, other_manifest).unwrap();

        let symlink_manifest = themes_root.join("symlink-manifest");
        fs::create_dir(&symlink_manifest).unwrap();
        let link_manifest = symlink_manifest.join("komari-theme.json");
        symlink(&outside_manifest, &link_manifest).unwrap();

        for invalid in [
            "linked",
            "unrelated-dir",
            "mismatched",
            "symlink-manifest",
            "../outside-target",
            "sub/dir",
            ".delete-123",
            ".install-123",
            "",
        ] {
            let err = store.delete(invalid).unwrap_err();
            assert!(
                matches!(err, ThemeError::InvalidInput(_)),
                "expected invalid input for {invalid}"
            );
        }

        let outside_data = fs::read(outside.join("sentinel.txt")).unwrap();
        assert_eq!(outside_data, b"keep-outside");
        assert!(fs::symlink_metadata(themes_root.join("linked")).is_ok());
        let unrelated_data = fs::read(unrelated.join("notes.txt")).unwrap();
        assert_eq!(unrelated_data, b"keep-unrelated");
        assert!(bad_manifest.exists());
        assert!(symlink_manifest.exists());
    }

    #[test]
    fn concurrent_activate_and_delete_preserve_active_invariant() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(ThemeStore::open(&directory.path().join("senlun.db")).unwrap());
        let themes_root = directory.path().join("themes");

        for iteration in 0..8 {
            let short = format!("race-{iteration}");
            let archive = synthetic_theme_archive(&short, "Race");
            store.install(&archive).unwrap();

            let barrier = Arc::new(Barrier::new(2));
            let (activate_res, delete_res) = std::thread::scope(|scope| {
                let s1 = Arc::clone(&store);
                let b1 = Arc::clone(&barrier);
                let name1 = short.clone();
                let t1 = scope.spawn(move || {
                    b1.wait();
                    s1.activate(&name1)
                });

                let s2 = Arc::clone(&store);
                let b2 = Arc::clone(&barrier);
                let name2 = short.clone();
                let t2 = scope.spawn(move || {
                    b2.wait();
                    s2.delete(&name2)
                });

                (t1.join().unwrap(), t2.join().unwrap())
            });

            match (activate_res, delete_res) {
                (Ok(()), Err(ThemeError::Conflict(_))) => {
                    assert_eq!(store.active(), short);
                    assert!(store.installed(&short));
                    let active_file = fs::read_to_string(themes_root.join("active")).unwrap();
                    assert_eq!(active_file, short);
                    store.activate("emerald").unwrap();
                    store.delete(&short).unwrap();
                }
                (Err(_), Ok(())) => {
                    assert_eq!(store.active(), "emerald");
                    assert!(!store.installed(&short));
                }
                other => panic!("unexpected concurrent activate/delete outcome: {other:?}"),
            }
        }
    }

    #[test]
    fn concurrent_delete_and_settings_save_preserve_invariants() {
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(ThemeStore::open(&directory.path().join("senlun.db")).unwrap());
        let themes_root = directory.path().join("themes");

        let double_archive = synthetic_theme_archive("double-del", "Double");
        store.install(&double_archive).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let (first, second) = std::thread::scope(|scope| {
            let s1 = Arc::clone(&store);
            let b1 = Arc::clone(&barrier);
            let t1 = scope.spawn(move || {
                b1.wait();
                s1.delete("double-del")
            });
            let s2 = Arc::clone(&store);
            let b2 = Arc::clone(&barrier);
            let t2 = scope.spawn(move || {
                b2.wait();
                s2.delete("double-del")
            });
            (t1.join().unwrap(), t2.join().unwrap())
        });
        let one_ok = matches!(
            (&first, &second),
            (Ok(()), Err(ThemeError::NotFound(_))) | (Err(ThemeError::NotFound(_)), Ok(()))
        );
        assert!(one_ok, "exactly one concurrent delete must succeed");

        let settings_archive = synthetic_theme_archive("settings-race", "SettingsRace");
        store.install(&settings_archive).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let (_save_res, del_res) = std::thread::scope(|scope| {
            let s1 = Arc::clone(&store);
            let b1 = Arc::clone(&barrier);
            let t1 = scope.spawn(move || {
                b1.wait();
                s1.save_settings("settings-race", &json!({"title": "Updated"}))
            });
            let s2 = Arc::clone(&store);
            let b2 = Arc::clone(&barrier);
            let t2 = scope.spawn(move || {
                b2.wait();
                s2.delete("settings-race")
            });
            (t1.join().unwrap(), t2.join().unwrap())
        });
        assert!(del_res.is_ok());
        assert!(!store.installed("settings-race"));
        assert!(!themes_root.join("settings-race").exists());
    }

    #[test]
    fn delete_recovers_from_interrupted_cleanup_and_preserves_theme_on_rename_error() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("senlun.db");
        let store = ThemeStore::open(&db_path).unwrap();
        let themes_root = directory.path().join("themes");

        let keep_archive = synthetic_theme_archive("keep-theme", "Keep");
        store.install(&keep_archive).unwrap();

        // Startup cleans leftover .delete-* staging directories without touching installed themes or symlinks.
        let stale = themes_root.join(".delete-stale-recovery");
        fs::create_dir_all(stale.join("dist")).unwrap();
        fs::write(stale.join("dist/index.html"), b"stale").unwrap();
        let outside = directory.path().join("outside-keep");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"ok").unwrap();
        let stale_link = themes_root.join(".delete-symlink");
        symlink(&outside, &stale_link).unwrap();

        let reopened = ThemeStore::open(&db_path).unwrap();
        assert!(!stale.exists());
        assert!(reopened.installed("keep-theme"));
        assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"ok");
        assert!(fs::symlink_metadata(&stale_link).is_ok());

        let ro = fs::Permissions::from_mode(0o500);
        let rw = fs::Permissions::from_mode(0o700);
        let probe_dir = directory.path().join("perm-probe");
        fs::create_dir(&probe_dir).unwrap();
        fs::set_permissions(&probe_dir, ro.clone()).unwrap();
        let enforces_permissions = fs::write(probe_dir.join("probe"), b"1").is_err();
        fs::set_permissions(&probe_dir, rw.clone()).unwrap();

        if enforces_permissions {
            // Pre-rename failure leaves the installed theme and its settings untouched.
            let kept = json!({"title": "Kept"});
            reopened.save_settings("keep-theme", &kept).unwrap();
            fs::set_permissions(&themes_root, ro.clone()).unwrap();
            let rename_err = reopened.delete("keep-theme").unwrap_err();
            fs::set_permissions(&themes_root, rw.clone()).unwrap();
            assert!(matches!(rename_err, ThemeError::Unavailable(_)));
            assert!(reopened.installed("keep-theme"));
            assert!(themes_root.join("keep-theme/settings.json").exists());

            // Post-rename cleanup failure keeps the theme unpublished and recovers on next open.
            let locked_sub = themes_root.join("keep-theme/dist/locked");
            fs::create_dir_all(&locked_sub).unwrap();
            fs::write(locked_sub.join("asset.js"), b"locked").unwrap();
            fs::set_permissions(&locked_sub, ro).unwrap();

            let cleanup_err = reopened.delete("keep-theme").unwrap_err();
            assert!(matches!(cleanup_err, ThemeError::CleanupFailed(_)));
            assert!(!reopened.installed("keep-theme"));
            let listed = reopened.list().unwrap();
            assert!(listed.themes.iter().all(|t| t.short != "keep-theme"));

            let leftover = fs::read_dir(&themes_root)
                .unwrap()
                .flatten()
                .map(|entry| entry.path())
                .find(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(DELETE_STAGING_PREFIX))
                        && fs::symlink_metadata(path)
                            .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_dir())
                })
                .expect("expected leftover staged delete directory");
            let locked_in_leftover = leftover.join("dist/locked");
            fs::set_permissions(&locked_in_leftover, rw).unwrap();

            let recovered = ThemeStore::open(&db_path).unwrap();
            assert!(!leftover.exists());
            assert!(!recovered.installed("keep-theme"));
        }
    }

    fn write_installed_theme(themes_root: &Path, short: &str, title: &str) {
        let dir = themes_root.join(short);
        fs::create_dir_all(dir.join("dist")).unwrap();
        let manifest = json!({
            "name": title,
            "short": short,
            "version": "1.0.0",
            "configuration": {
                "type": "managed",
                "data": [{"key": "title", "default": format!("Default {title}")}]
            }
        });
        fs::write(dir.join("komari-theme.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("dist/index.html"), format!("<html>{title}</html>")).unwrap();
    }

    #[test]
    fn list_fails_closed_on_unreadable_corrupt_or_truncated_directory() {
        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("senlun.db");
        let store = ThemeStore::open(&db_path).unwrap();
        let themes_root = directory.path().join("themes");

        let alpha = synthetic_theme_archive("alpha", "Alpha");
        store.install(&alpha).unwrap();
        store.activate("alpha").unwrap();

        // Legitimate internal non-package entries and non-theme entries are skipped.
        let temp_write = themes_root.join(format!("{WRITE_TEMP_PREFIX}{}", Uuid::new_v4()));
        fs::write(&temp_write, b"tmp").unwrap();
        let temp_install = themes_root.join(format!("{INSTALL_STAGING_PREFIX}{}", Uuid::new_v4()));
        fs::create_dir(&temp_install).unwrap();
        let temp_delete = themes_root.join(format!("{DELETE_STAGING_PREFIX}{}", Uuid::new_v4()));
        fs::create_dir(&temp_delete).unwrap();
        fs::create_dir_all(themes_root.join(".install-notes")).unwrap();
        fs::write(themes_root.join(".install-notes/readme.txt"), b"keep").unwrap();
        fs::create_dir_all(themes_root.join("unrelated-dir")).unwrap();
        fs::write(themes_root.join("unrelated-dir/notes.txt"), b"keep").unwrap();

        let listing = store.list().unwrap();
        let shorts: Vec<&str> = listing.themes.iter().map(|t| t.short.as_str()).collect();
        assert_eq!(listing.active, "alpha");
        assert_eq!(shorts, vec!["alpha", "emerald"]);

        // Corrupted manifest in a real theme directory must not treat the theme as missing.
        write_installed_theme(&themes_root, "corrupt", "Corrupt");
        fs::write(themes_root.join("corrupt/komari-theme.json"), b"{bad").unwrap();
        assert!(matches!(store.list(), Err(ThemeError::Unavailable(_))));
        fs::remove_dir_all(themes_root.join("corrupt")).unwrap();

        // Real theme missing manifest while dist remains must fail closed.
        write_installed_theme(&themes_root, "damaged", "Damaged");
        fs::remove_file(themes_root.join("damaged/komari-theme.json")).unwrap();
        assert!(matches!(store.list(), Err(ThemeError::Unavailable(_))));
        fs::remove_dir_all(themes_root.join("damaged")).unwrap();

        // Scan truncation must fail closed instead of returning partial results.
        for index in 0..=MAX_SCAN_ENTRIES {
            fs::write(themes_root.join(format!(".filler-{index}")), b"x").unwrap();
        }
        assert!(matches!(store.list(), Err(ThemeError::Unavailable(_))));
        for index in 0..=MAX_SCAN_ENTRIES {
            fs::remove_file(themes_root.join(format!(".filler-{index}"))).unwrap();
        }
        assert!(store.list().is_ok());

        let no_access = fs::Permissions::from_mode(0o000);
        let rw_dir = fs::Permissions::from_mode(0o700);
        let rw_file = fs::Permissions::from_mode(0o600);
        let probe_dir = directory.path().join("list-perm-probe");
        fs::create_dir(&probe_dir).unwrap();
        fs::set_permissions(&probe_dir, no_access.clone()).unwrap();
        let enforces_permissions = fs::read_dir(&probe_dir).is_err();
        fs::set_permissions(&probe_dir, rw_dir.clone()).unwrap();

        if enforces_permissions {
            let alpha_manifest = themes_root.join("alpha/komari-theme.json");
            fs::set_permissions(&alpha_manifest, no_access.clone()).unwrap();
            let manifest_err = store.list();
            fs::set_permissions(&alpha_manifest, rw_file).unwrap();
            assert!(matches!(manifest_err, Err(ThemeError::Unavailable(_))));

            let alpha_dir = themes_root.join("alpha");
            fs::set_permissions(&alpha_dir, no_access.clone()).unwrap();
            let dir_err = store.list();
            fs::set_permissions(&alpha_dir, rw_dir.clone()).unwrap();
            assert!(matches!(dir_err, Err(ThemeError::Unavailable(_))));

            fs::set_permissions(&themes_root, no_access).unwrap();
            let root_err = store.list();
            fs::set_permissions(&themes_root, rw_dir).unwrap();
            assert!(matches!(root_err, Err(ThemeError::Unavailable(_))));
        }
    }

    #[test]
    fn list_fails_closed_when_installed_themes_exceed_limit() {
        let directory = tempfile::tempdir().unwrap();
        let store = ThemeStore::open(&directory.path().join("senlun.db")).unwrap();
        let themes_root = directory.path().join("themes");

        for index in 0..MAX_THEMES {
            let short = format!("theme-{index:02}");
            write_installed_theme(&themes_root, &short, &short);
        }
        assert!(matches!(store.list(), Err(ThemeError::Unavailable(_))));

        fs::remove_dir_all(themes_root.join(format!("theme-{:02}", MAX_THEMES - 1))).unwrap();
        let listing = store.list().unwrap();
        assert_eq!(listing.themes.len(), MAX_THEMES);
    }

    #[test]
    fn list_returns_unavailable_while_a_mutation_is_serialized() {
        let directory = tempfile::tempdir().unwrap();
        let store = ThemeStore::open(&directory.path().join("senlun.db")).unwrap();
        let guard = store.mutation_lock.lock().unwrap();
        assert!(matches!(store.list(), Err(ThemeError::Unavailable(_))));
        drop(guard);
        assert_eq!(store.list().unwrap().active, "emerald");
    }

    #[test]
    fn active_case_variant_preserves_legacy_config_while_protecting_active_and_emerald() {
        assert!(is_reserved_short("active"));
        assert!(is_reserved_short("emerald"));
        assert!(is_reserved_short("Emerald"));
        assert!(is_reserved_short("EMERALD"));
        assert!(!is_reserved_short("Active"));
        assert!(!is_reserved_short("ACTIVE"));

        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("senlun.db");
        let store = ThemeStore::open(&db_path).unwrap();
        let themes_root = directory.path().join("themes");

        for reserved in ["active", "emerald", "Emerald"] {
            let archive = synthetic_theme_archive(reserved, reserved);
            assert!(store.install(&archive).is_err(), "{reserved}");
            assert!(
                matches!(store.delete(reserved), Err(ThemeError::InvalidInput(_))),
                "{reserved}"
            );
        }

        let probe_lower = directory.path().join("case-probe");
        let probe_upper = directory.path().join("Case-Probe");
        fs::write(&probe_lower, b"1").unwrap();
        let case_sensitive_fs = !probe_upper.exists();

        if case_sensitive_fs {
            write_installed_theme(&themes_root, "Active", "Active");
            fs::write(
                themes_root.join("Active/settings.json"),
                br#"{"title":"Legacy Active"}"#,
            )
            .unwrap();
            fs::write(themes_root.join(ACTIVE_SELECTOR_FILE), b"Active").unwrap();

            let reopened = ThemeStore::open(&db_path).unwrap();
            assert_eq!(reopened.active(), "Active");
            assert_eq!(reopened.settings()["title"], "Legacy Active");
            assert_eq!(reopened.read_asset("").unwrap().1, b"<html>Active</html>");
            let shorts: Vec<String> = reopened
                .list()
                .unwrap()
                .themes
                .into_iter()
                .map(|theme| theme.short)
                .collect();
            assert_eq!(shorts, vec!["Active", "emerald"]);

            assert!(matches!(
                reopened.delete("Active"),
                Err(ThemeError::Conflict(_))
            ));
            assert!(matches!(
                reopened.delete("active"),
                Err(ThemeError::InvalidInput(_))
            ));

            reopened.activate("emerald").unwrap();
            reopened.delete("Active").unwrap();
            assert_eq!(
                fs::read_to_string(themes_root.join(ACTIVE_SELECTOR_FILE)).unwrap(),
                "emerald"
            );
            assert!(matches!(
                reopened.delete("active"),
                Err(ThemeError::InvalidInput(_))
            ));

            let active_archive = synthetic_theme_archive("Active", "Active");
            assert_eq!(reopened.install(&active_archive).unwrap().short, "Active");
            reopened.activate("Active").unwrap();
            assert_eq!(reopened.active(), "Active");
        } else {
            store.activate("emerald").unwrap();
            assert!(matches!(
                store.delete("Active"),
                Err(ThemeError::NotFound(_))
            ));
            let active_archive = synthetic_theme_archive("Active", "Active");
            assert!(store.install(&active_archive).is_err());
            assert_eq!(
                fs::read_to_string(themes_root.join(ACTIVE_SELECTOR_FILE)).unwrap(),
                "emerald"
            );
        }
    }

    #[test]
    fn startup_cleanup_removes_only_exact_install_staging_directories() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let db_path = directory.path().join("senlun.db");
        let store = ThemeStore::open(&db_path).unwrap();
        let themes_root = directory.path().join("themes");

        let keep_archive = synthetic_theme_archive("keep-theme", "Keep");
        store.install(&keep_archive).unwrap();

        let valid_stage = themes_root.join(format!("{INSTALL_STAGING_PREFIX}{}", Uuid::new_v4()));
        fs::create_dir_all(valid_stage.join("dist")).unwrap();
        fs::write(valid_stage.join("dist/index.html"), b"stale-install").unwrap();

        let notes_dir = themes_root.join(".install-notes");
        fs::create_dir_all(&notes_dir).unwrap();
        fs::write(notes_dir.join("note.txt"), b"keep-note").unwrap();

        let upper_uuid = Uuid::new_v4().to_string().to_ascii_uppercase();
        let upper_stage = themes_root.join(format!("{INSTALL_STAGING_PREFIX}{upper_uuid}"));
        fs::create_dir_all(&upper_stage).unwrap();
        fs::write(upper_stage.join("keep.txt"), b"keep-upper").unwrap();

        let stage_file = themes_root.join(format!("{INSTALL_STAGING_PREFIX}{}", Uuid::new_v4()));
        fs::write(&stage_file, b"keep-file").unwrap();

        let outside = directory.path().join("outside-install-target");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("sentinel.txt"), b"keep-outside").unwrap();
        let stage_link = themes_root.join(format!("{INSTALL_STAGING_PREFIX}{}", Uuid::new_v4()));
        symlink(&outside, &stage_link).unwrap();

        let reopened = ThemeStore::open(&db_path).unwrap();
        assert!(!valid_stage.exists());
        assert!(reopened.installed("keep-theme"));
        assert_eq!(fs::read(notes_dir.join("note.txt")).unwrap(), b"keep-note");
        assert_eq!(
            fs::read(upper_stage.join("keep.txt")).unwrap(),
            b"keep-upper"
        );
        assert_eq!(fs::read(&stage_file).unwrap(), b"keep-file");
        assert!(fs::symlink_metadata(&stage_link).is_ok());
        assert_eq!(
            fs::read(outside.join("sentinel.txt")).unwrap(),
            b"keep-outside"
        );
        let shorts: Vec<String> = reopened
            .list()
            .unwrap()
            .themes
            .into_iter()
            .map(|theme| theme.short)
            .collect();
        assert_eq!(shorts, vec!["emerald", "keep-theme"]);
    }
}
