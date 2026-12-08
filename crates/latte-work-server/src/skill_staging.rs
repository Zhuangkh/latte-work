//! Recover only marked, unlocked Skill import scratch directories.
use crate::skill_worker::Budget;
use anyhow::{Result, bail};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

fn open_lease(path: &Path, create: bool) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // OPEN_REPARSE_POINT; share deletion so cleanup can unlink its own lease.
        options.custom_flags(0x0020_0000).share_mode(0x0000_0007);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || latte_work_platform::fs::is_link(&metadata) {
        return Err(std::io::Error::other("stage lease must be a regular file"));
    }
    Ok(file)
}
const LEASE: &str = ".latte-work-stage";
const MARKER: &[u8] = b"latte-work-skill-stage-v1\n";
pub struct Staging {
    // Remove the scratch tree while its lease is still locked.
    directory: tempfile::TempDir,
    _lease: File,
}
fn check(budget: Option<&Budget>) -> Result<()> {
    budget.map_or(Ok(()), Budget::check)
}
impl Staging {
    pub fn new(parent: &Path, prefix: &str, budget: Option<&Budget>) -> Result<Self> {
        check(budget)?;
        let mut recovered = 0;
        for entry in std::fs::read_dir(parent)?.take(512) {
            check(budget)?;
            let entry = entry?;
            let name = entry.file_name();
            let Some(suffix) = name.to_str().and_then(|name| name.strip_prefix(prefix)) else {
                continue;
            };
            if suffix.len() != 6
                || !suffix.bytes().all(|b| b.is_ascii_alphanumeric())
                || !entry.file_type()?.is_dir()
                || latte_work_platform::fs::is_link(&entry.path().symlink_metadata()?)
            {
                continue;
            }
            let Ok(mut lease) = open_lease(&entry.path().join(LEASE), false) else {
                continue;
            };
            if !lease.metadata()?.is_file()
                || lease.metadata()?.len() != MARKER.len() as u64
                || lease.try_lock().is_err()
            {
                continue;
            }
            let mut marker = [0; MARKER.len()];
            lease.read_exact(&mut marker)?;
            if marker != MARKER {
                continue;
            }
            remove(&entry.path(), 0, &mut 0, budget)?;
            recovered += 1;
            if recovered == 8 {
                break;
            }
        }
        check(budget)?;
        let directory = tempfile::Builder::new().prefix(prefix).tempdir_in(parent)?;
        let mut lease = open_lease(&directory.path().join(LEASE), true)?;
        lease.try_lock()?;
        lease.write_all(MARKER)?;
        Ok(Self {
            directory,
            _lease: lease,
        })
    }
    pub fn path(&self) -> &Path {
        self.directory.path()
    }
}
fn remove(path: &Path, depth: usize, count: &mut usize, budget: Option<&Budget>) -> Result<()> {
    check(budget)?;
    if depth > 10 {
        bail!("技能暂存目录层数异常，请手动核对：{}", path.display());
    }
    #[cfg(windows)]
    clear_readonly(path, &path.symlink_metadata()?)?;
    for entry in std::fs::read_dir(path)? {
        check(budget)?;
        let entry = entry?;
        if depth == 0 && entry.file_name() == LEASE {
            continue;
        }
        *count += 1;
        if *count > 516 {
            bail!("技能暂存目录项数异常，请手动核对：{}", path.display());
        }
        let metadata = entry.path().symlink_metadata()?;
        if latte_work_platform::fs::is_link(&metadata) {
            if metadata.is_dir() {
                std::fs::remove_dir(entry.path())?;
            } else {
                std::fs::remove_file(entry.path())?;
            }
        } else if metadata.is_dir() {
            remove(&entry.path(), depth + 1, count, budget)?;
        } else {
            #[cfg(windows)]
            clear_readonly(&entry.path(), &metadata)?;
            std::fs::remove_file(entry.path())?;
        }
    }
    check(budget)?;
    // Keep the marker until payload removal succeeds, so cancellation is recoverable.
    if depth == 0 {
        std::fs::remove_file(path.join(LEASE))?;
    }
    std::fs::remove_dir(path)?;
    Ok(())
}

