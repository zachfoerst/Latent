//! Capture One–style Sessions: a shoot lives in a folder with fixed subfolders and its
//! own catalog (see `docs/decisions/0008-sessions.md`).
//!
//! Layout under a session root:
//!
//! ```text
//! SessionName/
//!   Capture/ Selects/ Output/ Trash/
//!   session.latent
//!   session.previews/
//!   sync/
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use latent_core::error::{Error, Result};

/// Fixed session subfolders (Capture One–style).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionFolder {
    /// Newly imported / captured originals.
    Capture,
    /// Kept after culling.
    Selects,
    /// Export destinations.
    Output,
    /// Soft-deleted (files still on disk).
    Trash,
}

impl SessionFolder {
    /// On-disk directory name.
    pub fn as_str(self) -> &'static str {
        match self {
            SessionFolder::Capture => "Capture",
            SessionFolder::Selects => "Selects",
            SessionFolder::Output => "Output",
            SessionFolder::Trash => "Trash",
        }
    }

    /// Wire / sync name (lowercase).
    pub fn wire_name(self) -> &'static str {
        match self {
            SessionFolder::Capture => "capture",
            SessionFolder::Selects => "selects",
            SessionFolder::Output => "output",
            SessionFolder::Trash => "trash",
        }
    }

    /// Parse a wire or directory name.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "Capture" | "capture" => Some(SessionFolder::Capture),
            "Selects" | "selects" => Some(SessionFolder::Selects),
            "Output" | "output" => Some(SessionFolder::Output),
            "Trash" | "trash" => Some(SessionFolder::Trash),
            _ => None,
        }
    }

    /// All folders in sidebar order.
    pub fn all() -> [SessionFolder; 4] {
        [
            SessionFolder::Capture,
            SessionFolder::Selects,
            SessionFolder::Output,
            SessionFolder::Trash,
        ]
    }
}

/// Catalog file name inside a session directory.
pub const SESSION_CATALOG_NAME: &str = "session.latent";
/// Preview cache directory name inside a session directory.
pub const SESSION_PREVIEWS_NAME: &str = "session.previews";
/// Sync state directory name inside a session directory.
pub const SESSION_SYNC_NAME: &str = "sync";

/// Absolute paths that belong to one session on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionPaths {
    /// Session directory (contains Capture/, session.latent, …).
    pub root: PathBuf,
    /// Display name (last path component).
    pub name: String,
    /// `session.latent`.
    pub catalog: PathBuf,
    /// `session.previews/`.
    pub previews: PathBuf,
    /// `sync/` (holds `sync.sqlite` and shared `.lsp` files).
    pub sync_dir: PathBuf,
}

impl SessionPaths {
    /// Directory for a fixed folder.
    pub fn folder_dir(&self, folder: SessionFolder) -> PathBuf {
        self.root.join(folder.as_str())
    }
}

/// A session discovered under the sessions root (not necessarily open).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    /// Absolute session directory.
    pub path: PathBuf,
    /// Display name.
    pub name: String,
}

/// Default root for Latent Sessions: `…/Application Support/Latent/Sessions`.
pub fn default_sessions_root() -> PathBuf {
    crate::default_data_dir().join("Sessions")
}

/// Build paths for an existing or about-to-exist session directory.
pub fn session_paths(session_dir: &Path) -> Result<SessionPaths> {
    let root = session_dir
        .canonicalize()
        .unwrap_or_else(|_| session_dir.to_path_buf());
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| Error::io(session_dir, "session path has no directory name"))?;
    Ok(SessionPaths {
        catalog: root.join(SESSION_CATALOG_NAME),
        previews: root.join(SESSION_PREVIEWS_NAME),
        sync_dir: root.join(SESSION_SYNC_NAME),
        root,
        name,
    })
}

/// Validate that `name` is safe as a single path component.
pub fn validate_session_name(name: &str) -> Result<()> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidArgument("session name must not be empty".into()));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains('\0') {
        return Err(Error::InvalidArgument(
            "session name must not contain path separators".into(),
        ));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(Error::InvalidArgument("session name is reserved".into()));
    }
    if trimmed.starts_with('.') {
        return Err(Error::InvalidArgument(
            "session name must not start with '.'".into(),
        ));
    }
    Ok(())
}

