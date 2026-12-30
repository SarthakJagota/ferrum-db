//! Same-directory publication and path-stable exclusion for cooperating writers.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(super) fn resolved_path(path: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("missing persistence file name"))?;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let path = parent.canonicalize()?.join(name);
    // Renames replace a symlink itself. Refuse nonregular destinations so the
    // path opened for replay is the path selected for publication.
    existing_file(&path)?;
    Ok(path)
}

pub(super) fn existing_file(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(io::Error::other("persistence path must be a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// An exclusively locked file. Closing alone is not enough on Unix: a process
/// being started by another thread briefly holds a copy of the descriptor, and
/// the lock lasts until every copy is closed. Unlocking ends it at once.
pub(crate) struct LockedFile(File);

impl Drop for LockedFile {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl Deref for LockedFile {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}

impl DerefMut for LockedFile {
    fn deref_mut(&mut self) -> &mut File {
        &mut self.0
    }
}

impl Write for LockedFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

pub(super) fn lock_file(file: File) -> io::Result<LockedFile> {
    file.try_lock()?;
    Ok(LockedFile(file))
}

fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

pub(super) fn lock_path(path: &Path) -> io::Result<LockedFile> {
    let lock_path = suffixed(path, ".ferrumdb-lock");
    existing_file(&lock_path)?;
    let mut options = private_file();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ: u32 = 1;
        const SHARE_WRITE: u32 = 2;
        // Unlike the data handles, the stable lock should deny delete/rename.
        options.share_mode(SHARE_READ | SHARE_WRITE);
    }
    let lock = lock_file(options.create(true).truncate(false).open(&lock_path)?)?;
    if lock.metadata()?.len() != 0 {
        return Err(io::Error::other(
            "persistence sidecar must be an empty lock file",
        ));
    }
    Ok(lock)
}

// The guard owns only a name created by create_new. Files left by a killed
// process are never selected as history or removed by a later process.
pub(super) struct StagedFile {
    path: PathBuf,
    published: bool,
}

impl StagedFile {
    pub(super) fn create(destination: &Path) -> io::Result<(Self, File)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..1000 {
            let suffix = format!(
                ".ferrumdb-tmp-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Relaxed)
            );
            let path = suffixed(destination, &suffix);
            match private_file().create_new(true).open(&path) {
                Ok(file) => {
                    return Ok((
                        Self {
                            path,
                            published: false,
                        },
                        file,
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no unused temporary file name",
        ))
    }

    pub(super) fn replace_with(
        &mut self,
        destination: &Path,
        rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        rename(&self.path, destination)?;
        self.published = true;
        Ok(())
    }

    pub(super) fn install_new(&self, destination: &Path) -> io::Result<()> {
        // A hard link publishes the completed inode without clobbering a
        // journal that appeared while a snapshot was being prepared.
        fs::hard_link(&self.path, destination)
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(super) fn sync_parent(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path.parent().expect("resolved path has parent"))?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
