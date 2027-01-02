//! Apache httpd with mod_fcgid from Apache Lounge, the builds that the PHP project recommends for Windows.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use reqwest::blocking::Client;

use crate::{download, manifest::{self, Manifest}, paths::Paths, util::version_key, vcredist};

const SITE: &str = "https://www.apachelounge.com";
const PAGE: &str = "https://www.apachelounge.com/download/";

/// Apache Lounge publishes no checksums for modules. These were calculated from its files.
/// A module built with an older compiler works in a newer httpd.
const FCGID: &[(&str, &str)] = &[
    ("https://www.apachelounge.com/download/VS18/modules/mod_fcgid-2.3.10-win64-VS18.zip", "a92808ef3069366c8fcc939f5449f119ed4f0e37eda5575d1fe265e6937ab88a"),
    ("https://www.apachelounge.com/download/VS17/modules/mod_fcgid-2.3.10-win64-VS17.zip", "cf3ded8953863c68fc522ee48f516565e67e18b180b9e5b147668c04fa5dc46d"),
];

/// Download and install Apache, mod_fcgid and the Microsoft runtime they need.
/// Explicit archives are used as they are. Archives in Downloads are a fallback if the site is unavailable.
pub fn install(paths: &Paths, client: &Client, httpd: Option<&Path>, fcgid: Option<&Path>) -> Result<PathBuf> {
    paths.ensure()?;
    let m = Manifest::parse(manifest::builtin("apache").expect("built-in manifest"))?;
    // Get both archives first, so a failed download does not leave Apache without mod_fcgid.
    let httpd = pick(httpd, "httpd", || fetch_httpd(paths, client, &m))?;
    let fcgid = pick(fcgid, "mod_fcgid", || fetch_first(FCGID, paths, client))?;
    println!("Apache:    {}\nmod_fcgid: {}", httpd.display(), fcgid.display());
    let dest = manifest::install(paths, client, &m, Some(&httpd))?;
    download::extract_file_named(&fcgid, "mod_fcgid.so", &dest.join("modules").join("mod_fcgid.so"))?;
    vcredist::ensure_for(paths, client, &dest.join("bin").join("httpd.exe"))?;
    Ok(dest)
}

fn pick(given: Option<&Path>, name: &str, fetch: impl FnOnce() -> Result<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = given {
        return Ok(path.to_path_buf());
    }
    println!("Downloading {name} from Apache Lounge...");
    fetch().or_else(|error| {
        let found = download::find_in_downloads(&format!("{name}-"), "win64")
            .with_context(|| format!("Could not download {name}: {error:#}\nCheck the internet connection and retry, or save {name}-*-win64-*.zip from {PAGE} to Downloads"))?;
        eprintln!("Could not download {name}: {error:#}\nUsing the archive from Downloads");
        Ok(found)
    })
}

fn fetch_first(sources: &[(&str, &str)], paths: &Paths, client: &Client) -> Result<PathBuf> {
    let mut errors = Vec::new();
    for (url, sha256) in sources {
        match download::fetch(client, url, &paths.downloads(), Some(sha256)) {
            Ok(path) => return Ok(path),
            Err(error) => errors.push(format!("{error:#}")),
        }
    }
    anyhow::bail!(errors.join("\n"))
}

/// The version from the manifest, or the current one if Apache Lounge has already replaced it.
fn fetch_httpd(paths: &Paths, client: &Client, m: &Manifest) -> Result<PathBuf> {
    let url = m.source.url.as_deref().context("The Apache manifest has no download URL")?;
    let error = match download::fetch(client, url, &paths.downloads(), m.source.sha256.as_deref()) {
        Ok(path) => return Ok(path),
        Err(error) => error,
    };
    let latest = || -> Result<PathBuf> {
        let page = client.get(PAGE).send()?.error_for_status()?.text()?;
        let url = latest_httpd(&page).context("The download page lists no httpd archive for Windows x64")?;
        let checksums = client.get(format!("{url}.txt")).send()?.error_for_status()?.text()?;
        let sha256 = sha256_line(&checksums).context("Apache Lounge has no SHA-256 for the current archive")?;
        download::fetch(client, &url, &paths.downloads(), Some(&sha256))
    };
    latest().with_context(|| format!("{error:#}"))
}

/// Newest httpd 2.4 x64 archive linked from the download page.
fn latest_httpd(page: &str) -> Option<String> {
    page.split(['"', '\''])
        .filter(|link| {
            let name = link.rsplit('/').next().unwrap_or_default().to_lowercase();
            name.starts_with("httpd-2.4.") && name.contains("-win64-") && name.ends_with(".zip")
        })
        .filter_map(|link| {
            let url = reqwest::Url::parse(PAGE).ok()?.join(link).ok()?;
            url.as_str().starts_with(&format!("{SITE}/")).then(|| url.to_string())
        })
        .max_by_key(|url| version_key(url.rsplit('/').next().unwrap_or_default()))
}

/// SHA-256 from the checksum file of an archive. The value is on the line below its heading.
fn sha256_line(text: &str) -> Option<String> {
    let mut lines = text.lines().skip_while(|line| !line.trim_start().starts_with("SHA256"));
    lines.next()?;
    lines.map(str::trim).find(|line| !line.is_empty()).and_then(|line| download::parse_checksum(line, 64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_x64_archive_is_found() {
        let page = r#"<a href="/download/VS18/binaries/httpd-2.4.9-260101-Win64-VS18.zip">old</a>
            <a href="/download/VS18/binaries/httpd-2.4.73-270101-Win64-VS18.zip">new</a>
            <a href="/download/VS18/binaries/httpd-2.4.73-270101-Win64-VS18.zip.asc">PGP</a>
            <a href="https://example.com/httpd-2.4.99-270101-Win64-VS18.zip">elsewhere</a>
            <a href="/download/VS18/binaries/httpd-2.4.74-270101-win32-vs18.zip">x86</a>"#;
        assert_eq!(latest_httpd(page).as_deref(), Some("https://www.apachelounge.com/download/VS18/binaries/httpd-2.4.73-270101-Win64-VS18.zip"));
        assert_eq!(latest_httpd("<html></html>"), None);
    }

    #[test]
    fn the_sha256_is_taken_from_the_checksum_file() {
        let hash = "AB".repeat(32);
        let text = format!("SHA224-Checksum for: httpd.zip:\r\n{}\r\n\r\nSHA256-Checksum for: httpd.zip:\r\n{hash}\r\n\r\nSHA384-Checksum for: httpd.zip:\r\n", "CD".repeat(28));
        assert_eq!(sha256_line(&text), Some(hash.to_lowercase()));
        assert_eq!(sha256_line("<html>404</html>"), None);
    }

    #[test]
    fn built_in_sources_have_checksums() {
        let m = Manifest::parse(manifest::builtin("apache").unwrap()).unwrap();
        assert!(m.source.url.unwrap().starts_with(SITE));
        for sha256 in FCGID.iter().map(|(_, sha256)| *sha256).chain([m.source.sha256.as_deref().unwrap()]) {
            assert!(download::parse_checksum(sha256, 64).is_some(), "{sha256}");
        }
    }
}