#[cfg(windows)]
fn clear_readonly(path: &Path, metadata: &std::fs::Metadata) -> Result<()> {
    let mut permissions = metadata.permissions();
    if permissions.readonly() {
        #[expect(
            clippy::permissions_set_readonly_false,
            reason = "Windows FILE_ATTRIBUTE_READONLY"
        )]
        permissions.set_readonly(false);
        use std::os::windows::fs::OpenOptionsExt;
        // Open the entry itself, including directories, without following a replacement link.
        std::fs::OpenOptions::new()
            .access_mode(0x0100) // FILE_WRITE_ATTRIBUTES
            .custom_flags(0x0200_0000 | 0x0020_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
            .open(path)?
            .set_permissions(permissions)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn removes_readonly_staged_files_and_directories() {
        let parent = tempfile::tempdir().unwrap();
        let stage = parent.path().join("stage");
        let folder = stage.join("skill");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(stage.join(LEASE), []).unwrap();
        let file = folder.join("SKILL.md");
        std::fs::write(&file, "skill").unwrap();
        for path in [&file, &folder] {
            let mut permissions = path.metadata().unwrap().permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(path, permissions).unwrap();
        }
        remove(&stage, 0, &mut 0, None).unwrap();
        assert!(!stage.exists());
    }
    #[cfg(unix)]
    #[test]
    fn recovers_abandoned_stages_but_preserves_active_unmarked_and_linked_paths() {
        let parent = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("keep"), "preserve").unwrap();
        let active = Staging::new(parent.path(), "skill-upload-", None).unwrap();
        let abandoned = Staging::new(parent.path(), "skill-upload-", None).unwrap();
        std::fs::write(abandoned.path().join("partial"), "scratch").unwrap();
        std::os::unix::fs::symlink(outside.path(), abandoned.path().join("reference")).unwrap();
        let Staging {
            directory,
            _lease: lease,
        } = abandoned;
        let abandoned = directory.keep();
        drop(lease);
        let unmarked = tempfile::Builder::new()
            .prefix("skill-upload-")
            .tempdir_in(parent.path())
            .unwrap();
        let linked = parent.path().join("skill-upload-ABCDEF");
        std::os::unix::fs::symlink(outside.path(), &linked).unwrap();
        // Concurrent process spawning can briefly retain the dropped lease.
        // Recovery must skip a locked stage and retry it on a later import.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let fresh = loop {
            let fresh = Staging::new(parent.path(), "skill-upload-", None).unwrap();
            assert!(active.path().exists());
            assert!(unmarked.path().exists());
            assert!(linked.symlink_metadata().unwrap().file_type().is_symlink());
            assert!(outside.path().join("keep").exists());
            if !abandoned.exists() {
                break fresh;
            }
            assert!(abandoned.join(LEASE).exists());
            assert!(abandoned.join("partial").exists());
            drop(fresh);
            assert!(
                std::time::Instant::now() < deadline,
                "abandoned lease never became recoverable"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(!abandoned.exists());
        assert!(active.path().exists());
        assert!(unmarked.path().exists());
        assert!(linked.symlink_metadata().unwrap().file_type().is_symlink());
        assert!(outside.path().join("keep").exists());
        assert!(fresh.path().exists());
    }
    #[test]
    fn bounds_recovery_work_and_keeps_the_marker_for_a_later_retry() {
        let parent = tempfile::tempdir().unwrap();
        let Staging {
            directory,
            _lease: lease,
        } = Staging::new(parent.path(), "stage-", None).unwrap();
        for n in 0..517 {
            std::fs::write(directory.path().join(format!("item-{n}")), []).unwrap();
        }
        let abandoned = directory.keep();
        drop(lease);
        // A lease can remain temporarily busy (for example, across a concurrent
        // process spawn). Skipping that lease is valid; deleting all 517 items
        // without reaching the recovery bound is not.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let error = loop {
            match Staging::new(parent.path(), "stage-", None) {
                Err(error) => break error,
                Ok(fresh) => {
                    assert!(abandoned.exists(), "recovery exceeded its item bound");
                    drop(fresh);
                    assert!(
                        std::time::Instant::now() < deadline,
                        "lease never became recoverable"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        };
        assert!(error.to_string().contains("目录项数异常"), "{error:#}");
        assert!(abandoned.join(LEASE).exists());
        assert_eq!(std::fs::read_dir(&abandoned).unwrap().count(), 2);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while abandoned.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "recovery never resumed"
            );
            drop(Staging::new(parent.path(), "stage-", None).unwrap());
            if abandoned.exists() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        assert!(!abandoned.exists());
    }
    #[test]
    fn cleanup_respects_cancellation_and_keeps_recovery_marker() {
        let parent = tempfile::tempdir().unwrap();
        let Staging {
            directory,
            _lease: lease,
        } = Staging::new(parent.path(), "stage-", None).unwrap();
        let abandoned = directory.keep();
        drop(lease);
        let budget = Budget::new(std::time::Duration::ZERO);
        assert!(Staging::new(parent.path(), "stage-", Some(&budget)).is_err());
        assert!(abandoned.join(LEASE).exists());
        assert!(Staging::new(parent.path(), "stage-", None).is_ok());
        assert!(!abandoned.exists());
    }
}
