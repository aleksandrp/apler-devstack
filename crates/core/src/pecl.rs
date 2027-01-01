//! Install Windows PHP extensions from www.php.net/~windows/pecl/releases.

use std::path::Path;

use anyhow::{bail, Context, Result};
use reqwest::blocking::Client;

use crate::{download, paths::Paths, php};

pub const BASE: &str = "https://www.php.net/~windows/pecl/releases/";

/// Extract href values from the HTML directory listing.
pub fn parse_hrefs(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(i) = rest.find("href=\"") {
        rest = &rest[i + 6..];
        if let Some(j) = rest.find('"') {
            out.push(rest[..j].to_string());
            rest = &rest[j..];
        }
    }
    out
}

fn version_key(v: &str) -> Vec<u64> {
    v.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).filter_map(|p| p.parse().ok()).collect()
}

/// List version directories with stable releases first, newest first, then prereleases.
pub fn pick_versions(hrefs: &[String]) -> Vec<String> {
    let mut vers: Vec<String> = hrefs
        .iter()
        .filter(|h| h.ends_with('/') && !h.starts_with(['?', '/', '.']) && h.chars().next().map_or(false, |c| c.is_ascii_digit()))
        .map(|h| h.trim_end_matches('/').to_string())
        .collect();
    vers.sort();
    vers.dedup();
    let (mut stable, mut pre): (Vec<String>, Vec<String>) = vers.into_iter().partition(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'));
    stable.sort_by(|a, b| version_key(b).cmp(&version_key(a)));
    pre.sort_by(|a, b| version_key(b).cmp(&version_key(a)));
    stable.extend(pre);
    stable
}

/// NTS x64 archive name for the selected PHP branch and compiler.
pub fn find_zip(hrefs: &[String], ext: &str, ver: &str, branch: &str, vs: &str) -> Option<String> {
    let want = format!("php_{ext}-{ver}-{branch}-nts-{vs}-x64.zip");
    hrefs.iter().find(|h| **h == want).cloned()
}

/// Put php_<ext>.dll in ext and dependency DLLs beside php.exe.
pub fn extract_dlls(zip_path: &Path, php_dir: &Path, ext: &str) -> Result<Vec<String>> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip_path)?)?;
    let mut placed = Vec::new();
    let main = format!("php_{ext}.dll");
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(name) = entry.enclosed_name().and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string())) else { continue };
        if entry.is_dir() || !name.to_lowercase().ends_with(".dll") {
            continue;
        }
        let dest = if name.eq_ignore_ascii_case(&main) { php_dir.join("ext").join(&name) } else { php_dir.join(&name) };
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::io::copy(&mut entry, &mut std::fs::File::create(&dest)?)?;
        placed.push(name);
    }
    if !placed.iter().any(|n| n.eq_ignore_ascii_case(&main)) {
        bail!("The archive does not contain {main}");
    }
    Ok(placed)
}

fn get_text(client: &Client, url: &str) -> Result<String> {
    Ok(client.get(url).send()?.error_for_status().with_context(|| url.to_string())?.text()?)
}

struct Build {
    branch: String,
    version: String,
    file: String,
}

fn compatible_builds(
    paths: &Paths,
    client: &Client,
    ext: &str,
    branches: &[String],
    preferred: Option<&str>,
) -> Result<(Vec<Build>, Vec<String>)> {
    if ext.is_empty() || !ext.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
        bail!("Use ASCII letters, digits, and underscores in the extension name, for example imagick, redis, or xdebug");
    }
    let mut remaining: Vec<_> = branches.iter().map(|branch| (branch, php::build_tag(paths, branch))).collect();
    let mut builds = Vec::new();
    if remaining.is_empty() {
        return Ok((builds, Vec::new()));
    }
    let listing = get_text(client, &format!("{BASE}{ext}/"))
        .with_context(|| format!("Could not read the PECL directory for {ext}"))?;
    let versions: Vec<_> = pick_versions(&parse_hrefs(&listing)).into_iter().take(8).collect();
    if versions.is_empty() {
        bail!("PECL has no releases for {ext}");
    }
    for ver in &versions {
        let listing = parse_hrefs(&get_text(client, &format!("{BASE}{ext}/{ver}/"))?);
        remaining.retain(|(branch, vs)| {
            let Some(file) = find_zip(&listing, ext, ver, branch, vs) else { return true };
            builds.push(Build { branch: (*branch).clone(), version: ver.clone(), file });
            false
        });
        if builds.iter().any(|build| Some(build.branch.as_str()) == preferred) || remaining.is_empty() {
            break;
        }
    }
    Ok((builds, versions))
}