/// Create a new session directory with the standard layout. Fails if it already exists.
pub fn create_session(sessions_root: &Path, name: &str) -> Result<SessionPaths> {
    validate_session_name(name)?;
    let name = name.trim();
    fs::create_dir_all(sessions_root).map_err(|e| Error::Io {
        path: sessions_root.to_path_buf(),
        detail: e.to_string(),
    })?;
    let root = sessions_root.join(name);
    if root.exists() {
        return Err(Error::io(
            &root,
            "a session (or file) with this name already exists",
        ));
    }
    fs::create_dir(&root).map_err(|e| Error::Io {
        path: root.clone(),
        detail: e.to_string(),
    })?;
    let paths = session_paths(&root)?;
    for folder in SessionFolder::all() {
        fs::create_dir(paths.folder_dir(folder)).map_err(|e| Error::Io {
            path: paths.folder_dir(folder),
            detail: e.to_string(),
        })?;
    }
    fs::create_dir_all(&paths.previews).map_err(|e| Error::Io {
        path: paths.previews.clone(),
        detail: e.to_string(),
    })?;
    fs::create_dir_all(&paths.sync_dir).map_err(|e| Error::Io {
        path: paths.sync_dir.clone(),
        detail: e.to_string(),
    })?;
    Ok(paths)
}

/// Require an existing session layout (four folders + readiness to open the catalog).
pub fn open_session_paths(session_dir: &Path) -> Result<SessionPaths> {
    if !session_dir.is_dir() {
        return Err(Error::io(session_dir, "not a session directory"));
    }
    let paths = session_paths(session_dir)?;
    for folder in SessionFolder::all() {
        let dir = paths.folder_dir(folder);
        if !dir.is_dir() {
            return Err(Error::io(
                &dir,
                format!("session is missing the {} folder", folder.as_str()),
            ));
        }
    }
    Ok(paths)
}

/// List sessions under `sessions_root` (directories that contain `session.latent` or the
/// four standard folders). Missing root → empty list.
pub fn list_sessions(sessions_root: &Path) -> Result<Vec<SessionInfo>> {
    if !sessions_root.exists() {
        return Ok(Vec::new());
    }
    if !sessions_root.is_dir() {
        return Err(Error::io(sessions_root, "sessions root is not a directory"));
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(sessions_root).map_err(|e| Error::Io {
        path: sessions_root.to_path_buf(),
        detail: e.to_string(),
    })? {
        let entry = entry.map_err(|e| Error::Io {
            path: sessions_root.to_path_buf(),
            detail: e.to_string(),
        })?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if open_session_paths(&path).is_ok() || path.join(SESSION_CATALOG_NAME).is_file() {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            out.push(SessionInfo { path, name });
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(out)
}

/// Which session folder contains `file_path`, if it sits under `session_root`.
pub fn folder_of(session_root: &Path, file_path: &Path) -> Option<SessionFolder> {
    let root = session_root.canonicalize().ok()?;
    let file = file_path.canonicalize().unwrap_or_else(|_| file_path.to_path_buf());
    let rel = file.strip_prefix(&root).ok()?;
    let first = rel.components().next()?;
    match first {
        std::path::Component::Normal(name) => SessionFolder::parse(&name.to_string_lossy()),
        _ => None,
    }
}

/// Pick a destination path in `dir` that does not collide with an existing file.
pub fn unique_dest(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name.to_string());
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for i in 1..10_000 {
        let name = format!("{stem}_{i}{ext}");
        let candidate = dir.join(&name);
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}_copy{ext}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp() -> PathBuf {
        // Include thread id so parallel lib tests cannot collide on the same nanosecond.
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tid = std::thread::current().id();
        let dir = std::env::temp_dir().join(format!("latent-session-{n}-{tid:?}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn create_and_list_session() {
        let root = tmp();
        let paths = create_session(&root, "Wedding").unwrap();
        assert!(paths.folder_dir(SessionFolder::Capture).is_dir());
        assert!(paths.folder_dir(SessionFolder::Selects).is_dir());
        assert_eq!(paths.name, "Wedding");

        let listed = list_sessions(&root).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "Wedding");

        assert!(create_session(&root, "Wedding").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_of_detects_capture() {
        let root = tmp();
        let paths = create_session(&root, "S").unwrap();
        let file = paths.folder_dir(SessionFolder::Capture).join("a.dng");
        fs::write(&file, b"x").unwrap();
        assert_eq!(
            folder_of(&paths.root, &file),
            Some(SessionFolder::Capture)
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_bad_names() {
        assert!(validate_session_name("").is_err());
        assert!(validate_session_name("../x").is_err());
        assert!(validate_session_name("a/b").is_err());
    }
}
