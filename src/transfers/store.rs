//! One atomic record per transfer. A live window owns the lock on the
//! published inode. Its replacement is locked *before* it becomes visible.
//! All filesystem operations here run on the queue worker.
use crate::platform::fs as at;
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAX_JOBS: usize = 128;
const MAX_RECORD: usize = 4 * 1024 * 1024;
const MAX_BYTES: usize = 32 * 1024 * 1024;

fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        crate::tr::recovery::CHANGED.get(),
    )
}

fn check_record(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > MAX_RECORD {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    serde_json::from_slice::<serde::de::IgnoredAny>(bytes)
        .map(|_| ())
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

fn private(meta: &Metadata) -> bool {
    // SAFETY: geteuid has no preconditions.
    meta.mode() & 0o077 == 0 && meta.uid() == unsafe { libc::geteuid() }
}

fn filename(id: u128) -> CString {
    CString::new(format!("{id:032x}.json")).expect("hex names contain no NUL")
}

fn parse(name: &str) -> Option<u128> {
    let digits = name.strip_suffix(".json")?;
    if digits.len() != 32
        || !digits
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return None;
    }
    u128::from_str_radix(digits, 16).ok()
}

struct Lock(File);

impl Lock {
    fn acquire(file: File) -> io::Result<Self> {
        file.try_lock()?;
        Ok(Self(file))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // A forked terminal may still hold a duplicate until exec.
        let _ = self.0.unlock();
    }
}

struct Record {
    lock: Lock,
    length: usize,
    modified: (i64, i64),
}

impl Record {
    fn new(lock: Lock) -> io::Result<Self> {
        let meta = lock.0.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 || !private(&meta) || meta.len() > MAX_RECORD as u64
        {
            return Err(changed());
        }
        Ok(Self {
            lock,
            length: meta.len() as usize,
            modified: (meta.mtime(), meta.mtime_nsec()),
        })
    }

    fn verify(&self, dir: &File, name: &CStr) -> io::Result<()> {
        let meta = self.lock.0.metadata()?;
        let linked = at::stat_at(dir, name)?;
        if !private(&meta)
            || meta.nlink() != 1
            || meta.len() != self.length as u64
            || self.modified != (meta.mtime(), meta.mtime_nsec())
            || (meta.dev(), meta.ino()) != (at::device_number(linked.st_dev), linked.st_ino)
        {
            return Err(changed());
        }
        Ok(())
    }
}

pub(super) struct Store {
    root: PathBuf,
    dir: File,
    owned: HashMap<u128, Record>,
}

impl Store {
    pub(super) fn open(root: &Path) -> io::Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)?;
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(root)?;
        let store = Self {
            root: root.to_owned(),
            dir,
            owned: HashMap::new(),
        };
        store.check_directory()?;
        Ok(store)
    }

    fn check_directory(&self) -> io::Result<()> {
        let current = fs::symlink_metadata(&self.root)?;
        let held = self.dir.metadata()?;
        if !current.is_dir()
            || !private(&current)
            || (held.dev(), held.ino()) != (current.dev(), current.ino())
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                crate::tr::recovery::PRIVATE_FOLDER.get(),
            ));
        }
        Ok(())
    }

    fn capacity(&self, id: u128, bytes: usize) -> io::Result<()> {
        let others = self
            .owned
            .iter()
            .filter(|(other, _)| **other != id)
            .map(|(_, r)| r.length)
            .sum::<usize>();
        if (self.owned.len() >= MAX_JOBS && !self.owned.contains_key(&id))
            || others + bytes > MAX_BYTES
        {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(())
    }

    fn claim(&mut self, id: u128) -> io::Result<Vec<u8>> {
        let name = filename(id);
        // Inspect the type before opening, then check the locked handle
        // against the name again in case a writer just replaced the inode.
        let before = at::stat_at(&self.dir, &name)?;
        if before.st_mode & libc::S_IFMT != libc::S_IFREG {
            return Err(changed());
        }
        let lock = Lock::acquire(at::open_at(&self.dir, &name, libc::O_RDONLY, 0)?)?;
        let record = Record::new(lock)?;
        self.capacity(id, record.length)?;
        let mut bytes = Vec::with_capacity(record.length);
        (&record.lock.0)
            .take(record.length as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() != record.length {
            return Err(changed());
        }
        record.verify(&self.dir, &name)?;
        check_record(&bytes)?;
        self.owned.insert(id, record);
        Ok(bytes)
    }

    pub(super) fn load(&mut self) -> io::Result<Vec<(u128, Vec<u8>)>> {
        self.check_directory()?;
        // Serialize startup scans so two windows cannot split an abandoned
        // queue. The per-record locks remain after this scan lock goes away.
        let _scan = match Lock::acquire(self.dir.try_clone()?) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut jobs = Vec::new();
        let directory = self.dir.try_clone()?;
        let scan = at::for_each_name(&directory, |name| {
            // A damaged record or a transfer owned by another instance must
            // not hide the rest of the queue. Leave both untouched.
            if self.owned.len() < MAX_JOBS
                && let Some(id) = name.to_str().and_then(parse)
                && !self.owned.contains_key(&id)
                && let Ok(bytes) = self.claim(id)
            {
                jobs.push((id, bytes));
            }
            Ok(())
        });
        if let Err(error) = scan {
            for (id, _) in &jobs {
                self.owned.remove(id);
            }
            return Err(error);
        }
        Ok(jobs)
    }

    pub(super) fn put(&mut self, id: u128, bytes: &[u8]) -> io::Result<()> {
        check_record(bytes)?;
        self.capacity(id, bytes.len())?;
        self.check_directory()?;
        let name = filename(id);
        let stage = CString::new(format!(".{:032x}.tmp", at::temporary_nonce()))
            .expect("hex names contain no NUL");
        let file = at::open_at(
            &self.dir,
            &stage,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?;
        let result = (|| {
            let mut lock = Lock::acquire(file.try_clone()?)?;
            lock.0.write_all(bytes)?;
            lock.0.sync_all()?;
            self.check_directory()?;
            let next = Record::new(lock)?;
            next.verify(&self.dir, &stage)?;
            if let Some(old) = self.owned.get(&id) {
                old.verify(&self.dir, &name)?;
                at::replace_at(&self.dir, &stage, &name)?;
            } else {
                at::rename_at(&self.dir, &stage, &self.dir, &name, at::Rename::Exclusive)?;
            }
            self.owned.insert(id, next);
            Ok(())
        })();
        if result.is_err()
            && let (Ok(meta), Ok(link)) = (file.metadata(), at::stat_at(&self.dir, &stage))
            && (meta.dev(), meta.ino()) == (at::device_number(link.st_dev), link.st_ino)
        {
            let _ = at::unlink_at(&self.dir, &stage, false);
        }
        result
    }

    pub(super) fn remove(&mut self, id: u128) -> io::Result<()> {
        self.check_directory()?;
        let name = filename(id);
        let Some(record) = self.owned.get(&id) else {
            return match at::lookup_at(&self.dir, &name)? {
                None => Ok(()),
                Some(_) => Err(changed()),
            };
        };
        record.verify(&self.dir, &name)?;
        at::unlink_at(&self.dir, &name, false)?;
        self.owned.remove(&id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::Barrier;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("rove-queue-{:032x}", at::temporary_nonce()));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }

        fn root(&self) -> PathBuf {
            self.0.join("transfers")
        }
        fn file(&self, id: u128) -> PathBuf {
            self.root().join(format!("{id:032x}.json"))
        }
        fn store(&self) -> Store {
            Store::open(&self.root()).unwrap()
        }

        fn plant(&self, id: u128, bytes: &[u8]) -> File {
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(self.file(id))
                .unwrap();
            file.write_all(bytes).unwrap();
            file
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const OLD: &[u8] = br#"{"order":2}"#;
    const NEW: &[u8] = br#"{"order":1}"#;

    #[test]
    fn only_the_owner_can_replace_a_job_and_the_new_inode_stays_locked() {
        let f = Fixture::new();
        let mut first = f.store();
        let mut other = f.store();
        first.put(7, OLD).unwrap();
        assert_eq!(f.root().metadata().unwrap().mode() & 0o077, 0);
        let before = f.file(7).metadata().unwrap();
        assert_eq!(before.mode() & 0o077, 0);
        assert!(other.load().unwrap().is_empty());
        assert_eq!(
            other.put(7, NEW).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(other.remove(7).is_err());
        assert_eq!(fs::read(f.file(7)).unwrap(), OLD);
        first.put(7, NEW).unwrap();
        assert_ne!(before.ino(), f.file(7).metadata().unwrap().ino());
        assert!(other.load().unwrap().is_empty());
        let inherited = first.owned[&7].lock.0.try_clone().unwrap();
        drop(first);
        assert_eq!(other.load().unwrap(), vec![(7, NEW.to_vec())]);
        drop(inherited);
        assert!(other.load().unwrap().is_empty());
        other.remove(7).unwrap();
        other.remove(7).unwrap();
        assert!(f.store().load().unwrap().is_empty());
        assert_eq!(fs::read_dir(f.root()).unwrap().count(), 0);
    }

    #[test]
    fn simultaneous_windows_claim_an_abandoned_queue_only_once() {
        let f = Fixture::new();
        let mut owner = f.store();
        for id in 0..5 {
            owner.put(id, OLD).unwrap();
        }
        drop(owner);
        let ready = Barrier::new(2);
        let load = || {
            let mut window = f.store();
            ready.wait();
            let count = window.load().unwrap().len();
            (window, count)
        };
        std::thread::scope(|s| {
            let other = s.spawn(load);
            let first = load();
            let second = other.join().unwrap();
            assert!(matches!((first.1, second.1), (5, 0) | (0, 5)));
        });
        assert_eq!(f.store().load().unwrap().len(), 5);
    }

    #[test]
    fn malformed_partial_or_untrusted_entries_cannot_hide_a_good_record() {
        let f = Fixture::new();
        let mut store = f.store();
        f.plant(1, b"{");
        f.plant(2, b"").set_len(MAX_RECORD as u64 + 1).unwrap();
        f.plant(3, OLD)
            .set_permissions(fs::Permissions::from_mode(0o644))
            .unwrap();
        f.plant(4, OLD);
        fs::hard_link(f.file(4), f.file(5)).unwrap();
        f.plant(6, NEW);
        symlink(f.file(6), f.file(7)).unwrap();
        fs::create_dir(f.file(8)).unwrap();
        fs::write(f.root().join(".interrupted.tmp"), OLD).unwrap();
        assert_eq!(store.load().unwrap(), vec![(6, NEW.to_vec())]);
        assert!(store.put(6, b"{").is_err());
        assert!(store.put(6, &vec![b' '; MAX_RECORD + 1]).is_err());
        assert_eq!(fs::read(f.file(6)).unwrap(), NEW);
        assert_eq!(fs::read_dir(f.root()).unwrap().count(), 9);
    }

    #[test]
    fn replacing_a_record_or_the_store_cannot_redirect_a_save() {
        let f = Fixture::new();
        let mut store = f.store();
        store.put(1, OLD).unwrap();
        fs::rename(f.file(1), f.file(2)).unwrap();
        f.plant(1, NEW);
        assert!(store.put(1, OLD).is_err());
        assert!(store.remove(1).is_err());
        assert_eq!(fs::read(f.file(1)).unwrap(), NEW);
        assert_eq!(fs::read(f.file(2)).unwrap(), OLD);
        let moved = f.0.join("moved");
        fs::rename(f.root(), &moved).unwrap();
        symlink(&moved, f.root()).unwrap();
        assert!(Store::open(&f.root()).is_err());
        assert!(store.put(3, OLD).is_err());
        assert!(store.load().is_err());
        fs::remove_file(f.root()).unwrap();
        fs::DirBuilder::new().mode(0o700).create(f.root()).unwrap();
        assert!(store.put(3, OLD).is_err());
        assert!(!f.file(3).exists());
        fs::set_permissions(f.root(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Store::open(&f.root()).is_err());
    }

    #[test]
    fn process_exit_releases_the_published_record_and_ignores_staging() {
        const CHILD: &str = "ROVE_TEST_STORE_CHILD";
        if let Some(root) = std::env::var_os(CHILD) {
            let mut store = Store::open(Path::new(&root)).unwrap();
            store.put(14, OLD).unwrap();
            // The staged document is complete but the owner exits before
            // renaming it. The next instance must only see the last commit.
            let mut next = Lock::acquire(
                at::open_at(
                    &store.dir,
                    c".unpublished.tmp",
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                    0o600,
                )
                .unwrap(),
            )
            .unwrap();
            next.0.write_all(NEW).unwrap();
            next.0.sync_all().unwrap();
            std::process::exit(76);
        }
        let f = Fixture::new();
        let child=std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact","transfers::store::tests::process_exit_releases_the_published_record_and_ignores_staging"])
            .env_clear().env("HOME",&f.0).env("TMPDIR",&f.0)
            .current_dir(&f.0).env(CHILD,f.root()).output().unwrap();
        assert_eq!(child.status.code(), Some(76), "{child:?}");
        let mut next = f.store();
        assert_eq!(next.load().unwrap(), vec![(14, OLD.to_vec())]);
        next.put(14, NEW).unwrap();
        drop(next);
        assert_eq!(f.store().load().unwrap(), vec![(14, NEW.to_vec())]);
    }

    #[test]
    fn excess_jobs_stay_on_disk_for_the_next_scan() {
        let f = Fixture::new();
        let mut store = f.store();
        for id in 0..=MAX_JOBS {
            f.plant(id as u128, OLD);
        }
        let loaded = store.load().unwrap();
        assert_eq!(loaded.len(), MAX_JOBS);
        assert!(store.put(u128::MAX, OLD).is_err());
        let (id, _) = loaded[0];
        store.put(id, NEW).unwrap();
        store.remove(id).unwrap();
        assert_eq!(store.load().unwrap().len(), 1);
        assert_eq!(fs::read_dir(f.root()).unwrap().count(), MAX_JOBS);
    }
}