pub fn compatible_branches(paths: &Paths, client: &Client, ext: &str, branch: &str) -> Result<Vec<String>> {
    let branches = php::installed_branches(paths);
    let (builds, _) = compatible_builds(paths, client, ext, &branches, Some(branch))?;
    Ok(branches.into_iter().rev().filter(|branch| builds.iter().any(|build| build.branch == *branch)).collect())
}

pub fn install(paths: &Paths, client: &Client, ext: &str, branch: &str) -> Result<String> {
    if php::installed_version(paths, branch).is_none() {
        bail!("PHP {branch} is not installed (apler-ds php install {branch})");
    }
    let (builds, versions) = compatible_builds(paths, client, ext, &[branch.to_string()], None)?;
    let Some(Build { version, file, .. }) = builds.into_iter().next() else {
        let vs = php::build_tag(paths, branch);
        bail!("No PECL build of {ext} for PHP {branch} ({vs}, NTS x64) among recent releases ({})", versions.join(", "));
    };
    let zip = download::fetch_opts(client, &format!("{BASE}{ext}/{version}/{file}"), &paths.downloads(), None, false)?;
    let placed = extract_dlls(&zip, &paths.php_dir(branch), ext)?;
    Ok(format!("Installed {ext} {version} for PHP {branch} ({} DLL files). Enable it in the PHP profile.", placed.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const LISTING: &str = r#"<html><body><pre><a href="?C=N&amp;O=D">Name</a><a href="/~windows/pecl/releases/">Parent Directory</a>
<a href="3.7.0/">3.7.0/</a> <a href="3.8.0RC1/">3.8.0RC1/</a> <a href="3.8.1/">3.8.1/</a> <a href="3.10.0/">3.10.0/</a> <a href="3.8.0/">3.8.0/</a></pre></body></html>"#;

    #[test]
    fn versions_are_sorted_numerically_with_prereleases_last() {
        let v = pick_versions(&parse_hrefs(LISTING));
        assert_eq!(v, ["3.10.0", "3.8.1", "3.8.0", "3.7.0", "3.8.0RC1"]);
    }

    #[test]
    fn zip_name_matches_branch_thread_safety_and_compiler() {
        let hrefs: Vec<String> = [
            "php_imagick-3.8.1-8.2-nts-vs16-x64.zip",
            "php_imagick-3.8.1-8.2-ts-vs16-x64.zip",
            "php_imagick-3.8.1-8.4-nts-vs17-x64.zip",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(find_zip(&hrefs, "imagick", "3.8.1", "8.2", "vs16").as_deref(), Some("php_imagick-3.8.1-8.2-nts-vs16-x64.zip"));
        assert_eq!(find_zip(&hrefs, "imagick", "3.8.1", "8.3", "vs16"), None);
        assert_eq!(find_zip(&hrefs, "imagick", "3.8.1", "8.2", "vs17"), None);
    }

    #[test]
    fn dlls_are_split_between_ext_and_php_dir() {
        let root = std::env::temp_dir().join(format!("ds-test-{}-pecl", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let zip_path = root.join("x.zip");
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let mut z = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        for n in ["php_imagick.dll", "CORE_RL_MagickCore_.dll", "readme.txt", "sub/IM_MOD_RL_png_.dll"] {
            z.start_file(n, opts).unwrap();
            z.write_all(b"x").unwrap();
        }
        z.finish().unwrap();
        let php_dir = root.join("php");
        let placed = extract_dlls(&zip_path, &php_dir, "imagick").unwrap();
        assert_eq!(placed.len(), 3);
        assert!(php_dir.join("ext/php_imagick.dll").exists() && php_dir.join("CORE_RL_MagickCore_.dll").exists() && php_dir.join("IM_MOD_RL_png_.dll").exists());
        assert!(!php_dir.join("readme.txt").exists());
        assert!(extract_dlls(&zip_path, &php_dir, "redis").is_err(), "An archive without php_redis.dll is invalid");
    }
}
