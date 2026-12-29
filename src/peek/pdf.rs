//! Render the first page with a fixed, system-provided executable. The
//! helper sees a private input copy, no user-controlled command arguments.
use super::load::check;
use crate::{archive::Extraction, tr::quick_view as text, viewer::CompactPage};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::{
    fs::{MetadataExt, OpenOptionsExt},
    process::CommandExt,
};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const MAX_INPUT: u64 = 32 * 1024 * 1024;
const MAX_OUTPUT: u64 = 10 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(8);
#[cfg(target_os = "linux")]
const RENDERER: &str = "/usr/bin/pdftoppm";
#[cfg(target_os = "macos")]
const RENDERER: &str = "/usr/bin/sips";

fn invalid() -> io::Error {
    io::Error::other(text::PDF_FAILED.get())
}

fn copy_input(mut file: File, root: &Path, cancel: &AtomicBool) -> io::Result<()> {
    if file.metadata()?.len() > MAX_INPUT {
        return Err(io::Error::other(text::LARGE.get()));
    }
    let mut buffer = vec![0; 64 * 1024];
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(root.join("input.pdf"))?;
    let mut total = 0;
    loop {
        check(cancel)?;
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        if total == 0 && !buffer[..n].starts_with(b"%PDF-") {
            return Err(invalid());
        }
        total += n as u64;
        if total > MAX_INPUT {
            return Err(io::Error::other(text::LARGE.get()));
        }
        out.write_all(&buffer[..n])?;
    }
    if total == 0 {
        return Err(invalid());
    }
    Ok(())
}

