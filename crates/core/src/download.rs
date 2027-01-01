use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use reqwest::blocking::Client;
use sha2::{Digest, Sha256};

pub fn http_client() -> Result<Client> {
    Ok(Client::builder().user_agent("devstack/0.1").build()?)
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Download to dir and verify SHA-256. Reuse an existing file if its checksum matches.
/// If no checksum is supplied, print the computed value for the manifest.
pub fn fetch(client: &Client, url: &str, dir: &Path, sha256: Option<&str>) -> Result<PathBuf> {
    fetch_opts(client, url, dir, sha256, true)
}

/// Like fetch, with optional suppression of the missing-checksum warning.
pub fn fetch_opts(client: &Client, url: &str, dir: &Path, sha256: Option<&str>, warn_no_hash: bool) -> Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let url_path = reqwest::Url::parse(url)?;
    let name = url_path.path_segments().and_then(|mut segments| segments.next_back())
        .filter(|name| !name.is_empty()).unwrap_or("download.bin");
    let target = dir.join(name);

    if let (true, Some(exp)) = (target.exists(), sha256) {
        if sha256_file(&target)?.eq_ignore_ascii_case(exp) {
            return Ok(target);
        }
    }

    let part = dir.join(format!("{name}.part"));
    let mut resp = client.get(url).send()?.error_for_status().with_context(|| format!("GET {url}"))?;
    let mut file = File::create(&part)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
    }
    drop(file);

    let got = hex::encode(hasher.finalize());
    match sha256 {
        Some(exp) if !got.eq_ignore_ascii_case(exp) => {
            let _ = fs::remove_file(&part);
            bail!("SHA-256 mismatch for {url}\n  expected: {exp}\n  actual:   {got}");
        }
        None if warn_no_hash => eprintln!("Warning: no expected SHA-256. Computed checksum: {got}"),
        None => {}
        _ => {}
    }
    fs::rename(&part, &target)?;
    Ok(target)
}

/// First word of a checksum file such as "<hash>  archive.zip", if it is a hash of the given length.
pub fn parse_checksum(text: &str, length: usize) -> Option<String> {
    let word = text.split_whitespace().next()?;
    (word.len() == length && word.bytes().all(|c| c.is_ascii_hexdigit())).then(|| word.to_lowercase())
}

/// Read a published checksum. Fail instead of skipping verification when it is unavailable.
pub fn fetch_checksum(client: &Client, url: &str, length: usize) -> Result<String> {
    let text = client.get(url).send()?.error_for_status().with_context(|| format!("GET {url}"))?.text()?;
    parse_checksum(&text, length).with_context(|| format!("{url} does not contain a checksum"))
}

/// Check a file against a published SHA-1, for vendors that offer nothing stronger. Remove it on a mismatch.
pub fn verify_sha1(path: &Path, expected: &str) -> Result<()> {
    let mut hasher = sha1::Sha1::new();
    io::copy(&mut File::open(path)?, &mut hasher)?;
    if !hex::encode(hasher.finalize()).eq_ignore_ascii_case(expected) {
        let _ = fs::remove_file(path);
        bail!("SHA-1 mismatch for {}. Retry the download", path.display());
    }
    Ok(())
}

/// Return the common top-level directory if all entries are in it.
fn detect_top_dir(archive: &zip::ZipArchive<File>) -> Option<String> {
    let mut top: Option<String> = None;
    for name in archive.file_names() {
        let (first, rest) = name.split_once('/')?;
        if first.is_empty() || (rest.is_empty() && !name.ends_with('/')) {
            return None;
        }
        match &top {
            None => top = Some(first.to_string()),
            Some(t) if t == first => {}
            Some(_) => return None,
        }
    }
    top
}

/// Extract ZIP files and reject path traversal. strip_prefix removes a top-level directory such as Apache24.
/// Use auto to detect a common top-level directory.
pub fn extract_zip(zip_path: &Path, dest: &Path, strip_prefix: Option<&str>) -> Result<()> {
    let mut archive = zip::ZipArchive::new(File::open(zip_path)?)?;
    fs::create_dir_all(dest)?;
    let detected = match strip_prefix {
        Some("auto") => detect_top_dir(&archive),
        Some(p) => Some(p.to_string()),
        None => None,
    };
    let strip_prefix = detected.as_deref();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else { continue };
        let rel = match strip_prefix {
            Some(p) => match rel.strip_prefix(p) {
                Ok(r) => r.to_path_buf(),
                Err(_) => continue,
            },
            None => rel,
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let out = dest.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&out)?;
        } else {
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            io::copy(&mut entry, &mut File::create(&out)?)?;
        }
    }
    Ok(())
}

/// Extract the named file from any archive depth to dest_file.
pub fn extract_file_named(zip_path: &Path, name: &str, dest_file: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(File::open(zip_path)?)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let matches = entry
            .enclosed_name()
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().eq_ignore_ascii_case(name)))
            .unwrap_or(false);
        if matches && !entry.is_dir() {
            if let Some(parent) = dest_file.parent() {
                fs::create_dir_all(parent)?;
            }
            io::copy(&mut entry, &mut File::create(dest_file)?)?;
            return Ok(());
        }
    }
    bail!("Archive {} does not contain {name}", zip_path.display())
}

/// Find the latest matching ZIP filename in Downloads, such as httpd-*.zip.
pub fn find_in_downloads(prefix: &str, contains: &str) -> Option<PathBuf> {
    let dir = dirs::download_dir()?;
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            n.starts_with(prefix) && n.contains(contains) && n.ends_with(".zip")
        })
        .collect();
    found.sort_by_cached_key(|p| crate::util::version_key(&p.file_name().unwrap_or_default().to_string_lossy()));
    found.pop()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_are_parsed_and_enforced() {
        let hash = "a".repeat(64);
        assert_eq!(parse_checksum(&format!("{hash}  cacert.pem\n"), 64), Some(hash));
        assert_eq!(parse_checksum("<html>404</html>", 64), None);

        let file = std::env::temp_dir().join(format!("ds-test-{}-sha1", std::process::id()));
        fs::write(&file, "abc").unwrap();
        verify_sha1(&file, "a9993e364706816aba3e25717850c26c9cd0d89d").unwrap();
        assert!(verify_sha1(&file, &"0".repeat(40)).is_err());
        assert!(!file.exists());
    }
}
