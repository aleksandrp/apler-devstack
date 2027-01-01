//! Manage a block in the hosts file. Try writing directly first.
//! On access denied, retry in an elevated process.
//! Only prompt for elevation when the block needs an update.

use std::path::PathBuf;

use anyhow::{bail, Result};

use crate::{paths::Paths, site::Site};

pub(crate) const BEGIN: &str = "# >>> devstack (managed block, do not edit) >>>";
// Recognize the marker written by earlier releases.
pub(crate) const LEGACY_BEGIN: &str = "# >>> devstack (\u{443}\u{43f}\u{440}\u{430}\u{432}\u{43b}\u{44f}\u{435}\u{43c}\u{44b}\u{439} \u{431}\u{43b}\u{43e}\u{43a}, \u{43d}\u{435} \u{440}\u{435}\u{434}\u{430}\u{43a}\u{442}\u{438}\u{440}\u{443}\u{439}\u{442}\u{435}) >>>";
const END: &str = "# <<< devstack <<<";

pub fn hosts_path() -> PathBuf {
    if let Some(p) = std::env::var_os("DEVSTACK_HOSTS") {
        return p.into();
    }
    if cfg!(windows) {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        PathBuf::from(root).join(r"System32\drivers\etc\hosts")
    } else {
        PathBuf::from("/etc/hosts")
    }
}

/// Valid local names end in .test and use only a-z, 0-9, hyphens, and dots.
pub fn valid_domain(d: &str) -> bool {
    d.ends_with(".test")
        && d.len() > 5
        && d.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
        && !d.starts_with('.')
        && !d.contains("..")
}

pub fn site_domains(paths: &Paths) -> Vec<String> {
    let (sites, damaged) = Site::load_valid(paths);
    let mut v: Vec<String> = sites.into_iter().map(|s| s.domain).collect();
    if !damaged.is_empty() {
        // The domain of a damaged site is unknown, so keep every domain that is already in the block.
        v.extend(block_domains(&read_hosts().unwrap_or_default()));
    }
    v.retain(|d| valid_domain(d));
    v.sort();
    v.dedup();
    v
}

/// Domains listed in the managed block.
fn block_domains(content: &str) -> Vec<String> {
    content.lines().map(str::trim)
        .skip_while(|l| !matches!(*l, BEGIN | LEGACY_BEGIN)).skip(1)
        .take_while(|l| *l != END)
        .filter_map(|l| l.split_whitespace().nth(1)).map(str::to_string).collect()
}

/// Return the hosts contents with an up-to-date managed block. Applying it twice has no effect.
pub fn apply_block(content: &str, domains: &[String]) -> String {
    let crlf = content.contains("\r\n") || (cfg!(windows) && !content.contains('\n'));
    let nl = if crlf { "\r\n" } else { "\n" };

    let mut lines: Vec<&str> = content.lines().collect();
    if let (Some(b), Some(e)) = (lines.iter().position(|l| matches!(l.trim(), BEGIN | LEGACY_BEGIN)), lines.iter().position(|l| l.trim() == END)) {
        if b < e {
            lines.drain(b..=e);
        }
    }
    while lines.last().map_or(false, |l| l.trim().is_empty()) {
        lines.pop();
    }

    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    if !domains.is_empty() {
        if !out.is_empty() {
            out.push(String::new());
        }
        out.push(BEGIN.to_string());
        out.extend(domains.iter().map(|d| format!("127.0.0.1 {d}")));
        out.push(END.to_string());
    }
    if out.is_empty() {
        return String::new();
    }
    out.join(nl) + nl
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Unchanged,
    Written,
    Elevated,
}

