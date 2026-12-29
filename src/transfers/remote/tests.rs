//! Round-trip descriptors before creating a new transport. The local protocol
//! fixtures never contact a host or load the identity used as a login label.
use super::*;
use crate::{
    app::Tab,
    remote::RemoteTab,
    sftp::{
        Sftp,
        sync::Snapshot,
        tests::{Fixture, disconnect},
    },
};
use std::ffi::OsStr;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::AtomicBool;

static GO: AtomicBool = AtomicBool::new(false);

fn panel(client: &Sftp, root: &Path, alias: &str, login: Login) -> Tab {
    let (path, entries) = client.list(root, &GO).unwrap();
    let mut tab = Tab::new(1, root.to_owned());
    RemoteTab::install(&mut tab, client.clone(), alias.to_owned(), login, path);
    tab.replace_entries(entries);
    tab
}

fn transfer(f: &Fixture, upload: bool) -> Work {
    let local = f.0.join("local");
    let remote = f.0.join("remote");
    let client = f.session();
    let rows = if upload {
        crate::files::read_directory(&local, true).unwrap()
    } else {
        client.list(&remote, &GO).unwrap().1
    };
    let (sources, stamps) = rows
        .into_iter()
        .map(|row| {
            let stamp = Source {
                id: row.identity,
                size: row.size,
                mode: row.mode.map(|mode| mode.get().into()),
                modified: row.modified,
                directory: row.is_dir,
            };
            (row.path, stamp)
        })
        .unzip();
    let copy = RemoteCopy {
        authority: "alex@[::1]:2201".into(),
        login: Login::Password,
        upload,
        sources,
        stamps,
        local_id: volume::identity(&local).unwrap(),
        local,
        remote,
        options: Default::default(),
    };
    Work::Transfer(client, Arc::new(copy))
}

fn reopen(work: Work) -> Remote {
    let record = Remote::capture(&work).unwrap();
    let bytes = serde_json::to_vec(&record).unwrap();
    drop(work);
    serde_json::from_slice(&bytes).unwrap()
}

fn run(client: &Sftp, copy: &RemoteCopy) -> io::Result<()> {
    client.queued_transfer(copy, &GO, &AtomicBool::new(false), |_, _, _, _| {})
}

#[test]
fn existing_files_in_both_directions_require_identical_bytes() {
    for upload in [true, false] {
        let f = Fixture::new();
        let [left, right] = ["local", "remote"].map(|p| f.0.join(p));
        let (source, dest) = if upload { (left, right) } else { (right, left) };
        #[cfg(target_os = "linux")]
        let name = OsStr::from_bytes(b"file-\xff");
        #[cfg(target_os = "macos")]
        let name = OsStr::new("файл-01");
        fs::write(source.join(name), b"new").unwrap();
        fs::write(source.join("done"), b"same").unwrap();
        fs::write(dest.join("done"), b"diff").unwrap();
        let saved = reopen(transfer(&f, upload));
        let Retry::Transfer(waiting) = saved.review(false).unwrap() else {
            panic!()
        };
        assert!(!waiting.options.skip_identical);
        assert!(waiting.sources.contains(&source.join(name)));
        assert_eq!(waiting.authority, "alex@[::1]:2201");
        assert_eq!(waiting.login, Login::Password);
        let Retry::Transfer(active) = saved.review(true).unwrap() else {
            panic!()
        };
        assert!(active.options.skip_identical);
        let client = f.session();
        assert!(run(&client, &active).is_err());
        assert_eq!(fs::read(dest.join("done")).unwrap(), b"diff");
        assert!(!dest.join(name).exists());
        fs::write(dest.join("done"), b"same").unwrap();
        let before = volume::identity(&dest).unwrap();
        let original = fs::metadata(dest.join("done")).unwrap().ino();
        run(&client, &active).unwrap();
        assert_eq!(fs::read(dest.join(name)).unwrap(), b"new");
        assert_eq!(fs::metadata(dest.join("done")).unwrap().ino(), original);
        assert_eq!(volume::identity(&dest).unwrap(), before);
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 2);
    }
}

