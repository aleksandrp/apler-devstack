//! Local certificate authority and site certificates for HTTPS on *.test.

#[cfg(windows)]
use std::path::Path;

use anyhow::{Context, Result};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, CidrSubnet, DnType, ExtendedKeyUsagePurpose, GeneralSubtree, IsCa,
    KeyPair, KeyUsagePurpose, NameConstraints,
};
use time::{Duration, OffsetDateTime};
use tokio_rustls::rustls::pki_types::{pem::PemObject, CertificateDer};

use crate::paths::Paths;

pub const CA_NAME: &str = "devstack Local CA";
const LEAF_DAYS: i64 = 825;

pub fn ca_exists(paths: &Paths) -> bool {
    paths.ca_cert().exists() && paths.ca_key().exists()
}

fn ca_params() -> Result<CertificateParams> {
    let mut p = CertificateParams::new(Vec::<String>::new())?;
    p.distinguished_name.push(DnType::OrganizationName, "devstack");
    p.distinguished_name.push(DnType::CommonName, CA_NAME);
    p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    // A stolen key must not be able to impersonate real sites.
    p.name_constraints = Some(NameConstraints {
        permitted_subtrees: vec![GeneralSubtree::DnsName("test".into())],
        excluded_subtrees: vec![
            GeneralSubtree::IpAddress(CidrSubnet::V4([0; 4], [0; 4])),
            GeneralSubtree::IpAddress(CidrSubnet::V6([0; 16], [0; 16])),
        ],
    });
    Ok(p)
}

/// Create a ten-year CA if needed. Return true only when created.
pub fn create_ca(paths: &Paths) -> Result<bool> {
    if ca_exists(paths) {
        return Ok(false);
    }
    std::fs::create_dir_all(paths.ca_dir())?;
    let key = KeyPair::generate()?;
    let mut p = ca_params()?;
    let now = OffsetDateTime::now_utc();
    p.not_before = now - Duration::days(1);
    p.not_after = now + Duration::days(3650);
    let cert = p.self_signed(&key)?;
    std::fs::write(paths.ca_cert(), cert.pem())?;
    save_key(paths, &key.serialize_pem())?;
    Ok(true)
}

const PROTECTED_KEY: &str = "dpapi:";

/// Encrypt the CA key for the current Windows user. Other systems have no DPAPI and keep the PEM file.
fn save_key(paths: &Paths, pem: &str) -> Result<()> {
    let text = if cfg!(windows) {
        format!("{PROTECTED_KEY}{}", hex::encode(crate::project_info::protected::transform(pem.as_bytes(), true)?))
    } else {
        pem.to_string()
    };
    crate::util::write_atomic(&paths.ca_key(), text)
}

/// Read the CA key and encrypt a plain file written by an earlier release.
fn read_key(paths: &Paths) -> Result<String> {
    let text = std::fs::read_to_string(paths.ca_key()).context("Missing CA key (apler-ds https setup)")?;
    if let Some(data) = text.strip_prefix(PROTECTED_KEY) {
        let bytes = hex::decode(data.trim()).context("Damaged CA key")?;
        return Ok(String::from_utf8(crate::project_info::protected::transform(&bytes, false)?)?);
    }
    if cfg!(windows) {
        save_key(paths, &text)?;
    }
    Ok(text)
}

/// True for a CA from an earlier release, which can sign certificates for any domain.
pub fn is_unconstrained(paths: &Paths) -> bool {
    std::fs::read_to_string(paths.ca_cert()).is_ok_and(|pem| {
        // DER encoding of the nameConstraints extension identifier, 2.5.29.30.
        CertificateDer::from_pem_slice(pem.as_bytes()).is_ok_and(|der| !der.windows(5).any(|w| w == [0x06, 0x03, 0x55, 0x1d, 0x1e]))
    })
}

/// Reconstruct the signing CA from its saved name and key. The chain still validates
/// against the persisted certificate in the system trust store.
fn load_ca(paths: &Paths) -> Result<(Certificate, KeyPair)> {
    let key = KeyPair::from_pem(&read_key(paths)?)?;
    let cert = ca_params()?.self_signed(&key)?;
    Ok((cert, key))
}

/// Paths to the site certificate and private key.
pub fn site_cert_paths(paths: &Paths, site: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    (paths.ssl_dir().join(format!("{site}.crt")), paths.ssl_dir().join(format!("{site}.key")))
}

fn needs_issue(paths: &Paths, site: &str, domain: &str) -> bool {
    let (crt, key) = site_cert_paths(paths, site);
    let recorded = std::fs::read_to_string(paths.ssl_dir().join(format!("{site}.domain"))).unwrap_or_default();
    // Reissue if files are missing, the domain changed, or the certificate is about two years old.
    let old = std::fs::metadata(&crt)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map_or(true, |age| age > std::time::Duration::from_secs(60 * 60 * 24 * 700));
    !crt.exists() || !key.exists() || recorded.trim() != domain || old
}

