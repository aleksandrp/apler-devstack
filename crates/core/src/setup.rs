//! Add the bin directory containing apler-ds.exe and php, Composer, and WP-CLI shims to PATH.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::{paths::Paths, shim};

/// Create hard links or copies of the executable in bin named apler-ds, php, composer, and wp.
pub fn link_shims(paths: &Paths, exe: &Path) -> Result<Vec<PathBuf>> {
    let bin = paths.bin_dir();
    std::fs::create_dir_all(&bin)?;
    remove_replaced(&bin);
    let mut out = Vec::new();
    for name in std::iter::once("apler-ds").chain(shim::TOOLS.iter().copied()) {
        let target = bin.join(format!("{name}{}", if cfg!(windows) { ".exe" } else { "" }));
        if target == exe {
            out.push(target);
            continue;
        }
        if target.exists() && std::fs::remove_file(&target).is_err() {
            // Windows cannot delete a running program but can rename it.
            let replaced = (0..100).map(|n| bin.join(format!("{name}-{n}.old"))).find(|path| !path.exists());
            let replaced = replaced.with_context(|| format!("Close programs that use {}", target.display()))?;
            std::fs::rename(&target, &replaced).with_context(|| format!("Could not replace {}", target.display()))?;
        }
        if std::fs::hard_link(exe, &target).is_err() {
            std::fs::copy(exe, &target).with_context(|| format!("Could not copy to {}", target.display()))?;
        }
        out.push(target);
    }
    Ok(out)
}

/// Delete programs that were still running when they were replaced.
pub fn remove_replaced(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.path().extension().is_some_and(|ext| ext == "old") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Prepend the directory to the user PATH unless already present. Return true when added.
/// Use PowerShell to broadcast the environment change and avoid the 1024-character setx limit.
#[cfg(windows)]
pub fn add_to_user_path(dir: &Path) -> Result<bool> {
    let d = dir.to_string_lossy().replace('\'', "''");
    let script = format!(
        "$bin='{d}'; $p=[Environment]::GetEnvironmentVariable('Path','User'); if(-not $p){{$p=''}}; \
         $parts=@($p -split ';' | Where-Object {{ $_ -ne '' }}); \
         if($parts -notcontains $bin){{ [Environment]::SetEnvironmentVariable('Path',((@($bin)+$parts) -join ';'),'User'); 'added' }} else {{ 'present' }}"
    );
    let mut ps = std::process::Command::new("powershell");
    crate::util::hide_window(&mut ps);
    let out = ps.args(["-NoProfile", "-NonInteractive", "-Command", &script]).output().context("Could not run PowerShell")?;
    if !out.status.success() {
        anyhow::bail!("powershell: {}", String::from_utf8_lossy(&out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).contains("added"))
}

#[cfg(not(windows))]
pub fn add_to_user_path(_dir: &Path) -> Result<bool> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launchers_are_replaced_with_the_new_program() {
        let root = std::env::temp_dir().join(format!("ds-test-{}-launchers", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths { root: root.clone() };
        std::fs::create_dir_all(&root).unwrap();
        let exe = root.join("new");
        std::fs::write(&exe, "1").unwrap();
        link_shims(&paths, &exe).unwrap();
        std::fs::write(paths.bin_dir().join("php-0.old"), "").unwrap();
        // The installer creates a new file, so the launchers still point at the old one.
        std::fs::remove_file(&exe).unwrap();
        std::fs::write(&exe, "2").unwrap();
        for path in link_shims(&paths, &exe).unwrap() {
            assert_eq!(std::fs::read_to_string(path).unwrap(), "2");
        }
        assert!(!paths.bin_dir().join("php-0.old").exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_running_launcher_is_moved_aside() {
        let root = std::env::temp_dir().join(format!("ds-test-{}-running", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths { root: root.clone() };
        std::fs::create_dir_all(&root).unwrap();
        // A copy of ping.exe keeps running while the launcher is replaced.
        let ping = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32").join("ping.exe");
        link_shims(&paths, &ping).unwrap();
        let mut child = std::process::Command::new(paths.bin_dir().join("php.exe"))
            .args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let exe = root.join("new.exe");
        std::fs::write(&exe, "2").unwrap();
        let result = link_shims(&paths, &exe);
        let _ = child.kill();
        let _ = child.wait();
        result.unwrap();
        assert_eq!(std::fs::read_to_string(paths.bin_dir().join("php.exe")).unwrap(), "2");
        remove_replaced(&paths.bin_dir());
        assert!(!paths.bin_dir().join("php-0.old").exists());
    }
}
