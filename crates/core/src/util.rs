//! Shared helpers.

use std::cell::Cell;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

use crate::paths::Paths;

/// Hide the console window of the child process on Windows. Otherwise the GUI briefly flashes
/// a console window when launching tools such as certutil, PowerShell, or netstat.
pub fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Replace a file in one step so a crash or a full disk never leaves a half-written configuration.
pub fn write_atomic(target: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    let name = target.file_name().context("Missing file name")?.to_string_lossy();
    let temporary = target.with_file_name(format!("{name}.{}-{:?}.tmp", std::process::id(), std::thread::current().id()));
    let result = std::fs::write(&temporary, data).and_then(|_| std::fs::rename(&temporary, target));
    if let Err(error) = result {
        let _ = std::fs::remove_file(temporary);
        return Err(error).with_context(|| format!("Could not write {}", target.display()));
    }
    Ok(())
}

/// Numeric components of a version such as 11.4.10 or 8.3.36-1.
pub fn version_key(version: &str) -> Vec<u64> {
    version.split(|c: char| !c.is_ascii_digit()).filter_map(|part| part.parse().ok()).collect()
}

/// Put a prepared directory in place of an installed one. The old directory is moved aside first,
/// so a program that still uses it causes an error instead of a half-replaced installation.
pub fn replace_dir(staging: &Path, dest: &Path) -> Result<()> {
    let name = dest.file_name().context("Missing directory name")?.to_string_lossy();
    let old = dest.with_file_name(format!("{name}.old"));
    if dest.exists() {
        if old.exists() {
            std::fs::remove_dir_all(&old).with_context(|| format!("Could not remove {}", old.display()))?;
        }
        std::fs::rename(dest, &old)
            .with_context(|| format!("{} is in use. Stop the programs that use it and retry", dest.display()))?;
    }
    if let Err(error) = std::fs::rename(staging, dest) {
        if old.exists() {
            let _ = std::fs::rename(&old, dest);
        }
        return Err(error).with_context(|| format!("Could not move {} to {}", staging.display(), dest.display()));
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Finish or undo a replacement interrupted between the two renames of replace_dir.
pub fn recover_dir(dest: &Path) {
    if let Some(name) = dest.file_name() {
        let old = dest.with_file_name(format!("{}.old", name.to_string_lossy()));
        if !dest.exists() && old.exists() {
            let _ = std::fs::rename(old, dest);
        }
    }
}

thread_local! {
    static LOCK_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Held while services or generated configuration change.
pub struct OperationLock {
    _file: Option<std::fs::File>,
}

impl Drop for OperationLock {
    fn drop(&mut self) {
        LOCK_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

/// Serialize changes between the window and apler-ds, which are separate processes.
/// Nested calls in one thread reuse the lock that the outer call holds.
pub fn operation_lock(paths: &Paths) -> Result<OperationLock> {
    let file = if LOCK_DEPTH.with(Cell::get) == 0 {
        std::fs::create_dir_all(paths.run_dir())?;
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false)
            .open(paths.run_dir().join("operation.lock"))?;
        file.lock().context("Could not lock the Devstack configuration")?;
        Some(file)
    } else {
        None
    };
    LOCK_DEPTH.with(|depth| depth.set(depth.get() + 1));
    Ok(OperationLock { _file: file })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> Paths {
        let root = std::env::temp_dir().join(format!("ds-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Paths { root }
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(version_key("8.4.11") > version_key("8.4.9"));
        assert!(version_key("11.4.10") > version_key("11.4.9"));
        assert!(version_key("8.3.36-2") > version_key("8.3.36-1"));
    }

    #[test]
    fn replacement_keeps_the_old_directory_on_failure() {
        let p = tmp("replace-dir");
        let dest = p.root.join("8.3");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("old"), "").unwrap();
        assert!(replace_dir(&p.root.join("missing"), &dest).is_err());
        assert!(dest.join("old").exists());

        let staging = p.root.join("8.3.new");
        std::fs::create_dir(&staging).unwrap();
        std::fs::write(staging.join("new"), "").unwrap();
        replace_dir(&staging, &dest).unwrap();
        assert!(dest.join("new").exists() && !dest.join("old").exists() && !p.root.join("8.3.old").exists());

        std::fs::rename(&dest, p.root.join("8.3.old")).unwrap();
        recover_dir(&dest);
        assert!(dest.join("new").exists());
    }

    #[test]
    fn operation_lock_is_reentrant_and_excludes_others() {
        let p = tmp("oplock");
        let outer = operation_lock(&p).unwrap();
        drop(operation_lock(&p).unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let other = p.clone();
        let thread = std::thread::spawn(move || {
            let _lock = operation_lock(&other).unwrap();
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(std::time::Duration::from_millis(200)).is_err(), "Another holder must wait");
        drop(outer);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        thread.join().unwrap();
    }
}