/// Issue missing or outdated certificates for the base and wildcard domains. Return both paths.
pub fn ensure_site_cert(paths: &Paths, site: &str, domain: &str) -> Result<(String, String)> {
    let (crt, key) = site_cert_paths(paths, site);
    if needs_issue(paths, site, domain) {
        let (ca, ca_key) = load_ca(paths)?;
        let leaf_key = KeyPair::generate()?;
        let mut p = CertificateParams::new(vec![domain.to_string(), format!("*.{domain}")])?;
        p.distinguished_name.push(DnType::CommonName, domain);
        p.is_ca = IsCa::NoCa;
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature, KeyUsagePurpose::KeyEncipherment];
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let now = OffsetDateTime::now_utc();
        p.not_before = now - Duration::days(1);
        p.not_after = now + Duration::days(LEAF_DAYS);
        let cert = p.signed_by(&leaf_key, &ca, &ca_key)?;
        std::fs::create_dir_all(paths.ssl_dir())?;
        std::fs::write(&crt, cert.pem())?;
        std::fs::write(&key, leaf_key.serialize_pem())?;
        std::fs::write(paths.ssl_dir().join(format!("{site}.domain")), domain)?;
    }
    Ok((crate::paths::fwd(&crt), crate::paths::fwd(&key)))
}

/// Combine public CAs and the local CA in cacert-bundle.pem. Return false if cacert.pem is missing.
pub fn rebuild_bundle(paths: &Paths) -> Result<bool> {
    if !paths.cacert().exists() || !paths.ca_cert().exists() {
        return Ok(false);
    }
    let mut text = std::fs::read_to_string(paths.cacert())?;
    text.push_str("\n# devstack Local CA\n");
    text.push_str(&std::fs::read_to_string(paths.ca_cert())?);
    std::fs::write(paths.ca_bundle(), text)?;
    Ok(true)
}

#[cfg(windows)]
fn certutil(args: &[&str], file: Option<&Path>) -> Result<std::process::ExitStatus> {
    let mut c = std::process::Command::new("certutil");
    crate::util::hide_window(&mut c);
    c.args(args);
    if let Some(f) = file {
        c.arg(f);
    }
    c.stdout(std::process::Stdio::null()).status().context("Could not run certutil")
}

/// Trust the CA in the current user's root certificate store.
/// Windows prompts for confirmation without requiring elevation.
#[cfg(windows)]
pub fn trust_ca(paths: &Paths) -> Result<()> {
    if !certutil(&["-user", "-addstore", "-f", "Root"], Some(&paths.ca_cert()))?.success() {
        anyhow::bail!("certutil could not add the certificate. The confirmation may have been declined");
    }
    Ok(())
}

#[cfg(windows)]
pub fn is_trusted() -> bool {
    let mut c = std::process::Command::new("certutil");
    crate::util::hide_window(&mut c);
    c.args(["-user", "-store", "Root", CA_NAME])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_or(false, |s| s.success())
}

#[cfg(windows)]
pub fn untrust_ca() -> Result<()> {
    certutil(&["-user", "-delstore", "Root", CA_NAME], None)?;
    Ok(())
}

#[cfg(not(windows))]
pub fn trust_ca(paths: &Paths) -> Result<()> {
    println!("Add {} to the system's trusted root certificates manually.", paths.ca_cert().display());
    Ok(())
}
#[cfg(not(windows))]
pub fn is_trusted() -> bool {
    false
}
#[cfg(not(windows))]
pub fn untrust_ca() -> Result<()> {
    Ok(())
}

/// Remove the local CA, site certificates, and CA bundle.
pub fn remove_all(paths: &Paths) -> Result<()> {
    for d in [paths.ca_dir(), paths.ssl_dir()] {
        if d.exists() {
            std::fs::remove_dir_all(d)?;
        }
    }
    let _ = std::fs::remove_file(paths.ca_bundle());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ca_and_site_cert_are_created_and_reused() {
        let root = std::env::temp_dir().join(format!("ds-test-{}-https", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths { root };
        assert!(create_ca(&paths).unwrap());
        assert!(!create_ca(&paths).unwrap(), "The second call must reuse the CA");
        let (crt, key) = ensure_site_cert(&paths, "shop", "shop.test").unwrap();
        assert!(std::fs::read_to_string(&crt).unwrap().contains("BEGIN CERTIFICATE"));
        assert!(std::fs::read_to_string(&key).unwrap().contains("PRIVATE KEY"));
        let t1 = std::fs::metadata(&crt).unwrap().modified().unwrap();
        ensure_site_cert(&paths, "shop", "shop.test").unwrap();
        assert_eq!(std::fs::metadata(&crt).unwrap().modified().unwrap(), t1, "The current certificate must be reused");
        assert!(!is_unconstrained(&paths), "The CA must only sign .test domains");
        let mut open = ca_params().unwrap();
        open.name_constraints = None;
        let constrained = std::fs::read_to_string(paths.ca_cert()).unwrap();
        std::fs::write(paths.ca_cert(), open.self_signed(&KeyPair::generate().unwrap()).unwrap().pem()).unwrap();
        assert!(is_unconstrained(&paths));
        std::fs::write(paths.ca_cert(), constrained).unwrap();
        assert!(needs_issue(&paths, "shop", "other.test"), "Changing the domain requires reissuing the certificate");
    }
}
