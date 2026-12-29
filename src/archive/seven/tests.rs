use super::*;
use crate::archive::{Archive, Extraction, needs_password};
use std::fs;
use std::process::Stdio;
use std::sync::Arc;

static GO: AtomicBool = AtomicBool::new(false);

fn parse(text: &str) -> io::Result<Index> {
    let mut list = listing::Listing::new(8192);
    // Split both UTF-8 and line separators across reads.
    for block in text.as_bytes().chunks(3) {
        list.push(block)?;
    }
    list.finish()
}

#[test]
fn encrypted_listings_are_bounded_and_do_not_interpret_fields_as_paths() {
    let root = "Path = test\nSize = 0\nEncrypted = -\nAttributes = D drwxrwxr-x\n\n";
    let regular = "Path = test/данные.txt\nSize = 7\nPacked Size = 30\nModified = 2026-09-11 08:04:00.0000000\nAttributes = A -rwxr-xr-x\nEncrypted = +\nBlock = 0\n\n";
    let listing = parse(&format!("\nEnter password:\n{root}{regular}")).unwrap();
    let debian = parse(&format!(
        "\nEnter password (will not be echoed):\n{root}{regular}"
    ))
    .unwrap();
    assert_eq!(debian.members, listing.members);
    assert!(
        parse(&format!(
            "{root}Enter password (will not be echoed):\n{regular}"
        ))
        .is_err()
    );
    assert!(parse(&format!("Enter password: unexpected\n{regular}")).is_err());
    let file = &listing.members[Path::new("test/данные.txt")];
    assert!(listing.members[Path::new("test")].directory);
    assert_eq!(file.size, 7);
    assert!(file.executable && file.modified.is_some());
    for name in [
        "../dir",
        "/file",
        "test/../parent",
        "dir/\rthing",
        "C:\\file",
        "a//b",
        "a\nPath = forged",
        "x\nSize = 1",
    ] {
        assert!(
            parse(&regular.replace("test/данные.txt", name)).is_err(),
            "{name:?}"
        );
    }
    for field in [
        "Hard Link = existing",
        "Symbolic Link = other",
        "Copy Link = clone",
        "Alternate Stream = +",
        "Split After = +",
        "Path = forged",
        "Size = 42",
        "Comment = forged",
    ] {
        assert!(parse(&format!("{}\n{field}\n", regular.trim())).is_err());
    }
    assert!(parse(&regular.replace("-rwxr-xr-x", "lrwxrwxrwx")).is_err());
    assert!(parse(&regular.replace("Size = 7", "Size = 536870913")).is_err());
    assert!(parse(&regular.replace("Size = 7", "Size = 16777217")).is_err());
    assert!(parse(&regular.repeat(2)).is_err());
    assert!(parse(&format!("Path = {}", "x".repeat(1024))).is_err());
}

#[test]
fn rar_directory_and_regular_file_metadata_are_recognized() {
    let data = "Path = report\nFolder = +\nSize = 0\nAttributes = D\nEncrypted = -\n\nPath = report/index.txt\nFolder = -\nSize = 46\nAttributes =  -rw-r--r--\nAlternate Stream = -\nEncrypted = +\nSolid = -\nSplit Before = -\nSplit After = -\nCRC = 0FFAB955\nHost OS = Unix\nMethod = v6:m0:128K\nCharacteristics = CRC Time:uMn\nSymbolic Link = \nHard Link = \nCopy Link = \nVolume Index = \nChecksum = \nNT Security = \n\n";
    let index = parse(data).unwrap();
    assert_eq!(index.members[Path::new("report/index.txt")].size, 46);
    assert!(parse(&data.replace("Folder = +", "Folder = -")).is_err());
    assert!(parse(&data.replace("Copy Link = ", "Copy Link = x")).is_err());
}

#[test]
fn a_mismatched_magic_or_cancel_prevents_helper_launch() {
    let tmp = Extraction::new().unwrap();
    let path = tmp.root().join("incorrect.7z");
    fs::write(&path, b"not a compressed document").unwrap();
    let source = File::open(&path).unwrap();
    let password = Password::new(b"ephemeral".to_vec()).unwrap();
    assert!(index(&source, &path, &password, &GO).is_err());
    assert_eq!(
        index(&source, &path, &password, &AtomicBool::new(true))
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
}

// Use an isolated local fixture only when the optional 7-Zip tool is present.
// Even the synthetic key is written to stdin rather than the argument list.
fn fixture(root: &Path, hidden: bool) -> std::path::PathBuf {
    fs::create_dir(root.join("folder")).unwrap();
    for (name, data) in [
        ("folder/файл.txt", "payload"),
        ("folder/a?.txt", "only"),
        ("folder/aa.txt", "other"),
        ("@list", "literal"),
        ("-switch", "ordinary"),
        ("empty", ""),
    ] {
        fs::write(root.join(name), data).unwrap();
    }
    let mut child = Command::new(helper().unwrap())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C.UTF-8")
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "a",
            "-t7z",
            "-p",
            if hidden { "-mhe=on" } else { "-mhe=off" },
            "-mmt2",
            "-sccUTF-8",
            "-bd",
            "-bsp0",
            "-bso0",
            "-bse0",
            "-y",
            "--",
            "fixture.7z",
            "folder",
            "@list",
            "-switch",
            "empty",
        ])
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"sample-key\nsample-key\n")
        .unwrap();
    assert!(child.wait().unwrap().success());
    root.join("fixture.7z")
}