#[test]
fn restored_jobs_find_the_verified_prefix_after_closing_the_original_session() {
    use std::sync::atomic::Ordering;
    for upload in [false, true] {
        let f = Fixture::new();
        let [left, right] = ["local", "remote"].map(|p| f.0.join(p).join("archive"));
        let (source, dest) = if upload { (left, right) } else { (right, left) };
        let bytes: Vec<_> = (0..1_048_617).map(|i| (i % 251) as u8).collect();
        fs::write(&source, &bytes).unwrap();
        let mut work = transfer(&f, upload);
        let Work::Transfer(client, copy) = &mut work else {
            panic!()
        };
        Arc::make_mut(copy).options.resume = true;
        let cancel = AtomicBool::new(false);
        let result =
            client.queued_transfer(copy, &cancel, &AtomicBool::new(false), |done, _, _, _| {
                if done >= 262_144 {
                    cancel.store(true, Ordering::Release);
                }
            });
        assert!(result.is_err());
        assert!(copy.has_partial());
        assert!(!dest.exists());
        let saved = reopen(work);
        let Retry::Transfer(mut restored) = saved.review(true).unwrap() else {
            panic!()
        };
        // The parent queue stores Options separately for all operation types.
        Arc::make_mut(&mut restored).options.resume = true;
        assert!(restored.has_partial());
        run(&f.session(), &restored).unwrap();
        assert_eq!(fs::read(dest).unwrap(), bytes);
        assert!(!restored.has_partial());
        assert_eq!(fs::read(source).unwrap(), bytes);
    }
}

#[test]
fn review_rejects_an_upload_source_or_local_directory_replacement() {
    for upload in [true, false] {
        let f = Fixture::new();
        let local = f.0.join("local");
        let file = local.join("item");
        fs::write(&file, b"local").unwrap();
        fs::write(f.0.join("remote/item"), b"remote").unwrap();
        let saved = reopen(transfer(&f, upload));
        assert!(saved.review(true).is_ok());
        if upload {
            fs::rename(&file, local.join("original")).unwrap();
            fs::write(&file, b"local").unwrap();
            assert!(saved.review(true).is_err());
        }
        fs::rename(&local, f.0.join("old")).unwrap();
        assert!(saved.request().is_ok());
        fs::create_dir(&local).unwrap();
        assert!(saved.review(false).is_err());
        assert!(saved.review(true).is_err());
        assert!(fs::read_dir(local).unwrap().next().is_none());
    }
}

#[test]
fn an_offline_descriptor_never_accepts_a_changed_server_row() {
    let f = Fixture::new();
    let file = f.0.join("remote/item");
    fs::write(&file, b"listed").unwrap();
    let work = transfer(&f, false);
    let Work::Transfer(client, _) = &work else {
        panic!()
    };
    disconnect(client);
    let saved = reopen(work);
    fs::write(&file, b"changed after restart").unwrap();
    let Retry::Transfer(copy) = saved.review(true).unwrap() else {
        panic!()
    };
    assert!(run(&f.session(), &copy).is_err());
    assert!(!f.0.join("local/item").exists());
}

#[test]
fn invalid_addresses_traversal_and_duplicate_members_are_rejected_offline() {
    for bad in [
        "alex:password@server",
        "sftp://server",
        "host?token=abc",
        "server/path",
        " name",
        "name:65536",
        "host@127.0.0.1:0",
        "name\n",
    ] {
        assert!(Site::new(bad, &Login::Keys, Path::new("/")).is_err());
    }
    let f = Fixture::new();
    fs::write(f.0.join("remote/file"), b"bytes").unwrap();
    let saved = reopen(transfer(&f, false));
    for path in [
        "relative",
        "/different/file",
        "/sandbox/../file",
        "/tmp/./name",
        "/tmp//name",
        "/tmp/name/",
    ] {
        let mut bad = saved.clone();
        let Job::Transfer { rows, .. } = &mut bad.0 else {
            panic!()
        };
        rows[0].path = Native(path.into());
        assert!(bad.request().is_err());
    }
    let mut bad = saved.clone();
    let Job::Transfer { rows, .. } = &mut bad.0 else {
        panic!()
    };
    rows.push(rows[0].clone());
    assert!(bad.request().is_err());
    let mut bad = saved;
    let Job::Transfer { server, .. } = &mut bad.0 else {
        panic!()
    };
    server.login = Login::Identity("../not-a-key".into());
    assert!(bad.request().is_err());
}

