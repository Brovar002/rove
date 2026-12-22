//! The Linux build uses libarchive-tools for both ZIP and TAR packing.
//! GNU tar lacks bsdtar's ZIP writer and accepts different command options.
use crate::archive::Format;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr;

pub(crate) fn pack_command(format: Format, base: &Path, output: &Path, list: &Path) -> Command {
    let args = match format {
        Format::Zip => ["-c", "--format", "zip"],
        Format::Tar => ["-c", "--format", "pax"],
        Format::TarGz => ["-cz", "--format", "pax"],
        Format::TarBz2 => ["-cj", "--format", "pax"],
        Format::TarXz => ["-cJ", "--format", "pax"],
    };
    let mut command = Command::new("/usr/bin/bsdtar");
    command
        .env_clear()
        .env("PATH", super::paths::SYSTEM_PATH)
        .env("LC_ALL", "C.UTF-8")
        .current_dir(base)
        .args(args)
        .args([
            "--no-recursion",
            "--no-xattrs",
            "--no-acls",
            "--no-fflags",
            "-f",
        ])
        .arg(output)
        .args(["--null", "-T"])
        .arg(list)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

// libarchive decodes some names through the calling thread's C locale. Restore
// the previous locale when the reader closes, including on an error path.
pub(crate) struct Locale {
    utf8: libc::locale_t,
    previous: libc::locale_t,
}

impl Locale {
    pub(crate) fn enter() -> io::Result<Self> {
        // SAFETY: C strings are static. Only the current thread changes locale.
        // Raw pointers keep Locale !Send, so Drop runs on the same thread.
        unsafe {
            let utf8 = libc::newlocale(libc::LC_CTYPE_MASK, c"C.UTF-8".as_ptr(), ptr::null_mut());
            if utf8.is_null() {
                return Err(io::Error::last_os_error());
            }
            let previous = libc::uselocale(utf8);
            if previous.is_null() {
                let error = io::Error::last_os_error();
                libc::freelocale(utf8);
                return Err(error);
            }
            Ok(Self { utf8, previous })
        }
    }
}

impl Drop for Locale {
    fn drop(&mut self) {
        // SAFETY: both handles remain valid until restoration. If it ever
        // fails, don't free a locale the thread might still be using.
        unsafe {
            if !libc::uselocale(self.previous).is_null() {
                libc::freelocale(self.utf8);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_uses_the_preflight_list_without_recursive_rediscovery() {
        let command = pack_command(
            Format::Zip,
            Path::new("/base"),
            Path::new("/out archive"),
            Path::new("/file list"),
        );
        assert_eq!(command.get_program(), "/usr/bin/bsdtar");
        let args: Vec<_> = command.get_args().collect();
        assert!(args.contains(&std::ffi::OsStr::new("--no-recursion")));
        assert_eq!(&args[args.len() - 3..], ["--null", "-T", "/file list"]);
    }
}
