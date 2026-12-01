use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

use crate::{Error, Result};

pub(crate) fn directory(path: &Path) -> Result<bool> {
    entry_type(path, |kind| kind.is_dir(), "directory")
}

pub(crate) fn regular_file(path: &Path) -> Result<bool> {
    entry_type(path, |kind| kind.is_file(), "regular file")
}

fn entry_type(
    path: &Path,
    accepts: impl FnOnce(fs::FileType) -> bool,
    expected: &str,
) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if accepts(metadata.file_type()) => Ok(true),
        Ok(_) => Err(Error::invalid(format!(
            "expected {expected}: {}",
            path.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::io(path, error)),
    }
}

pub(crate) fn ensure_directory(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            directory(path)?;
            Ok(())
        }
        Err(error) => Err(Error::io(path, error)),
    }
}

pub(crate) fn read_file(path: &Path, limit: usize) -> Result<Vec<u8>> {
    regular_file(path)?;
    let file = File::open(path).map_err(|error| Error::io(path, error))?;
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| Error::io(path, error))?;
    if bytes.len() > limit {
        return Err(Error::invalid(format!(
            "file exceeds size limit: {}",
            path.display()
        )));
    }
    Ok(bytes)
}

/// Returns false if the destination already exists.
pub(crate) fn publish_file(path: &Path, work: &Path, bytes: &[u8]) -> Result<bool> {
    if regular_file(path)? {
        return Ok(false);
    }
    let mut temporary = tempfile::NamedTempFile::new_in(work).map_err(|e| Error::io(work, e))?;
    temporary
        .write_all(bytes)
        .and_then(|()| temporary.as_file().sync_all())
        .map_err(|e| Error::io(path, e))?;
    match fs::hard_link(temporary.path(), path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(Error::io(path, error)),
    }
}

pub(crate) fn lock(path: &Path, exclusive: bool) -> Result<Option<File>> {
    let exists = regular_file(path)?;
    if !exists && !exclusive {
        return Ok(None);
    }
    let file = OpenOptions::new()
        .read(true)
        .write(exclusive)
        .create(exclusive)
        .truncate(false)
        .open(path)
        .map_err(|error| Error::io(path, error))?;
    if exclusive {
        file.lock()
    } else {
        file.lock_shared()
    }
    .map_err(|error| Error::io(path, error))?;
    Ok(Some(file))
}

#[cfg(unix)]
pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| Error::io(path, error))
}

#[cfg(not(unix))]
pub(crate) fn sync_directory(_path: &Path) -> Result<()> {
    Ok(())
}