fn render(root: &Path) -> io::Result<Child> {
    if !Path::new(RENDERER).is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            text::PDF_TOOL.get(),
        ));
    }
    let mut cmd = Command::new(RENDERER);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("HOME", root)
        .env("TMPDIR", root)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "macos")]
    cmd.args([
        "--resampleHeightWidthMax",
        "1280",
        "--setProperty",
        "format",
        "png",
        "input.pdf",
        "--out",
        "page.png",
    ]);
    #[cfg(target_os = "linux")]
    cmd.args([
        "-f",
        "1",
        "-l",
        "1",
        "-singlefile",
        "-scale-to",
        "1280",
        "-png",
        "input.pdf",
        "page",
    ]);
    // SAFETY: apply limits in the child only, without allocation or locks.
    unsafe {
        cmd.pre_exec(|| {
            let disk = libc::rlimit {
                rlim_cur: MAX_OUTPUT,
                rlim_max: MAX_OUTPUT,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &disk) != 0 {
                return Err(io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            {
                let ram = libc::rlimit {
                    rlim_cur: 512 * 1024 * 1024,
                    rlim_max: 512 * 1024 * 1024,
                };
                if libc::setrlimit(libc::RLIMIT_AS, &ram) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    cmd.spawn()
}

fn wait(mut child: Child, cancel: &AtomicBool, deadline: Instant) -> io::Result<()> {
    let problem = loop {
        if let Err(e) = check(cancel) {
            break e;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(invalid())
                };
            }
            Err(e) => break e,
            Ok(None) => {}
        }
        if Instant::now() >= deadline {
            break io::Error::new(io::ErrorKind::TimedOut, text::PDF_TIMEOUT.get());
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    let _ = child.kill();
    let _ = child.wait();
    Err(problem)
}

pub(super) fn first_page(file: File, cancel: &AtomicBool) -> io::Result<CompactPage> {
    check(cancel)?;
    render_in(file, cancel, Extraction::new()?)
}

fn render_in(file: File, cancel: &AtomicBool, temp: Extraction) -> io::Result<CompactPage> {
    copy_input(file, temp.root(), cancel)?;
    check(cancel)?;
    wait(render(temp.root())?, cancel, Instant::now() + DEADLINE)?;
    check(cancel)?;
    read_output(temp.root())
}

fn read_output(root: &Path) -> io::Result<CompactPage> {
    let png = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(root.join("page.png"))
        .map_err(|_| invalid())?;
    let meta = png.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || !(1..=MAX_OUTPUT).contains(&meta.len()) {
        return Err(invalid());
    }
    CompactPage::document_image(png)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn document() -> Vec<u8> {
        let mut bytes = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        let mut object = |body: &str| {
            offsets.push(bytes.len());
            writeln!(bytes, "{} 0 obj\n{body}\nendobj", offsets.len()).unwrap();
        };
        object("<< /Type /Catalog /Pages 2 0 R >>");
        object("<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] >>");
        for stream in [5, 6] {
            object(&format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 120 160] /Resources << >> /Contents {stream} 0 R >>"
            ));
        }
        for color in ["1 0 0", "0 0 1"] {
            let draw = format!("{color} rg 20 20 80 120 re f\n");
            object(&format!(
                "<< /Length {} >>\nstream\n{draw}endstream",
                draw.len()
            ));
        }
        let xref = bytes.len();
        writeln!(bytes, "xref\n0 7\n0000000000 65535 f ").unwrap();
        for offset in offsets {
            writeln!(bytes, "{offset:010} 00000 n ").unwrap();
        }
        writeln!(
            bytes,
            "trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
        )
        .unwrap();
        bytes
    }

    #[test]
    fn only_the_first_pdf_page_is_rendered_and_paper_is_opaque() {
        let temp = Extraction::new().unwrap();
        let pdf = temp.root().join("two.pdf");
        fs::write(&pdf, document()).unwrap();
        let scratch = Extraction::new().unwrap();
        let working = scratch.root().to_path_buf();
        let page = render_in(File::open(&pdf).unwrap(), &AtomicBool::new(false), scratch);
        assert!(!working.exists());
        if cfg!(target_os = "linux") && !Path::new(RENDERER).is_file() {
            assert_eq!(page.err().unwrap().kind(), io::ErrorKind::NotFound);
            return;
        }
        let page = page.unwrap();
        let (pixels, remainder) = page.pixels().as_chunks::<4>();
        assert!(remainder.is_empty());
        assert!(pixels.len() <= 1280 * 1280);
        assert!(pixels.iter().all(|p| p[3] == 255));
        assert!(pixels.iter().any(|p| p[2] > 200 && p[0] < 50));
        assert!(!pixels.iter().any(|p| p[0] > 200 && p[2] < 50));
        assert_eq!(fs::read(&pdf).unwrap(), document());
    }

    #[test]
    fn non_pdf_input_is_not_sent_to_the_converter_and_size_is_checked() {
        let temp = Extraction::new().unwrap();
        let path = temp.root().join("fake.pdf");
        let go = AtomicBool::new(false);
        fs::write(&path, b"other format").unwrap();
        let scratch = Extraction::new().unwrap();
        let working = scratch.root().to_path_buf();
        assert!(render_in(File::open(&path).unwrap(), &go, scratch).is_err());
        assert!(!working.exists());
        assert_eq!(
            first_page(File::open(&path).unwrap(), &AtomicBool::new(true))
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::Interrupted
        );
        File::create(&path).unwrap().set_len(MAX_INPUT + 1).unwrap();
        assert!(first_page(File::open(&path).unwrap(), &go).is_err());
    }

    #[test]
    fn temporary_files_are_private_and_replaced_or_oversized_output_is_refused() {
        let temp = Extraction::new().unwrap();
        let root = temp.root();
        let source = root.join("original.pdf");
        fs::write(&source, document()).unwrap();
        copy_input(File::open(&source).unwrap(), root, &AtomicBool::new(false)).unwrap();
        for path in [root.to_owned(), root.join("input.pdf")] {
            assert_eq!(fs::metadata(path).unwrap().mode() & 0o077, 0);
        }

        let page = root.join("page.png");
        File::create(&page)
            .unwrap()
            .set_len(MAX_OUTPUT + 1)
            .unwrap();
        assert_eq!(
            read_output(root).err().unwrap().to_string(),
            text::PDF_FAILED.get()
        );
        fs::remove_file(&page).unwrap();
        let other = root.join("other.png");
        image::RgbaImage::new(4, 3).save(&other).unwrap();
        std::os::unix::fs::symlink(&other, &page).unwrap();
        assert!(read_output(root).is_err());
        fs::remove_file(&page).unwrap();
        fs::hard_link(&other, &page).unwrap();
        assert!(read_output(root).is_err());
        fs::remove_file(&page).unwrap();
        fs::rename(&other, &page).unwrap();
        assert_eq!(read_output(root).unwrap().summary(), "4 × 3");
        assert_eq!(fs::read(source).unwrap(), document());
    }

    #[test]
    fn timeouts_and_cancellation_reap_only_their_own_preview_worker() {
        for cancelled in [false, true] {
            let child = Command::new("/bin/sleep")
                .arg("30")
                .env_clear()
                .spawn()
                .unwrap();
            let error = wait(child, &AtomicBool::new(cancelled), Instant::now()).unwrap_err();
            assert_eq!(
                error.kind(),
                if cancelled {
                    io::ErrorKind::Interrupted
                } else {
                    io::ErrorKind::TimedOut
                }
            );
        }
    }
}
