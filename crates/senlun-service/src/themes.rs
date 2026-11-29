//! Installed Komari-style theme bundles. Bundles are trusted administrator code.
use std::{
    fs::{self, File, OpenOptions},
    io::{Cursor, Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    sync::{Mutex, RwLock},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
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
const DELETE_STAGING_PREFIX: &str = ".delete-";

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

#[derive(Serialize)]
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
}

fn valid_short(short: &str) -> bool {
    !short.is_empty()
        && short.len() <= 64
        && short
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && !short.starts_with('.')
}

fn is_builtin_short(short: &str) -> bool {
    short.eq_ignore_ascii_case("emerald")
}

fn is_reserved_short(short: &str) -> bool {
    is_builtin_short(short) || short.eq_ignore_ascii_case("active")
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
    let temporary = parent.join(format!(".write-{}", Uuid::new_v4()));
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

fn verified_theme_dir(root: &Path, short: &str) -> Result<(PathBuf, ThemeManifest), ThemeError> {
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
    if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
        return Err(ThemeError::invalid("invalid theme directory"));
    }
    let canonical_root = root
        .canonicalize()
        .map_err(|_| ThemeError::unavailable("cannot resolve theme root"))?;
    let canonical_target = target
        .canonicalize()
        .map_err(|_| ThemeError::unavailable("cannot resolve theme directory"))?;
    if canonical_target.parent() != Some(canonical_root.as_path())
        || canonical_target
            .file_name()
            .and_then(|name| name.to_str())
            != Some(short)
    {
        return Err(ThemeError::not_found("theme not installed"));
    }
    let manifest_path = target.join("komari-theme.json");
    let manifest_meta = fs::symlink_metadata(&manifest_path)
        .map_err(|_| ThemeError::invalid("theme manifest unavailable"))?;
    if manifest_meta.file_type().is_symlink() || !manifest_meta.file_type().is_file() {
        return Err(ThemeError::invalid("invalid theme manifest"));
    }
    if manifest_meta.len() > MAX_SETTINGS_BYTES as u64 {
        return Err(ThemeError::invalid("theme manifest too large"));
    }
    let bytes = fs::read(&manifest_path)
        .map_err(|_| ThemeError::invalid("theme manifest unavailable"))?;
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(ThemeError::invalid("theme manifest too large"));
    }
    let manifest: ThemeManifest = serde_json::from_slice(&bytes)
        .map_err(|_| ThemeError::invalid("invalid theme manifest"))?;
    if manifest.short != short {
        return Err(ThemeError::invalid(
            "theme manifest does not match directory",
        ));
    }
    Ok((target, manifest))
}

fn cleanup_stale_deletions(root: &Path) {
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
        if !name.starts_with(DELETE_STAGING_PREFIX) {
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
            || canonical_entry
                .file_name()
                .and_then(|value| value.to_str())
                != Some(name)
        {
            continue;
        }
        if let Err(error) = fs::remove_dir_all(&path) {
            tracing::warn!(
                entry = name,
                %error,
                "failed to clean up stale deleted theme directory"
            );
        }
    }
}

