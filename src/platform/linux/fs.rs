//! Linux filesystem primitives used by the shared publication and recovery logic.
use crate::platform::fs::Rename;
use rustix::fs::{self, AtFlags, CWD, RenameFlags, StatxFlags};
use rustix::io::Errno;
use std::ffi::CStr;
use std::fs::File;
use std::io;
use std::os::fd::AsFd;

pub(crate) use super::copy::copy_file;

pub(in crate::platform) fn rename(
    from: Option<&File>,
    old: &CStr,
    to: Option<&File>,
    new: &CStr,
    mode: Rename,
) -> io::Result<()> {
    let flags = match mode {
        Rename::Exclusive => RenameFlags::NOREPLACE,
        Rename::Exchange => RenameFlags::EXCHANGE,
    };
    // Unsupported kernels and volumes must fail without modifying either path.
    fs::renameat_with(
        from.map_or(CWD, AsFd::as_fd),
        old,
        to.map_or(CWD, AsFd::as_fd),
        new,
        flags,
    )?;
    Ok(())
}

pub(crate) fn birth_time(parent: &File, name: &CStr, stat: &libc::stat) -> io::Result<(i64, i64)> {
    // Traditional Linux stat has no creation time. Use statx where available,
    // checking that the second lookup still names the object we inspected.
    let extended = match fs::statx(
        parent,
        name,
        AtFlags::SYMLINK_NOFOLLOW,
        StatxFlags::INO | StatxFlags::BTIME,
    ) {
        Ok(value) => value,
        Err(Errno::NOSYS | Errno::NOTSUP | Errno::PERM) => return Ok((0, 0)),
        Err(error) => return Err(error.into()),
    };
    let dev = fs::makedev(extended.stx_dev_major, extended.stx_dev_minor);
    if dev != stat.st_dev || extended.stx_ino != stat.st_ino {
        return Err(Errno::STALE.into());
    }
    if extended.stx_mask & StatxFlags::BTIME.bits() == 0 {
        // Device and inode remain available. Neither ctime nor directory mtime
        // is stable across both passes of a batch rename.
        return Ok((0, 0));
    }
    let time = extended.stx_btime;
    Ok((time.tv_sec, i64::from(time.tv_nsec)))
}

pub(crate) fn case_sensitive(directory: &File) -> bool {
    // ext4 and F2FS implement case folding per directory. If the volume has
    // no flags interface the preview conservatively reserves case aliases.
    const FS_CASEFOLD_FL: u32 = 0x4000_0000;
    fs::ioctl_getflags(directory).is_ok_and(|flags| flags.bits() & FS_CASEFOLD_FL == 0)
}

pub(crate) fn normalized_name(name: &str) -> String {
    // Native Linux directories can contain both forms of the same Unicode name.
    name.to_owned()
}

/// Archive paths must also be safe when extracted on a volume that folds
/// case and canonical equivalents, irrespective of the source filesystem.
pub(crate) fn archive_key(name: &str) -> String {
    if name.is_ascii() {
        return name.to_ascii_lowercase();
    }
    icu_normalizer::DecomposingNormalizerBorrowed::new_nfd()
        .normalize(name)
        .to_uppercase()
        .to_lowercase()
}

pub(crate) fn temporary_nonce() -> u128 {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("OS randomness unavailable for private staging");
    u128::from_ne_bytes(bytes)
}

pub(in crate::platform) fn clear_errno() {
    // SAFETY: Linux exposes this thread's writable errno through this pointer.
    unsafe { *libc::__errno_location() = 0 };
}

pub(in crate::platform) fn set_symlink_mode(
    _parent: &File,
    _name: &CStr,
    mode: libc::mode_t,
) -> io::Result<()> {
    // Linux symlinks are always 0777. chmod would modify the target instead.
    if mode & 0o7777 == 0o777 {
        Ok(())
    } else {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_aliases_are_stricter_than_local_names() {
        assert_eq!(archive_key("É"), archive_key("e\u{301}"));
        assert_eq!(archive_key("Straße"), archive_key("STRASSE"));
        assert_ne!(normalized_name("é"), normalized_name("e\u{301}"));
    }
}
