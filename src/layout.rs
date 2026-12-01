use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

use crate::{Error, Result};

const PUBLICATION_TEMP_PREFIX: &str = "publish-";
const PUBLICATION_TEMP_RANDOM_LEN: usize = 6;

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod failpoint {
    use super::*;
    use std::cell::RefCell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Step {
        DirectoryCreated,
        BeforeExclusiveLock,
        ExclusiveLock,
        TempCreated,
        TempPartiallyWritten,
        BeforeFileSync,
        FileSynced,
        BeforeLink,
        Linked,
        TempRemoved,
        BeforeDirectorySync,
        DirectorySynced,
    }

    type Hook = Box<dyn FnMut(Step, &Path) -> Result<()>>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = RefCell::new(None);
    }

    pub(crate) fn set(hook: impl FnMut(Step, &Path) -> Result<()> + 'static) {
        HOOK.with(|slot| assert!(slot.replace(Some(Box::new(hook))).is_none()));
    }

    pub(crate) fn clear() {
        HOOK.with(|slot| slot.replace(None));
    }

    pub(super) fn active() -> bool {
        HOOK.with(|slot| slot.borrow().is_some())
    }

    pub(super) fn hit(step: Step, path: &Path) -> Result<()> {
        HOOK.with(|slot| match slot.borrow_mut().as_mut() {
            Some(hook) => hook(step, path),
            None => Ok(()),
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
use failpoint::{Step, hit};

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
        Ok(()) => {
            #[cfg(all(test, target_os = "linux"))]
            hit(Step::DirectoryCreated, path)?;
            Ok(())
        }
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
    let mut temporary = tempfile::Builder::new()
        .prefix(PUBLICATION_TEMP_PREFIX)
        .rand_bytes(PUBLICATION_TEMP_RANDOM_LEN)
        .tempfile_in(work)
        .map_err(|e| Error::io(work, e))?;
    #[cfg(all(test, target_os = "linux"))]
    let bytes = if failpoint::active() {
        hit(Step::TempCreated, path)?;
        let (prefix, suffix) = bytes.split_at(bytes.len() / 2);
        temporary.write_all(prefix).map_err(|e| Error::io(path, e))?;
        hit(Step::TempPartiallyWritten, path)?;
        suffix
    } else {
        bytes
    };
    temporary.write_all(bytes).map_err(|e| Error::io(path, e))?;
    #[cfg(all(test, target_os = "linux"))]
    hit(Step::BeforeFileSync, path)?;
    temporary.as_file().sync_all().map_err(|e| Error::io(path, e))?;
    #[cfg(all(test, target_os = "linux"))]
    {
        hit(Step::FileSynced, path)?;
        hit(Step::BeforeLink, path)?;
    }
    let linked = match fs::hard_link(temporary.path(), path) {
        Ok(()) => {
            #[cfg(all(test, target_os = "linux"))]
            hit(Step::Linked, path)?;
            true
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(Error::io(path, error)),
    };
    drop(temporary);
    #[cfg(all(test, target_os = "linux"))]
    hit(Step::TempRemoved, path)?;
    Ok(linked)
}

/// Removes staging names left by an interrupted writer while its lock is held.
pub(crate) fn clean_publication_temps(work: &Path) -> Result<()> {
    for entry in fs::read_dir(work).map_err(|e| Error::io(work, e))? {
        let entry = entry.map_err(|e| Error::io(work, e))?;
        let name = entry.file_name();
        let suffix = name.to_str().and_then(|name| name.strip_prefix(PUBLICATION_TEMP_PREFIX));
        if suffix.is_some_and(|suffix| {
            suffix.len() == PUBLICATION_TEMP_RANDOM_LEN
                && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
        }) && entry.file_type().map_err(|e| Error::io(entry.path(), e))?.is_file()
        {
            fs::remove_file(entry.path()).map_err(|e| Error::io(entry.path(), e))?;
        }
    }
    Ok(())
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
        #[cfg(all(test, target_os = "linux"))]
        hit(Step::BeforeExclusiveLock, path)?;
        file.lock().map_err(|error| Error::io(path, error))?;
        #[cfg(all(test, target_os = "linux"))]
        hit(Step::ExclusiveLock, path)?;
    } else {
        file.lock_shared().map_err(|error| Error::io(path, error))?;
    }
    Ok(Some(file))
}

#[cfg(unix)]
pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(all(test, target_os = "linux"))]
    hit(Step::BeforeDirectorySync, path)?;
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| Error::io(path, error))?;
    #[cfg(all(test, target_os = "linux"))]
    hit(Step::DirectorySynced, path)?;
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn sync_directory(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::fs::symlink;

    #[test]
    fn linux_store_rejects_symlinked_generation_and_object() {
        use crate::{Blob, Record, Store};

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let store = Store::new(root.path());
        let blob = Blob("unmodified\r\n".into());
        let id = store.put_blob(&blob).unwrap();
        let path = store.object_path(id);
        let outside_object = outside.path().join("object.kyo");
        fs::rename(&path, &outside_object).unwrap();
        symlink(&outside_object, &path).unwrap();
        assert!(store.read(id).is_err());
        assert!(store.put_blob(&blob).is_err());
        assert_eq!(fs::read(&outside_object).unwrap(), Record::Blob(blob).canonical_bytes().unwrap());

        let generation = path.parent().unwrap().parent().unwrap();
        fs::rename(generation, outside.path().join("v1")).unwrap();
        symlink(outside.path().join("v1"), generation).unwrap();
        assert!(store.verify().is_err());
    }
    #[test]
    fn linux_hard_link_publication_syncs_and_never_replaces_existing_bytes() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work");
        let objects = root.path().join("objects");
        fs::create_dir(&work).unwrap();
        fs::create_dir(&objects).unwrap();
        let object = objects.join("object.kyo");

        assert!(publish_file(&object, &work, b"k1\tb\nfirst\r\n").unwrap());
        sync_directory(&objects).unwrap();
        sync_directory(root.path()).unwrap();
        assert!(!publish_file(&object, &work, b"replacement").unwrap());
        assert_eq!(fs::read(&object).unwrap(), b"k1\tb\nfirst\r\n");
        assert_eq!(fs::metadata(&object).unwrap().nlink(), 1);
        assert!(fs::read_dir(&work).unwrap().next().is_none());
    }

    #[test]
    fn linux_cross_device_hard_link_leaves_the_destination_unpublished() {
        let work = tempfile::tempdir().unwrap();
        let Ok(objects) = tempfile::tempdir_in("/dev/shm") else {
            assert!(std::env::var_os("KYOGO_REQUIRE_CROSS_DEVICE").is_none(), "need writable /dev/shm");
            return;
        };
        if fs::metadata(work.path()).unwrap().dev() == fs::metadata(objects.path()).unwrap().dev() {
            assert!(std::env::var_os("KYOGO_REQUIRE_CROSS_DEVICE").is_none(), "need two mounts");
            return;
        }

        let object = objects.path().join("object.kyo");
        let result = publish_file(&object, work.path(), b"k1\tb\ntext");
        assert!(matches!(result,
            Err(Error::Io { path, source })
                if path == object && source.kind() == io::ErrorKind::CrossesDevices
        ));
        assert!(!object.exists());
        assert!(fs::read_dir(work.path()).unwrap().next().is_none());
    }
}