fn read_hosts() -> Result<String> {
    let path = hosts_path();
    match std::fs::read(&path) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| {
            anyhow::anyhow!("{} is not UTF-8. Add the domains manually (127.0.0.1 name.test)", path.display())
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}

/// Synchronize hosts with the site list, requesting elevation only when required.
pub fn sync(paths: &Paths) -> Result<Outcome> {
    let current = read_hosts()?;
    let wanted = apply_block(&current, &site_domains(paths));
    if wanted == current {
        return Ok(Outcome::Unchanged);
    }
    match std::fs::write(hosts_path(), &wanted) {
        Ok(()) => Ok(Outcome::Written),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            elevate_apply(paths)?;
            if read_hosts()? != wanted {
                bail!("The hosts file did not change after elevation");
            }
            Ok(Outcome::Elevated)
        }
        Err(e) => Err(e.into()),
    }
}

/// Run in an elevated process (apler-ds elevated-hosts-apply --root ...).
pub fn apply_elevated(root: PathBuf) -> Result<()> {
    let paths = Paths { root };
    let current = read_hosts()?;
    std::fs::write(hosts_path(), apply_block(&current, &site_domains(&paths)))?;
    Ok(())
}

#[cfg(windows)]
fn elevate_apply(paths: &Paths) -> Result<()> {
    let exe = std::env::current_exe()?;
    let q = |s: &str| s.replace('\'', "''");
    let script = format!(
        "try {{ $p = Start-Process -FilePath '{exe}' -ArgumentList 'elevated-hosts-apply','--root','\"{root}\"' \
         -Verb RunAs -Wait -PassThru -WindowStyle Hidden; exit $p.ExitCode }} catch {{ exit 1223 }}",
        exe = q(&exe.to_string_lossy()),
        root = q(&paths.root.to_string_lossy()),
    );
    let mut ps = std::process::Command::new("powershell");
    crate::util::hide_window(&mut ps);
    let status = ps.args(["-NoProfile", "-NonInteractive", "-Command", &script]).status()?;
    match status.code() {
        Some(0) => Ok(()),
        Some(1223) => bail!("The elevation request was declined. The hosts file was not changed"),
        c => bail!("Could not update the hosts file after elevation (exit code {c:?})"),
    }
}

#[cfg(not(windows))]
fn elevate_apply(_paths: &Paths) -> Result<()> {
    bail!("No write access to {}", hosts_path().display())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn block_is_added_replaced_and_idempotent() {
        let orig = "127.0.0.1 localhost\n::1 localhost\n";
        let a = apply_block(orig, &d(&["a.test", "b.test"]));
        assert!(a.starts_with("127.0.0.1 localhost\n::1 localhost\n\n# >>> devstack"));
        assert!(a.contains("127.0.0.1 a.test\n127.0.0.1 b.test\n# <<< devstack"));
        assert_eq!(apply_block(&a, &d(&["a.test", "b.test"])), a, "Reapplying the same block must not change the file");

        let b = apply_block(&a, &d(&["c.test"]));
        let old = a.replace(BEGIN, LEGACY_BEGIN);
        assert_eq!(apply_block(&old, &d(&["c.test"])), b);
        assert!(b.contains("c.test") && !b.contains("a.test"));
        assert!(b.starts_with(orig), "Preserve entries outside the managed block");

        assert_eq!(block_domains(&a), ["a.test", "b.test"]);
        assert!(block_domains(orig).is_empty());

        assert_eq!(apply_block(&b, &[]), orig, "Remove the whole block if there are no sites");
    }

    #[test]
    fn crlf_is_preserved() {
        let orig = "127.0.0.1 localhost\r\n";
        let a = apply_block(orig, &d(&["a.test"]));
        assert!(a.contains("\r\n127.0.0.1 a.test\r\n"));
        assert!(!a.replace("\r\n", "").contains('\n'), "Do not mix line ending styles");
        assert_eq!(apply_block(&a, &d(&["a.test"])), a);
    }

    #[test]
    fn empty_file_and_domain_validation() {
        assert_eq!(apply_block("", &[]), "");
        assert!(apply_block("", &d(&["a.test"])).starts_with(BEGIN));
        assert!(valid_domain("my-shop.test"));
        for bad in ["evil.com", "a b.test", "x.test\n1.1.1.1 y", ".test", "a..test", "Shop.test"] {
            assert!(!valid_domain(bad), "{bad}");
        }
    }
}
