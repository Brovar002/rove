//! macOS ships BSD tar. All member names arrive via a NUL-delimited list.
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
    let mut command = Command::new("/usr/bin/tar");
    command
        .env_clear()
        .env("PATH", super::paths::SYSTEM_PATH)
        .env("LANG", "en_US.UTF-8")
        .current_dir(base)
        .args(args)
        .args([
            "--no-recursion",
            "--no-mac-metadata",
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

// Libarchive converts some member names through the calling thread's C locale.
// Never change setlocale() for the process or leave a GCD worker modified.
pub(crate) struct Locale {
    utf8: libc::locale_t,
    previous: libc::locale_t,
}

impl Locale {
    pub(crate) fn enter() -> io::Result<Self> {
        // SAFETY: the UTF-8 locale is created here, held until after the reader
        // closes and restored on this same thread by Drop. Raw pointers are !Send.
        unsafe {
            let utf8 = libc::newlocale(libc::LC_CTYPE_MASK, c"UTF-8".as_ptr(), ptr::null_mut());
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
        // SAFETY: both handles are from the successful creation above.
        unsafe {
            libc::uselocale(self.previous);
            libc::freelocale(self.utf8);
        }
    }
}
