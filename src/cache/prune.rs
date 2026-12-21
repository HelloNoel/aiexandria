//! Reclaiming cached repositories that nothing has used for a long time.
use super::*;

#[derive(Debug, Default, Serialize)]
pub struct PrunedPartition {
    pub partition: String,
    pub url: String,
    pub idle_days: u64,
    /// Sum of file sizes; hard-linked Git objects shared between snapshots are
    /// counted once per link, so this overstates disk use.
    pub approx_bytes: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct PruneReport {
    pub dry_run: bool,
    pub removed: Vec<PrunedPartition>,
    pub kept: usize,
    pub in_use: usize,
}

/// Shared lock on a partition, kept outside the partition directory so deleting
/// the directory can never delete or recreate it. Everything that reads or builds
/// in a partition holds it (readers for the life of their lease); `prune` needs it
/// exclusively. Waiting is bounded by `deadline`.
pub(super) fn partition_guard(root: &Path, base: &Path, deadline: Instant) -> Result<File> {
    let file = lock_file(&partition_lock_path(root, base))?;
    loop {
        match file.try_lock_shared() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(TryLockError::WouldBlock) => return Err(AIexError::RefreshPending),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

fn partition_lock_path(root: &Path, base: &Path) -> PathBuf {
    root.join("v3-locks")
        .join(base.file_name().unwrap_or_default())
}

impl RepoCache {
    /// Remove repository partitions idle for at least `older_than`. Partitions
    /// with a held lock or lease are skipped. With `dry_run`, only report.
    pub fn prune(&self, older_than: Duration, dry_run: bool) -> Result<PruneReport> {
        let mut report = PruneReport {
            dry_run,
            ..Default::default()
        };
        let Ok(entries) = std::fs::read_dir(self.root.join("v3")) else {
            return Ok(report);
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_partition = name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit());
            if !is_partition || !path.is_dir() {
                continue;
            }
            let idle = last_used(&path)
                .and_then(|t| t.elapsed().ok())
                .unwrap_or_default();
            if idle < older_than {
                report.kept += 1;
                continue;
            }
            // The partition lock excludes every reader and builder of this version
            // until the directory is gone; waiters resume against an empty partition.
            let Some(partition) = try_lock(&partition_lock_path(&self.root, &path))? else {
                report.in_use += 1;
                continue;
            };
            // Older versions do not take it, so also respect their per-file locks.
            let Some(held) = lock_all(&path, !dry_run)? else {
                report.in_use += 1;
                continue;
            };
            // A reader may have used it while we were locking.
            let idle = last_used(&path)
                .and_then(|t| t.elapsed().ok())
                .unwrap_or_default();
            if idle < older_than {
                report.kept += 1;
                continue;
            }
            report.removed.push(PrunedPartition {
                url: read_state(&path)
                    .map(|s| s.origin.url)
                    .unwrap_or_else(|| "(unknown)".into()),
                idle_days: idle.as_secs() / 86_400,
                approx_bytes: size_of(&path),
                partition: name,
            });
            if !dry_run {
                let removed = remove_locked(&path, held);
                drop(partition);
                if let Err(error) = removed {
                    tracing::warn!(%error, "cache partition could not be removed");
                    report.removed.pop();
                    report.in_use += 1;
                }
            }
        }
        Ok(report)
    }
}

/// Newest modification time among the partition and its direct children;
/// includes the `last-used` marker written by `acquire`.
fn last_used(path: &Path) -> Option<SystemTime> {
    std::fs::read_dir(path)
        .ok()?
        .flatten()
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .chain(std::fs::metadata(path).ok()?.modified().ok())
        .max()
}

/// Lock every `.lock` and `.lease` file in the partition exclusively, without
/// creating any. None means something holds one, so the partition is in use.
/// Handles are returned only when `keep` is set; a dry run releases them.
fn lock_all(base: &Path, keep: bool) -> Result<Option<Vec<File>>> {
    let mut held = Vec::new();
    for entry in std::fs::read_dir(base)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.ends_with(".lease") || name.ends_with(".lock")) {
            continue;
        }
        let file = match OpenOptions::new().read(true).write(true).open(entry.path()) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        match file.try_lock() {
            Ok(()) => held.push(file),
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    Ok(Some(if keep { held } else { Vec::new() }))
}

/// Delete while holding the locks. Windows cannot delete open files, so there
/// the handles must close first and the (idle, just-checked) window is accepted.
fn remove_locked(path: &Path, held: Vec<File>) -> std::io::Result<()> {
    #[cfg(windows)]
    drop(held);
    let result = std::fs::remove_dir_all(path);
    #[cfg(not(windows))]
    drop(held);
    result
}

fn size_of(path: &Path) -> u64 {
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => size_of(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

pub(super) fn touch_used(base: &Path) {
    let marker = base.join("last-used");
    let fresh = std::fs::metadata(&marker)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(3600));
    if !fresh {
        let _ = std::fs::write(&marker, b"");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lock can stay held briefly after its handle closes if another thread
    /// forked a child in that instant (the child exits or execs soon after).
    fn eventually<T>(mut attempt: impl FnMut() -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(value) = attempt() {
                return value;
            }
            assert!(Instant::now() < end, "condition never became true");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn locks_are_held_exclusively_and_a_leased_partition_counts_as_in_use() {
        let temp = tempfile::tempdir().unwrap();
        let lease = temp.path().join("snapshot.lease");
        let reader = lock_file(&lease).unwrap();
        reader.lock_shared().unwrap();
        assert!(lock_all(temp.path(), true).unwrap().is_none());
        drop(reader);
        let held = eventually(|| lock_all(temp.path(), true).unwrap());
        // While prune holds the partition, a new reader cannot lease it.
        assert!(try_lock(&lease).unwrap().is_none());
        drop(held);
        drop(eventually(|| try_lock(&lease).unwrap()));
        // A dry run keeps nothing locked.
        assert!(eventually(|| lock_all(temp.path(), false).unwrap()).is_empty());
        assert!(try_lock(&lease).unwrap().is_some());
    }

    #[test]
    fn the_partition_lock_excludes_prune_and_makes_new_readers_wait() {
        let temp = tempfile::tempdir().unwrap();
        let cache = RepoCache::new(temp.path().to_path_buf(), AuthConfig::default());
        let base = cache.root.join("v3").join("a".repeat(64));
        std::fs::create_dir_all(&base).unwrap();
        let soon = || Instant::now() + Duration::from_millis(100);
        // A reader (or job) holding the partition keeps prune out, even when the
        // directory has no lock files for prune to find.
        let reader = partition_guard(&cache.root, &base, soon()).unwrap();
        let report = cache.prune(Duration::ZERO, false).unwrap();
        assert_eq!((report.removed.len(), report.in_use), (0, 1));
        assert!(base.is_dir());
        drop(reader);
        // While prune owns the partition, a new reader waits, then gives up.
        let exclusive = eventually(|| try_lock(&partition_lock_path(&cache.root, &base)).unwrap());
        assert!(matches!(
            partition_guard(&cache.root, &base, soon()),
            Err(AIexError::RefreshPending)
        ));
        drop(exclusive);
        let report = eventually(|| {
            let report = cache.prune(Duration::ZERO, false).unwrap();
            (report.removed.len() == 1).then_some(report)
        });
        assert_eq!(report.in_use, 0);
        assert!(!base.exists());
        // Afterwards the partition can be used again from scratch.
        let _again = partition_guard(&cache.root, &base, soon()).unwrap();
    }
}
