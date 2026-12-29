use super::invalid;
use crate::platform::fs::{mkdir_at, open_at};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Keep this guard alive while previewing or copying its paths.
#[derive(Debug)]
pub(crate) struct Extraction {
    pub(crate) paths: Vec<PathBuf>,
    root: PathBuf,
    directory: File,
}

fn component(name: &OsStr) -> io::Result<CString> {
    if name.is_empty() || name == "." || name == ".." || name.as_bytes().contains(&b'/') {
        return Err(invalid(crate::tr::archive::INVALID_MEMBER_PATH.get()));
    }
    CString::new(name.as_bytes()).map_err(|_| invalid(crate::tr::common::NULL_IN_FILENAME.get()))
}

const DIRECTORY: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

impl Extraction {
    pub(crate) fn new() -> io::Result<Self> {
        Self::new_in(&std::env::temp_dir())
    }

    pub(super) fn new_in(parent: &Path) -> io::Result<Self> {
        let parent = fs::canonicalize(parent)?;
        let template = parent.join(".rove-archive-XXXXXXXX");
        let mut bytes = CString::new(template.as_os_str().as_bytes())
            .map_err(|_| invalid(crate::tr::archive::INVALID_TEMPORARY_FOLDER.get()))?
            .into_bytes_with_nul();
        // SAFETY: mkdtemp fills the trailing Xs of a writable C string and
        // creates the directory atomically with permission mode 0700.
        if unsafe { libc::mkdtemp(bytes.as_mut_ptr().cast()) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        bytes.pop();
        let root = PathBuf::from(OsString::from_vec(bytes));
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(DIRECTORY)
            .open(&root)?;
        Ok(Self {
            paths: Vec::new(),
            root,
            directory,
        })
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    // Traverse through directory descriptors, never through an attacker-
    // supplied absolute path or a symlink introduced after indexing.
    fn parent(&self, path: &Path) -> io::Result<(File, CString)> {
        let name = component(
            path.file_name()
                .ok_or_else(|| invalid(crate::tr::archive::MISSING_ENTRY_NAME.get()))?,
        )?;
        let mut dir = self.directory.try_clone()?;
        for part in path.parent().unwrap().iter() {
            dir = open_at(&dir, &component(part)?, DIRECTORY, 0)?;
        }
        Ok((dir, name))
    }

    pub(super) fn mkdir(&self, path: &Path) -> io::Result<()> {
        let (parent, name) = self.parent(path)?;
        mkdir_at(&parent, &name, 0o700)
    }

    pub(super) fn create_file(&self, path: &Path, executable: bool) -> io::Result<File> {
        let (parent, name) = self.parent(path)?;
        open_at(
            &parent,
            &name,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            if executable { 0o700 } else { 0o600 },
        )
    }
}

impl Drop for Extraction {
    fn drop(&mut self) {
        if let (Ok(original), Ok(current)) =
            (self.directory.metadata(), fs::symlink_metadata(&self.root))
            && current.is_dir()
            && original.dev() == current.dev()
            && original.ino() == current.ino()
        {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}
