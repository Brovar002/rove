//! Branch an inspected result. The child retains the original source identity
//! and baseline, so applying its edits can never target the parent's working copy.
use super::*;

impl Workspace {
    pub fn branch(&self, reviewed: &Review, cancel: &AtomicBool) -> io::Result<Self> {
        let stale = || invalid(crate::tr::workspace::STALE_SHARED_DIFF.get());
        let baseline = self.checked_baseline(cancel)?;
        let mut expected = baseline.clone();
        for change in &reviewed.changes {
            if baseline.get(&change.path) != change.before.as_ref() {
                return Err(stale());
            }
            if let Some(after) = &change.after {
                expected.insert(change.path.clone(), after.clone());
            } else {
                expected.remove(&change.path);
            }
        }
        let work = self.working_directory()?;
        let mut exclusions = ExclusionSummary::default();
        let actual = scan(&work, &[], &self.options, &mut exclusions, None, cancel)?;
        if actual != expected {
            return Err(stale());
        }
        let parent = self.task_dir.parent().ok_or_else(stale)?;
        let store = Dir::open_absolute(parent)?;
        let id = fresh_id();
        let task_dir = parent.join(&id);
        store.mkdir(OsStr::new(&id), 0o700)?;
        let make = || -> io::Result<Self> {
            let root = store.child(OsStr::new(&id))?;
            root.mkdir(OsStr::new("working"), 0o700)?;
            root.mkdir(OsStr::new("baseline"), 0o700)?;
            let child_base = root.child(OsStr::new("baseline"))?;
            let child_work = root.child(OsStr::new("working"))?;
            copy_manifest(
                &self.baseline_directory()?,
                &child_base,
                &baseline,
                &self.options,
                cancel,
            )?;
            copy_manifest(&work, &child_work, &actual, &self.options, cancel)?;
            let ws = Self {
                id: id.clone(),
                task_dir: task_dir.clone(),
                baseline_root: task_dir.join("baseline"),
                working_root: task_dir.join("working"),
                source_root: self.source_root.clone(),
                source_identity: self.source_identity,
                baseline_identity: child_base.identity()?,
                working_identity: child_work.identity()?,
                options: self.options.clone(),
                included: IncludedPaths::new(actual.keys()),
                exclusions,
            };
            let record = Record {
                version: 1,
                workspace: ws.clone(),
                baseline: baseline
                    .into_iter()
                    .map(|(path, stamp)| ManifestEntry { path, stamp })
                    .collect(),
            };
            write_json(&root, "workspace.json", &record)?;
            check_cancel(cancel)?;
            Ok(ws)
        };
        let result = make();
        if result.is_err() {
            let _ = fs::remove_dir_all(&task_dir);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn branch_keeps_parent_result_separate_and_targets_only_the_original() {
        let root = std::env::temp_dir().join(fresh_id());
        let source = root.join("src");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("a"), "before").unwrap();
        fs::write(source.join("hidden-from-agent"), "private").unwrap();
        let ws = Workspace::prepare_with_options(
            &source,
            &[source.join("a")],
            WorkspaceOptions {
                store_root: Some(root.join("tasks")),
                ..Default::default()
            },
        )
        .unwrap();
        fs::write(ws.working_root.join("a"), "parent").unwrap();
        fs::write(ws.working_root.join("new"), "added").unwrap();
        let review = ws.review().unwrap();
        let child = ws.branch(&review, &AtomicBool::new(false)).unwrap();
        assert_ne!(ws.id, child.id);
        assert_eq!(
            fs::read_to_string(child.working_root.join("a")).unwrap(),
            "parent"
        );
        assert!(!child.working_root.join("hidden-from-agent").exists());
        assert_eq!(child.review().unwrap().changes.len(), 2);
        fs::write(child.working_root.join("a"), "child").unwrap();
        child
            .apply(&child.review().unwrap(), &["a".into()])
            .unwrap();
        assert_eq!(fs::read_to_string(source.join("a")).unwrap(), "child");
        assert_eq!(
            fs::read_to_string(ws.working_root.join("a")).unwrap(),
            "parent"
        );
        assert!(!source.join("new").exists());
        fs::write(ws.working_root.join("a"), "other").unwrap();
        assert!(ws.branch(&review, &AtomicBool::new(false)).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
