//! Owner-only sync storage on Unix. Leave existing parent directories alone.
use std::{fs, io, path::Path};

/// Create a state directory, including any missing ancestors.
pub fn create_state_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)
}

pub(crate) fn prepare(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        create_state_dir(parent)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Only open a new file. Closing a separate fd for a live SQLite database
        // could release process-wide POSIX locks belonging to another connection.
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    secure_files(path)
}

pub(crate) fn secure_files(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        for suffix in ["", "-wal", "-shm"] {
            let mut name = _path.as_os_str().to_owned();
            name.push(suffix);
            let secure = || -> io::Result<()> {
                let meta = fs::symlink_metadata(&name)?;
                if !suffix.is_empty() && meta.nlink() == 0 {
                    // SQLite unlinked this sidecar during stat.
                    return Ok(());
                }
                if !meta.is_file() || meta.nlink() != 1 {
                    return Err(io::Error::other(
                        "expected a regular sync file with a single link",
                    ));
                }
                if meta.mode() & 0o7777 != 0o600 {
                    fs::set_permissions(&name, fs::Permissions::from_mode(0o600))?;
                    if fs::symlink_metadata(&name)?.mode() & 0o7777 != 0o600 {
                        return Err(io::Error::other("could not secure sync file"));
                    }
                }
                Ok(())
            };
            if let Err(e) = secure() {
                // Sidecars can disappear when the last concurrent connection closes.
                if suffix.is_empty() || e.kind() != io::ErrorKind::NotFound {
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}