impl ThemeStore {
    pub(crate) fn open(database_path: &Path) -> Result<Self, String> {
        let parent = database_path.parent().ok_or("database has no parent")?;
        let root = parent.join("themes");
        private_dir(&root)?;
        cleanup_stale_deletions(&root);
        let active = fs::read_to_string(root.join("active"))
            .unwrap_or_else(|_| "emerald".to_owned())
            .trim()
            .to_owned();
        let active = if active == "emerald" || verified_theme_dir(&root, &active).is_ok() {
            active
        } else {
            "emerald".to_owned()
        };
        Ok(Self {
            root,
            active: RwLock::new(active),
            mutation_lock: Mutex::new(()),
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
    fn installed(&self, short: &str) -> bool {
        verified_theme_dir(&self.root, short).is_ok()
    }

    fn manifest(&self, short: &str) -> Result<ThemeManifest, String> {
        verified_theme_dir(&self.root, short)
            .map(|(_, manifest)| manifest)
            .map_err(|error| match error {
                ThemeError::InvalidInput(message)
                | ThemeError::NotFound(message)
                | ThemeError::Conflict(message)
                | ThemeError::Unavailable(message)
                | ThemeError::CleanupFailed(message) => message,
            })
    }

    pub(crate) fn list(&self) -> ThemeListing {
        let mut themes = vec![ThemeManifest {
            name: Value::String("Emerald".to_owned()),
            short: "emerald".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            description: Value::String("Senlun built-in theme".to_owned()),
            author: Value::String("Petauron".to_owned()),
            preview: String::new(),
            configuration: Value::Null,
        }];
        if let Ok(entries) = fs::read_dir(&self.root) {
            for entry in entries.flatten().take(MAX_SCAN_ENTRIES) {
                if themes.len() >= MAX_THEMES {
                    break;
                }
                let short = entry.file_name().to_string_lossy().to_string();
                if let Ok(manifest) = self.manifest(&short) {
                    themes.push(manifest);
                }
            }
        }
        themes.sort_by(|a, b| a.short.cmp(&b.short));
        ThemeListing {
            active: self.active(),
            themes,
        }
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
        if self.list().themes.len() >= MAX_THEMES {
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
        if self
            .list()
            .themes
            .iter()
            .any(|theme| theme.short.eq_ignore_ascii_case(&manifest.short))
        {
            return Err("theme name already installed".to_owned());
        }

        let stage = self.root.join(format!(".install-{}", Uuid::new_v4()));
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
        atomic_private_file(&self.root.join("active"), short.as_bytes())?;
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
        let short = self.active();
        if is_builtin_short(&short) {
            return Value::Null;
        }
        let Ok(manifest) = self.manifest(&short) else {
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
        if fs::symlink_metadata(&settings_path)
            .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_file())
            && let Ok(bytes) = fs::read(&settings_path)
            && bytes.len() <= MAX_SETTINGS_BYTES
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
        let root = self.root.join(short).join("dist");
        let target = root.join(&relative);
        let canonical_root = root.canonicalize().ok()?;
        let canonical_target = target.canonicalize().ok()?;
        if !canonical_target.starts_with(canonical_root) || !canonical_target.is_file() {
            return None;
        }
        let metadata = canonical_target.metadata().ok()?;
        if metadata.len() > MAX_FILE_BYTES {
            return None;
        }
        fs::read(canonical_target)
            .ok()
            .map(|bytes| (relative.to_string_lossy().into_owned(), bytes))
    }
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/admin/theme/list", get(list_themes))
        .route("/api/admin/theme/set", post(set_theme))
        .route("/api/admin/theme/settings", post(save_theme_settings))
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
    .map_err(|_| ApiError::unavailable("theme listing failed"))?;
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
    let store = state.themes.clone();
    let theme = input.theme.clone();
    let session_lease = crate::session_gate::current();
    let delete_result = tokio::task::spawn_blocking(move || {
        let _session_lease = session_lease;
        store.delete(&theme)
    })
    .await
    .map_err(|_| ApiError::unavailable("theme deletion failed"))?;
    match delete_result {
        Ok(()) => {
            let audit_theme = input.theme.clone();
            if let Err(error) = state
                .database(move |storage| {
                    storage.record_configuration_audit("theme.delete", &audit_theme)
                })
                .await
            {
                tracing::warn!(
                    theme = %input.theme,
                    error = %error.message,
                    "theme deleted but audit recording failed"
                );
                return Err(ApiError::unavailable(
                    "theme was removed, but recording the audit log failed; refresh the list",
                ));
            }
            Ok(Json(
                json!({"status":"success","message":"","data":{"theme":input.theme}}),
            ))
        }
        Err(ThemeError::CleanupFailed(message)) => {
            let audit_theme = input.theme.clone();
            let _ = state
                .database(move |storage| {
                    storage.record_configuration_audit("theme.delete", &audit_theme)
                })
                .await;
            Err(ApiError::unavailable(message))
        }
        Err(error) => Err(error.into_api_error()),
    }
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
    use std::sync::{Arc, Barrier};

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
        assert_eq!(store.list().themes.len(), 2);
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
            let listed = reopened.list();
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
}
