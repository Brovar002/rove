//! Return the system-assigned Trash location when available so the operation
//! journal can check the recycled item before restoring it.
use objc2_foundation::{NSFileManager, NSURL};
use std::io;
use std::path::{Path, PathBuf};

pub(crate) fn recycle(path: &Path, original: &Path) -> io::Result<Option<PathBuf>> {
    recycle_guarded(path, original, || Ok(()))
}

pub(crate) fn recycle_guarded(
    path: &Path,
    // NSFileManager owns the put-back metadata and accepts only the physical URL.
    _original: &Path,
    before_move: impl Fn() -> io::Result<()>,
) -> io::Result<Option<PathBuf>> {
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::from_file_path(path).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                crate::tr::operations::INVALID_PATH.get(),
            )
        })?;
        let mut result = None;
        before_move()?;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, Some(&mut result))
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(result.and_then(|url| url.to_file_path()))
    })
}