#[test]
fn protected_7z_revalidates_both_password_modes_and_literal_member_names() {
    if helper().is_err() {
        return;
    }
    for hidden in [false, true] {
        let temp = Extraction::new().unwrap();
        let path = fixture(temp.root(), hidden);
        let missing = Archive::open(&path, &GO).unwrap_err();
        assert!(needs_password(&missing), "{missing}");
        let wrong = Arc::new(Password::new(b"wrong-sample".to_vec()).unwrap());
        let error = Archive::read(&path, Some(wrong), None, &GO).unwrap_err();
        assert!(needs_password(&error), "{error}");
        assert!(!error.to_string().contains("wrong-sample"));
        let key = Arc::new(Password::new(b"sample-key".to_vec()).unwrap());
        let archive = Archive::read(&path, Some(key), None, &GO).unwrap();
        assert!(!archive.writable());
        assert!(!format!("{archive:?}").contains("sample-key"));
        let selection = [
            "folder/файл.txt",
            "folder/a?.txt",
            "@list",
            "-switch",
            "empty",
        ]
        .map(std::path::PathBuf::from);
        let mut transferred = 0;
        let output = archive
            .materialize_with_progress(&selection, &GO, |n, _| transferred = n)
            .unwrap();
        for (index, data) in ["payload", "only", "literal", "ordinary", ""]
            .iter()
            .enumerate()
        {
            assert_eq!(fs::read(&output.paths[index]).unwrap(), data.as_bytes());
        }
        assert_eq!(transferred, 26);
    }
}

#[test]
fn helper_uses_the_open_descriptor_even_when_the_path_is_replaced() {
    if helper().is_err() {
        return;
    }
    let temp = Extraction::new().unwrap();
    let path = fixture(temp.root(), true);
    let source = File::open(&path).unwrap();
    let name = Path::new("folder/a?.txt");
    let cmd = command(&source, &path, &Action::Read(name)).unwrap();
    let args: Vec<_> = cmd.get_args().collect();
    assert!(args.contains(&std::ffi::OsStr::new("-spd")));
    assert!(!args.contains(&path.as_os_str()));
    assert_eq!(args.last().copied(), Some(name.as_os_str()));
    assert!(command(&source, &path, &Action::Read(Path::new("../file"))).is_err());
    fs::rename(&path, temp.root().join("held")).unwrap();
    fs::write(&path, b"replaced").unwrap();
    let key = Password::new(b"sample-key".to_vec()).unwrap();
    let listing = index(&source, &path, &key, &GO).unwrap();
    assert_eq!(listing.members[name].size, 4);
    let mut out = File::create(temp.root().join("test-output")).unwrap();
    assert!(extract(&source, &path, &key, (name, 3), &mut out, &GO, &mut |_| {}).is_err());
    assert!(out.metadata().unwrap().len() < 4);
}

// Optional upstream libarchive test fixtures, not bundled with Rove.
// Their companion C tests specify the same public sample password.
#[test]
fn encrypted_rar_with_clear_and_encrypted_headers_checks_password_and_payload() {
    let Some(directory) = option_env!("ROVE_TEST_RAR_FIXTURES").map(Path::new) else {
        return;
    };
    assert!(directory.is_absolute() && directory.is_dir());
    helper().expect("The optional RAR fixture test requires 7-Zip with its RAR codec");
    for name in [
        "test_read_format_rar_encryption_data.rar",
        "test_read_format_rar_encryption_header.rar",
    ] {
        let path = directory.join(name);
        let missing = Archive::open(&path, &GO).unwrap_err();
        assert!(needs_password(&missing), "{name}: {missing}");
        let wrong = Arc::new(Password::new(b"wrong-example".to_vec()).unwrap());
        let error = Archive::read(&path, Some(wrong), None, &GO).unwrap_err();
        assert!(needs_password(&error), "{name}: {error}");
        let sample = Arc::new(Password::new(b"12345678".to_vec()).unwrap());
        let archive = Archive::read(&path, Some(sample), None, &GO).unwrap();
        assert!(!archive.writable());
        assert_eq!(archive.entries(Path::new(""), true).len(), 2);
        let output = archive
            .materialize(&["foo.txt".into(), "bar.txt".into()], &GO)
            .unwrap();
        let working = output.root().to_path_buf();
        assert_eq!(output.paths.len(), 2);
        for (file, checksum) in output.paths.iter().zip([0xa6ad865c, 0xcd90e2be]) {
            let bytes = fs::read(file).unwrap();
            assert_eq!(bytes.len(), 16);
            assert_eq!(crc32fast::hash(&bytes), checksum);
        }
        drop(output);
        assert!(!working.exists());
    }
}