#[test]
fn relay_requires_two_matching_sites_and_revalidates_both_roots() {
    let f = Fixture::new();
    let src = f.0.join("remote");
    let dst = f.0.join("dest");
    let file = src.join("file");
    fs::write(&file, b"keep").unwrap();
    let (a, b) = (f.session(), f.session());
    let first = panel(
        &a,
        &src,
        "alice@blue",
        Login::Identity("~/.ssh/demo".into()),
    );
    let last = panel(&b, &dst, "bob@green", Login::Keys);
    let plan = relay::Plan::prepare(&first, &last, vec![file.clone()]).unwrap();
    let saved = reopen(Work::Relay(a, b, Arc::new(plan)));
    let Retry::Relay(plan) = saved.review(true).unwrap() else {
        panic!()
    };
    assert_eq!(plan.from_login, Login::Identity("~/.ssh/demo".into()));
    assert_eq!(plan.to_login, Login::Keys);
    assert_eq!(
        (plan.from.as_str(), plan.to.as_str()),
        ("alice@blue", "bob@green")
    );
    assert_eq!(plan.source, src);
    assert_eq!(plan.target, dst);
    assert!(plan.options.skip_identical);
    let run = || {
        plan.run(
            &f.session(),
            &f.session(),
            &GO,
            &AtomicBool::new(false),
            |_, _, _, _, _| {},
        )
    };
    run().unwrap();
    run().unwrap();
    assert_eq!(fs::read_dir(&dst).unwrap().count(), 1);
    fs::write(&file, b"changed").unwrap();
    assert!(run().is_err());
    assert_eq!(fs::read(dst.join("file")).unwrap(), b"keep");
    let mut bad = saved.clone();
    let Job::Relay { from, to, .. } = &mut bad.0 else {
        panic!()
    };
    to.authority = from.authority.clone();
    to.folder = Native(file.join("sub"));
    assert!(bad.request().is_err());
}

#[test]
fn sync_restores_only_roots_login_and_direction_for_a_new_scan() {
    let f = Fixture::new();
    let local = f.0.join("local");
    let remote = f.0.join("remote");
    fs::write(local.join("proposed"), b"local").unwrap();
    fs::write(remote.join("proposed"), b"other").unwrap();
    let scan = Snapshot::scan(
        f.session(),
        local.clone(),
        remote.clone(),
        false,
        &GO,
        |_| {},
    )
    .unwrap();
    let saved = reopen(Work::Sync {
        plan: Arc::new(scan.plan(true)),
        selected: vec![true],
        authority: "work".into(),
        login: Login::Password,
    });
    let text = serde_json::to_string(&saved).unwrap();
    assert!(!text.contains("selected") && !text.contains("digest") && !text.contains("proposed"));
    let Retry::Review {
        login,
        authority,
        upload,
        local_id,
        ..
    } = saved.review(true).unwrap()
    else {
        panic!()
    };
    assert_eq!(login, Login::Password);
    assert_eq!(authority, "work");
    assert_eq!(local_id, volume::identity(&local).unwrap());
    assert!(upload);
    assert_eq!(fs::read(remote.join("proposed")).unwrap(), b"other");
    fs::rename(&local, f.0.join("old")).unwrap();
    fs::create_dir(&local).unwrap();
    assert!(saved.review(true).is_err());
}
