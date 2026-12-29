use super::*;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::sync::atomic::AtomicUsize;

static GO: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicUsize = AtomicUsize::new(0);

// OpenSSH installs its local protocol server under different libexec paths.
// Use only the system locations, never an executable from a test directory.
pub(super) fn local_server() -> &'static Path {
    #[cfg(target_os = "linux")]
    const SERVERS: &[&str] = &[
        "/usr/lib/openssh/sftp-server",     // Debian and Ubuntu
        "/usr/lib/ssh/sftp-server",         // Arch
        "/usr/libexec/openssh/sftp-server", // Fedora
        "/usr/libexec/sftp-server",
    ];
    #[cfg(target_os = "macos")]
    const SERVERS: &[&str] = &["/usr/libexec/sftp-server"];
    let available = SERVERS.iter().map(Path::new).find(|path| {
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    });
    available
        .expect("Install the local OpenSSH SFTP server for testing (openssh-sftp-server on Debian)")
}

pub(crate) struct Fixture(pub(crate) PathBuf);
impl Fixture {
    pub(crate) fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "rove-sftp-test-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let path = path.canonicalize().unwrap();
        for dir in ["remote", "local", "dest"] {
            fs::create_dir(path.join(dir)).unwrap();
        }
        Self(path)
    }
    pub(crate) fn session(&self) -> Sftp {
        // Only the local SFTP protocol server. No SSH, credentials, or network.
        let mut command = Command::new(local_server());
        command
            .env_clear()
            .args(["-e", "-d"])
            .arg(self.0.join("remote"))
            .current_dir(&self.0);
        Sftp::start(command, &GO).unwrap()
    }
    fn assert_clean(&self) {
        for dir in ["remote", "local", "dest"] {
            for entry in fs::read_dir(self.0.join(dir)).unwrap() {
                assert!(
                    !entry
                        .unwrap()
                        .file_name()
                        .as_bytes()
                        .starts_with(b".rove-sftp-")
                );
            }
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn preview_rechecks_replaced_members_and_accepts_exactly_32_mib() {
    let f = Fixture::new();
    let path = f.0.join("remote/preview");
    let dest = f.0.join("dest");
    fs::write(&path, b"small").unwrap();
    let s = f.session();
    let (_, entries) = s.list(Path::new("."), &GO).unwrap();
    let listed = &entries[0].path;
    assert_eq!(entries[0].size, 5);
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("nested"), b"must not transfer").unwrap();
    let no_data = |_| panic!("unexpected preview body");
    assert!(s.download_preview(listed, &dest, &GO, no_data).is_err());
    fs::remove_dir_all(&path).unwrap();
    let limit = 32 * 1024 * 1024;
    let file = fs::File::create(&path).unwrap();
    file.set_len(limit + 1).unwrap();
    assert!(s.download_preview(listed, &dest, &GO, no_data).is_err());
    assert!(fs::read_dir(&dest).unwrap().next().is_none());
    file.set_len(limit).unwrap();
    let mut transferred = 0;
    s.download_preview(listed, &dest, &GO, |n| transferred = n)
        .unwrap();
    assert_eq!(transferred, limit);
    assert_eq!(fs::metadata(dest.join("preview")).unwrap().len(), limit);
    f.assert_clean();
}

#[test]
fn local_sftp_server_roundtrips_nested_unicode_empty_and_large_members() {
    let f = Fixture::new();
    let local = f.0.join("local/Документы");
    let remote = f.0.join("remote");
    let dest = f.0.join("dest");
    fs::create_dir(&local).unwrap();
    fs::create_dir(local.join("empty")).unwrap();
    let data: Vec<_> = (0..CHUNK * 2 + 37).map(|i| i as u8).collect();
    fs::write(local.join("привет #1.txt"), &data).unwrap();
    fs::write(local.join(".dot"), b"").unwrap();
    let s = f.session();
    assert!(s.is_connected());
    let (path, entries) = s.list(Path::new(""), &GO).unwrap();
    assert_eq!(path, remote);
    assert!(entries.is_empty());
    let mut progress = Vec::new();
    s.upload(&[local], &remote, &GO, |n| progress.push(n))
        .unwrap();
    assert_eq!(progress.last(), Some(&(data.len() as u64)));
    let (path, entries) = s.list(&remote.join("Документы"), &GO).unwrap();
    assert_eq!(entries.len(), 3);
    assert!(entries[0].is_dir);
    assert_eq!(entries[2].name, "привет #1.txt");
    assert_eq!(entries[2].size, data.len() as u64);
    s.download(&[path], &dest, &GO, |_| {}).unwrap();
    assert_eq!(
        fs::read(dest.join("Документы/привет #1.txt")).unwrap(),
        data
    );
    assert!(dest.join("Документы/empty").is_dir());
    assert!(dest.join("Документы/.dot").is_file());
    f.assert_clean();
}

#[test]
fn local_sftp_server_preserves_existing_destinations_and_never_follows_links() {
    let f = Fixture::new();
    let remote = f.0.join("remote");
    let local = f.0.join("local");
    let s = f.session();
    s.mkdir(&remote.join("dir"), &GO).unwrap();
    fs::write(remote.join("same"), b"old").unwrap();
    fs::write(local.join("same"), b"new").unwrap();
    assert_eq!(
        s.upload(&[local.join("same")], &remote, &GO, |_| {})
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(
        s.download(&[remote.join("same")], &local, &GO, |_| {})
            .unwrap_err()
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    let (_, entries) = s.list(&remote, &GO).unwrap();
    let selected = |name| {
        let entry = entries.iter().find(|e| e.name == name).unwrap();
        RenameSource::prepare(&remote, entry).unwrap()
    };
    assert!(
        s.rename(&selected("dir"), &remote.join("same"), &GO)
            .is_err()
    );
    s.rename(&selected("same"), &remote.join("другое имя"), &GO)
        .unwrap();
    assert_eq!(fs::read(remote.join("другое имя")).unwrap(), b"old");
    assert_eq!(fs::read(local.join("same")).unwrap(), b"new");
    symlink("../другое имя", remote.join("dir/link")).unwrap();
    symlink("same", local.join("link")).unwrap();
    assert!(s.list(&remote.join("dir"), &GO).unwrap().1[0].is_symlink);
    assert!(
        s.download(&[remote.join("dir")], &local, &GO, |_| {})
            .is_err()
    );
    assert!(
        s.upload(&[local.join("link")], &remote, &GO, |_| {})
            .is_err()
    );
    assert!(!local.join("dir").exists());
    assert!(!remote.join("link").exists());
    f.assert_clean();
}

#[test]
fn rename_rechecks_the_listed_item_and_canonical_parent() {
    let f = Fixture::new();
    let client = f.session();
    let root = f.0.join("remote");
    let dir = root.join("folder");
    fs::create_dir(&dir).unwrap();
    let old = dir.join("original");
    let new = dir.join("renamed");
    fs::write(&old, b"before").unwrap();
    let listed = client.list(&dir, &GO).unwrap().1.pop().unwrap();
    let source = RenameSource::prepare(&dir, &listed).unwrap();
    assert!(RenameSource::prepare(&root, &listed).is_err());
    let mut missing = listed;
    missing.modified = None;
    assert!(RenameSource::prepare(&dir, &missing).is_err());
    assert!(client.rename(&source, &root.join("other"), &GO).is_err());
    assert!(
        client
            .rename(&source, &new, &AtomicBool::new(true))
            .is_err()
    );
    fs::rename(&old, dir.join("previous")).unwrap();
    fs::write(&old, b"replaced by another client").unwrap();
    assert!(client.rename(&source, &new, &GO).is_err());
    assert_eq!(fs::read(&old).unwrap(), b"replaced by another client");
    assert!(!new.exists());

    // Keep the exact original attributes, but replace its parent with a link.
    fs::remove_file(&old).unwrap();
    fs::rename(dir.join("previous"), &old).unwrap();
    let moved = root.join("moved");
    fs::rename(&dir, &moved).unwrap();
    symlink(&moved, &dir).unwrap();
    assert!(client.rename(&source, &new, &GO).is_err());
    assert_eq!(fs::read(&old).unwrap(), b"before");
    assert!(!new.exists());
}

#[test]
fn rename_accepts_folders_and_broken_symlinks_as_links() {
    let f = Fixture::new();
    let client = f.session();
    let root = f.0.join("remote");
    fs::create_dir(root.join("folder")).unwrap();
    fs::write(root.join("folder/file"), b"keep").unwrap();
    symlink("missing", root.join("link")).unwrap();
    let (_, entries) = client.list(&root, &GO).unwrap();
    for entry in &entries {
        let source = RenameSource::prepare(&root, entry).unwrap();
        let target = root.join(format!("new-{}", entry.name));
        client.rename(&source, &target, &GO).unwrap();
    }
    assert_eq!(fs::read(root.join("new-folder/file")).unwrap(), b"keep");
    assert_eq!(
        fs::read_link(root.join("new-link")).unwrap(),
        Path::new("missing")
    );
}

#[test]
fn download_cleanup_keeps_unrelated_files_on_success_and_cancellation() {
    let f = Fixture::new();
    let s = f.session();
    let source = f.0.join("remote/tree");
    let data = vec![3; CHUNK + 1];
    fs::create_dir_all(source.join("nested")).unwrap();
    fs::write(source.join("nested/file"), &data).unwrap();
    for (folder, interrupt) in [("dest", false), ("local", true)] {
        let dest = f.0.join(folder);
        let cancel = AtomicBool::new(false);
        let mut leftover = None;
        let result = s.download(std::slice::from_ref(&source), &dest, &cancel, |_| {
            if leftover.is_some() {
                return;
            }
            let stage = fs::read_dir(&dest).unwrap().next().unwrap().unwrap().path();
            fs::write(stage.join("unrelated"), b"keep").unwrap();
            if interrupt {
                fs::write(stage.join("item/nested/added"), b"keep too").unwrap();
                cancel.store(true, Ordering::Release);
            }
            leftover = Some(stage);
        });
        let stage = leftover.unwrap();
        assert_eq!(fs::read(stage.join("unrelated")).unwrap(), b"keep");
        if interrupt {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            assert!(!dest.join("tree").exists());
            assert!(!stage.join("item/nested/file").exists());
            assert_eq!(
                fs::read(stage.join("item/nested/added")).unwrap(),
                b"keep too"
            );
        } else {
            result.unwrap();
            assert!(!stage.join("item").exists());
            assert_eq!(fs::read(dest.join("tree/nested/file")).unwrap(), data);
        }
    }
}

#[test]
fn replaced_download_payload_is_neither_published_nor_deleted() {
    let f = Fixture::new();
    let s = f.session();
    let source = f.0.join("remote/file");
    fs::write(&source, b"transfer").unwrap();
    let dest = f.0.join("dest");
    let mut leftover = None;
    let result = s.download(&[source], &dest, &GO, |_| {
        let stage = fs::read_dir(&dest).unwrap().next().unwrap().unwrap().path();
        fs::rename(stage.join("item"), stage.join("moved")).unwrap();
        fs::write(stage.join("item"), b"replacement").unwrap();
        leftover = Some(stage);
    });
    assert!(result.is_err());
    assert!(!dest.join("file").exists());
    let stage = leftover.unwrap();
    assert_eq!(fs::read(stage.join("item")).unwrap(), b"replacement");
    assert_eq!(fs::read(stage.join("moved")).unwrap(), b"transfer");
}

#[test]
fn cancelling_an_upload_reports_staging_when_cleanup_is_incomplete() {
    let f = Fixture::new();
    let remote = f.0.join("remote");
    let file = f.0.join("local/upload");
    fs::write(&file, vec![2; CHUNK + 1]).unwrap();
    let s = f.session();
    let cancel = AtomicBool::new(false);
    let mut leftover = None;
    let error = s
        .upload_with_progress(&[file], &remote, &cancel, |done, _, _| {
            if done > 0 && leftover.is_none() {
                let stage = fs::read_dir(&remote)
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                fs::write(stage.join("unrelated"), b"keep").unwrap();
                leftover = Some(stage);
                cancel.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
    let stage = leftover.unwrap();
    assert_ne!(error.kind(), io::ErrorKind::Interrupted);
    assert!(error.to_string().contains(stage.to_str().unwrap()));
    assert_eq!(fs::read(stage.join("unrelated")).unwrap(), b"keep");
    assert!(!remote.join("upload").exists());
}

#[test]
fn cancellation_cleans_staging_and_keeps_synchronised_channel_reusable() {
    let f = Fixture::new();
    let remote = f.0.join("remote");
    let local = f.0.join("local");
    let s = f.session();
    fs::write(local.join("upload"), vec![2; CHUNK + 37]).unwrap();
    fs::write(remote.join("download"), vec![3; CHUNK + 39]).unwrap();
    let cancel = AtomicBool::new(false);
    let result = s.upload(&[local.join("upload")], &remote, &cancel, |_| {
        cancel.store(true, Ordering::Release)
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert!(!remote.join("upload").exists());
    cancel.store(false, Ordering::Release);
    let result = s.download(&[remote.join("download")], &local, &cancel, |_| {
        cancel.store(true, Ordering::Release)
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert!(!local.join("download").exists());
    assert_eq!(s.list(Path::new("."), &GO).unwrap().1.len(), 1);
    f.assert_clean();
}

#[test]
fn cancellation_interrupts_a_stalled_handshake_and_a_busy_mutex() {
    let f = Fixture::new();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let mut command = Command::new("/bin/sleep");
    command.arg("30").env_clear().current_dir(&f.0);
    let started = Instant::now();
    let pending = std::thread::spawn(move || Sftp::start(command, &stop));
    std::thread::sleep(Duration::from_millis(100));
    cancel.store(true, Ordering::Release);
    assert_eq!(
        pending.join().unwrap().unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    let s = f.session();
    let _locked = s.lock(&GO).unwrap();
    assert!(s.is_connected());
    assert_eq!(
        s.list(Path::new("."), &cancel).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
}

#[test]
fn validates_remote_names_and_ssh_arguments_without_launching_ssh() {
    let mut endpoint = Endpoint {
        host: "workstation".into(),
        user: String::new(),
        port: 0,
    };
    let command = ssh_command(&endpoint, &Login::Keys).unwrap();
    let args: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect();
    assert!(args.contains(&"StrictHostKeyChecking=yes"));
    assert!(args.contains(&"BatchMode=yes"));
    assert!(args.contains(&"ClearAllForwardings=yes"));
    assert!(!args.contains(&"-p"));
    assert!(!args.contains(&"-l"));
    assert!(args.ends_with(&["--", "workstation", "sftp"]));
    for bad in [
        "-V",
        "-oProxyCommand=foo",
        "host name",
        "a;ls",
        "user@a",
        "x/../../foo",
    ] {
        endpoint.host = bad.into();
        assert!(ssh_command(&endpoint, &Login::Keys).is_err());
    }
    endpoint.host = "::1".into();
    endpoint.port = 2222;
    endpoint.user = "someone".into();
    assert!(ssh_command(&endpoint, &Login::Keys).is_ok());
    endpoint.user = "-o".into();
    assert!(ssh_command(&endpoint, &Login::Keys).is_err());
    for bad in ["/", "../foo", "/tmp/../foo", "/tmp/x\0y", "/dir/."] {
        assert!(remote_entry(Path::new(bad)).is_err());
    }
}

#[test]
fn transfer_totals_exclude_only_nested_private_folders_in_both_directions() {
    let f = Fixture::new();
    let local = f.0.join("local");
    let remote = f.0.join("remote");
    let dest = f.0.join("dest");
    let s = f.session();
    let hidden = [
        transfer::temporary_name("edit-"),
        transfer::temporary_name("trash-"),
        transfer::temporary_name(""),
        ".rove-operation-1582-1799987654321000000-1".into(),
        ".rove-zip-0123456789abcdef0123456789abcdef".into(),
        ".rove-archive-7xR4c0Az".into(),
        ".rove-sync-backup-18f123456789abcf-0".into(),
        ".rove-ai-recovery-18f123456789abcf-ab-2".into(),
        ".rove-rename-18f123456789abcf-1".into(),
    ];
    let ordinary_file = transfer::temporary_name("edit-");
    let keep = [
        ".git",
        ".rove-sftp-edit-mine",
        ".rove-sftp-0123456789abcdef0123456789abcdeg",
        ".rove-sftp-trash-0123456789abcdef0123456789abcdef-copy",
        ".rove-ai-recovery-me",
        ".rove-sync-backup-18f123456789abcf",
        ".rove-operation-123-456-789",
        ".rove-zip-notes",
        ".rove-archive-pictures-2026",
    ];
    for upload in [true, false] {
        let (source, target, folder) = if upload {
            (&local, &remote, "upload")
        } else {
            (&remote, &dest, "download")
        };
        let root = source.join(folder);
        let nested = root.join("nested");
        fs::create_dir_all(&nested).unwrap();
        for name in &hidden {
            fs::create_dir(nested.join(name)).unwrap();
            fs::write(nested.join(name).join("original"), b"private").unwrap();
        }
        for name in keep {
            fs::create_dir(nested.join(name)).unwrap();
            fs::write(nested.join(name).join("data"), b"x").unwrap();
        }
        fs::write(nested.join(&ordinary_file), b"text").unwrap();
        fs::write(root.join(".env"), b"ok").unwrap();
        fs::write(root.join("zero"), b"").unwrap();
        let other = source.join(format!("{folder}.bin"));
        fs::write(&other, vec![1; CHUNK + 4]).unwrap();
        // Copy both the parent and a precisely selected recovery folder.
        let sources = [root, other, nested.join(&hidden[0])];
        let mut events = Vec::new();
        let report = |n, total, skipped| events.push((n, total, skipped));
        if upload {
            s.upload_with_progress(&sources, target, &GO, report)
                .unwrap();
        } else {
            s.download_with_progress(&sources, target, &GO, report)
                .unwrap();
        }
        let bytes = (keep.len() + 4 + 2 + CHUNK + 4 + 7) as u64;
        assert_eq!(events[0], (0, bytes, hidden.len()));
        assert_eq!(events.last(), Some(&(bytes, bytes, hidden.len())));
        for pair in events.windows(2) {
            assert!(pair[0].0 < pair[1].0);
            assert_eq!((pair[1].1, pair[1].2), (bytes, hidden.len()));
        }
        let out = target.join(folder);
        for name in &hidden {
            assert!(!out.join("nested").join(name).exists());
        }
        for name in keep {
            assert_eq!(
                fs::read(out.join("nested").join(name).join("data")).unwrap(),
                b"x"
            );
        }
        assert_eq!(
            fs::read(out.join("nested").join(&ordinary_file)).unwrap(),
            b"text"
        );
        assert_eq!(fs::read(out.join(".env")).unwrap(), b"ok");
        assert_eq!(fs::read(out.join("zero")).unwrap(), b"");
        assert_eq!(
            fs::read(target.join(&hidden[0]).join("original")).unwrap(),
            b"private"
        );
    }
}

#[test]
fn preflight_rejects_changed_members_and_allows_cancellation_before_publication() {
    let f = Fixture::new();
    let s = f.session();
    let local = f.0.join("local");
    let remote = f.0.join("remote");
    for upload in [true, false] {
        let (source, target, name) = if upload {
            (&local, &remote, "up")
        } else {
            (&remote, &local, "down")
        };
        let tree = source.join(name);
        fs::create_dir(&tree).unwrap();
        let file = tree.join("file");
        fs::write(&file, b"").unwrap();
        let cancel = AtomicBool::new(false);
        let stop = |bytes, total, skipped| {
            assert_eq!((bytes, total, skipped), (0, 0, 0));
            cancel.store(true, Ordering::Release);
        };
        let sources = [tree];
        let result = if upload {
            s.upload_with_progress(&sources, target, &cancel, stop)
        } else {
            s.download_with_progress(&sources, target, &cancel, stop)
        };
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(cancel.load(Ordering::Acquire));
        assert!(!target.join(name).exists());
        let mutate = |bytes, total, skipped| {
            assert_eq!((bytes, total, skipped), (0, 0, 0));
            fs::write(&file, b"changed").unwrap();
        };
        let result = if upload {
            s.upload_with_progress(&sources, target, &GO, mutate)
        } else {
            s.download_with_progress(&sources, target, &GO, mutate)
        };
        assert!(result.is_err());
        assert!(!target.join(name).exists());
        assert_eq!(fs::read(file).unwrap(), b"changed");
        assert!(s.is_connected());
    }
    f.assert_clean();
}

fn queued_upload(f: &Fixture, name: &str) -> crate::transfers::RemoteCopy {
    use crate::transfers::{RemoteCopy, Source};
    use std::os::unix::fs::MetadataExt;
    let local = f.0.join("local");
    let file = local.join(name);
    let meta = fs::symlink_metadata(&file).unwrap();
    RemoteCopy {
        options: Default::default(),
        login: Default::default(),
        authority: "fixture.invalid".into(),
        upload: true,
        sources: vec![file],
        stamps: vec![Source {
            id: Some((meta.dev(), meta.ino())),
            size: meta.len(),
            modified: meta.modified().ok(),
            mode: Some(meta.mode()),
            directory: meta.is_dir(),
        }],
        local_id: crate::operations::volume::identity(&local).unwrap(),
        local,
        remote: f.0.join("remote"),
    }
}

#[test]
fn same_metadata_upload_substitution_survives_pause_or_cancellation() {
    use std::io::Write;
    for interrupt in [false, true] {
        let f = Fixture::new();
        let data = vec![2; if interrupt { CHUNK + 1 } else { 23 }];
        fs::write(f.0.join("local/upload"), &data).unwrap();
        let copy = queued_upload(&f, "upload");
        let s = f.session();
        let cancel = AtomicBool::new(false);
        let paused = AtomicBool::new(false);
        let mut leftover = None;
        let error = s
            .queued_transfer(&copy, &cancel, &paused, |done, _, _, completed| {
                assert_eq!(completed, 0);
                if done == 0 || leftover.is_some() {
                    return;
                }
                // The callback is the same point where the operation manager can
                // suspend a worker while its upload handle remains open.
                let stage = fs::read_dir(&copy.remote)
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                let item = stage.join("item");
                let meta = fs::metadata(&item).unwrap();
                fs::rename(&item, f.0.join("displaced")).unwrap();
                let mut other = fs::File::create_new(&item).unwrap();
                other.write_all(&vec![4; done as usize]).unwrap();
                other.set_permissions(meta.permissions()).unwrap();
                other.set_modified(meta.modified().unwrap()).unwrap();
                leftover = Some((stage, done as usize));
                paused.store(!interrupt, Ordering::Release);
                cancel.store(interrupt, Ordering::Release);
            })
            .unwrap_err();
        let (stage, written) = leftover.unwrap();
        assert_ne!(error.kind(), io::ErrorKind::Interrupted);
        assert!(error.to_string().contains(stage.to_str().unwrap()));
        assert!(!copy.remote.join("upload").exists());
        assert_eq!(fs::read(stage.join("item")).unwrap(), vec![4; written]);
        assert!(s.is_connected());
    }
}

#[test]
fn resumed_upload_rejects_an_extra_directory_member() {
    let f = Fixture::new();
    fs::create_dir(f.0.join("local/tree")).unwrap();
    fs::write(f.0.join("local/tree/file"), b"ours").unwrap();
    let copy = queued_upload(&f, "tree");
    let s = f.session();
    let paused = AtomicBool::new(false);
    let mut leftover = None;
    let error = s
        .queued_transfer(&copy, &GO, &paused, |done, _, _, completed| {
            assert_eq!(completed, 0);
            if done == 0 || leftover.is_some() {
                return;
            }
            let stage = fs::read_dir(&copy.remote)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            fs::write(stage.join("item/other"), b"keep").unwrap();
            paused.store(true, Ordering::Release);
            leftover = Some(stage);
        })
        .unwrap_err();
    let stage = leftover.unwrap();
    assert!(error.to_string().contains(stage.to_str().unwrap()));
    assert_eq!(fs::read(stage.join("item/other")).unwrap(), b"keep");
    assert!(!copy.remote.join("tree").exists());
}

#[test]
fn upload_reports_publication_after_removing_the_empty_stage() {
    let f = Fixture::new();
    let data = vec![5; CHUNK + 17];
    fs::write(f.0.join("local/file"), &data).unwrap();
    let copy = queued_upload(&f, "file");
    let paused = AtomicBool::new(false);
    let mut published = 0;
    f.session()
        .queued_transfer(&copy, &GO, &paused, |done, _, _, completed| {
            if completed == 0 && done > 0 {
                paused.store(true, Ordering::Release);
            }
            if completed != 0 {
                published += 1;
                f.assert_clean();
                assert_eq!(fs::read(copy.remote.join("file")).unwrap(), data);
            }
        })
        .unwrap();
    assert_eq!(published, 1);
}

pub(crate) fn disconnect(session: &Sftp) {
    session.lock(&GO).unwrap().stop();
}

#[test]
fn download_rejects_in_place_stage_edits_and_unlisted_children() {
    for nested in [false, true] {
        let f = Fixture::new();
        let source = f.0.join("remote/file");
        if nested {
            fs::create_dir(&source).unwrap();
            fs::write(source.join("member"), b"original").unwrap();
        } else {
            fs::write(&source, b"original").unwrap();
        }
        let dest = f.0.join("dest");
        let mut changed = None;
        let result = f.session().download(&[source], &dest, &GO, |_| {
            let stage = fs::read_dir(&dest).unwrap().next().unwrap().unwrap().path();
            let path = stage.join(if nested { "item/extra" } else { "item" });
            fs::write(&path, b"modified").unwrap();
            changed = Some(path);
        });
        assert!(result.is_err());
        assert!(!dest.join("file").exists());
        assert_eq!(fs::read(changed.unwrap()).unwrap(), b"modified");
    }
}

#[test]
fn download_rejects_mixed_revisions_with_identical_sftp_metadata() {
    let f = Fixture::new();
    let path = f.0.join("remote/file");
    let dest = f.0.join("dest");
    let old = vec![1u8; CHUNK * 2];
    let new = vec![2u8; CHUNK * 2];
    fs::write(&path, &old).unwrap();
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    let mut changed = false;
    let session = f.session();
    let result = session.download(std::slice::from_ref(&path), &dest, &GO, |n| {
        if !changed {
            assert!(n > 0 && n < old.len() as u64);
            changed = true;
            fs::write(&path, &new).unwrap();
            fs::File::open(&path).unwrap().set_modified(mtime).unwrap();
        }
    });
    assert!(changed);
    assert!(result.is_err());
    assert!(!dest.join("file").exists());
    f.assert_clean();
    session.download(&[path], &dest, &GO, |_| {}).unwrap();
    assert_eq!(fs::read(dest.join("file")).unwrap(), new);
}

#[test]
fn mkdir_rejects_redirected_parent() {
    let f = Fixture::new();
    let session = f.session();
    let parent = f.0.join("remote/work");
    fs::create_dir(&parent).unwrap();
    let (listed, _) = session.list(&parent, &GO).unwrap();
    fs::rename(&parent, f.0.join("remote/previous")).unwrap();
    symlink(f.0.join("dest"), &parent).unwrap();
    assert!(session.mkdir(&listed.join("reviewed"), &GO).is_err());
    assert!(!f.0.join("dest/reviewed").exists());
}

#[test]
fn cancelled_mkdir_and_rename_with_lost_reply_are_unconfirmed() {
    for rename in [false, true] {
        let f = Fixture::new();
        let session = f.session();
        let parent = f.0.join("remote");
        let target = parent.join("new");
        fs::write(parent.join("old"), b"keep").unwrap();
        let (_, entries) = session.list(&parent, &GO).unwrap();
        let source = RenameSource::prepare(&parent, &entries[0]).unwrap();
        let stop = AtomicBool::new(false);
        session.lock(&GO).unwrap().lose_mutation_reply = true;
        let error = if rename {
            session.rename(&source, &target, &stop)
        } else {
            session.mkdir(&target, &stop)
        }
        .unwrap_err();
        assert!(stop.load(Ordering::Acquire));
        assert!(error.get_ref().unwrap().is::<Unconfirmed>());
        assert!(target.exists());
        assert!(!session.is_connected());
    }
}

#[test]
fn queued_download_reports_both_verification_reads_and_can_cancel_before_publication() {
    use crate::transfers::{RemoteCopy, Source};
    for stop_after in [None, Some(1), Some(CHUNK * 2 + 1)] {
        let f = Fixture::new();
        let remote = f.0.join("remote");
        let local = f.0.join("dest");
        let path = remote.join("file");
        let data = vec![3; CHUNK * 2];
        fs::write(&path, &data).unwrap();
        let session = f.session();
        let entry = session.list(&remote, &GO).unwrap().1.remove(0);
        let copy = RemoteCopy {
            options: Default::default(),
            login: Default::default(),
            authority: "fixture.invalid".into(),
            upload: false,
            local_id: crate::operations::volume::identity(&local).unwrap(),
            local: local.clone(),
            remote,
            sources: vec![path],
            stamps: vec![Source {
                id: None,
                size: entry.size,
                modified: entry.modified,
                mode: entry.mode.map(|m| u32::from(m.get())),
                directory: false,
            }],
        };
        let cancel = AtomicBool::new(false);
        let mut verified = 0;
        let result = session.transfer_with_verification(
            &copy,
            &cancel,
            &GO,
            |_, _, _, _| {},
            |n, total| {
                assert!(n >= verified && n <= total);
                assert_eq!(total, data.len() as u64 * 2);
                verified = n;
                if stop_after.is_some_and(|stop| n >= stop as u64) {
                    cancel.store(true, Ordering::Release);
                }
            },
        );
        if stop_after.is_some() {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            assert!(!local.join("file").exists());
        } else {
            result.unwrap();
            assert_eq!(verified, data.len() as u64 * 2);
            assert_eq!(fs::read(local.join("file")).unwrap(), data);
        }
        f.assert_clean();
        assert!(session.is_connected());
    }
}
