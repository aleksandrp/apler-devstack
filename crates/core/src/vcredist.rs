//! Microsoft Visual C++ Redistributable x64. Apache, PHP and the database servers do not start without it.
//! The installer comes straight from Microsoft and runs only if its signature is valid.

use std::path::Path;

use anyhow::{bail, Context, Result};
use reqwest::blocking::Client;

use crate::{download, paths::Paths};

/// Microsoft's permanent address of the latest supported x64 package.
pub const URL: &str = "https://aka.ms/vc14/vc_redist.x64.exe";

/// The user answered No to the Windows permission prompt.
#[derive(Debug)]
pub struct Declined;

impl std::fmt::Display for Declined {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Windows did not get permission to install Microsoft Visual C++ Redistributable x64. Retry and choose Yes")
    }
}

impl std::error::Error for Declined {}

/// Runtime version that a program needs: the version of the linker that built it.
/// None if the program does not use the shared runtime.
fn required(program: &[u8]) -> Option<(u32, u32)> {
    const DLL: &[u8] = b"vcruntime140";
    if !program.windows(DLL.len()).any(|part| part.eq_ignore_ascii_case(DLL)) {
        return None;
    }
    let header = u32::from_le_bytes(program.get(0x3c..0x40)?.try_into().ok()?) as usize;
    if program.get(header..header + 4)? != b"PE\0\0" {
        return None;
    }
    // The optional header follows the signature and the 20-byte file header. The linker version is after its magic.
    let linker = program.get(header + 26..header + 28)?;
    // Programs built with another compiler only need some version of the runtime.
    Some(if linker[0] == 14 { (14, linker[1].into()) } else { (14, 0) })
}

/// Version from the registry, such as v14.44.35211.00.
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let value = text.lines().find(|line| line.contains("REG_SZ"))?.split_whitespace().last()?;
    let mut parts = value.trim_start_matches('v').split('.').map(|part| part.parse().ok());
    Some((parts.next()??, parts.next()??))
}

fn installed() -> Option<(u32, u32)> {
    let system = std::env::var_os("SystemRoot").map(std::path::PathBuf::from)?.join("System32");
    // The registry entry stays behind if the files were deleted by hand.
    if !system.join("vcruntime140.dll").is_file() {
        return None;
    }
    ["/reg:64", "/reg:32"].iter().filter_map(|view| {
        let mut reg = std::process::Command::new(system.join("reg.exe"));
        crate::util::hide_window(&mut reg);
        let output = reg.args(["query", r"HKLM\SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\x64", "/v", "Version", view]).output().ok()?;
        parse_version(&String::from_utf8_lossy(&output.stdout))
    }).max()
}

/// Install the runtime if the program needs a newer one than Windows has. Returns true after an installation.
pub fn ensure_for(paths: &Paths, client: &Client, program: &Path) -> Result<bool> {
    if !cfg!(windows) || program.with_file_name("vcruntime140.dll").exists() {
        return Ok(false);
    }
    let data = std::fs::read(program).with_context(|| format!("Could not read {}", program.display()))?;
    let Some(needed) = required(&data) else { return Ok(false) };
    if installed().is_some_and(|version| version >= needed) {
        return Ok(false);
    }
    println!("Downloading Microsoft Visual C++ Redistributable x64 from Microsoft...");
    // The address always serves the latest version, so there is no fixed checksum. The signature is checked instead.
    let setup = download::fetch_opts(client, URL, &paths.downloads(), None, false)?;
    let result = verify_signature(&setup).and_then(|_| run(&setup));
    let _ = std::fs::remove_file(&setup);
    result?;
    match installed() {
        Some(version) if version >= needed => println!("Installed Microsoft Visual C++ Redistributable x64 {}.{}", version.0, version.1),
        _ => bail!("Microsoft Visual C++ Redistributable x64 {}.{} or newer is still missing. Restart Windows and retry", needed.0, needed.1),
    }
    Ok(true)
}

fn verify_signature(file: &Path) -> Result<()> {
    let script = format!(
        "$s = Get-AuthenticodeSignature -LiteralPath '{}'; \
         if ($s.Status -eq 'Valid' -and $s.SignerCertificate.Subject -match '(^|, )O=Microsoft Corporation(,|$)') {{ exit 0 }}; exit 1",
        file.to_string_lossy().replace('\'', "''"),
    );
    let mut ps = std::process::Command::new("powershell");
    crate::util::hide_window(&mut ps);
    // A module path inherited from PowerShell 7 hides the built-in Get-AuthenticodeSignature.
    let status = ps.env_remove("PSModulePath").args(["-NoProfile", "-NonInteractive", "-Command", &script]).status()
        .context("Could not run PowerShell")?;
    if !status.success() {
        bail!("The downloaded Microsoft Visual C++ Redistributable has no valid Microsoft signature and was not started. Retry the download");
    }
    Ok(())
}

/// The package asks Windows for administrator rights itself, so the prompt names Microsoft as the publisher.
fn run(setup: &Path) -> Result<()> {
    println!("Windows asks for permission to install Microsoft Visual C++ Redistributable. Choose Yes to continue...");
    let status = std::process::Command::new(setup).args(["/install", "/passive", "/norestart"]).status()
        .with_context(|| format!("Could not start {}", setup.display()))?;
    match status.code() {
        // 3010: installed, a restart finishes the work. 1638: a newer version is already installed.
        Some(0 | 3010 | 1638) => Ok(()),
        // 1602 and 1223, also as HRESULT values.
        Some(1602 | 1223 | -2147023294 | -2147023673) => Err(Declined.into()),
        code => bail!("Microsoft Visual C++ Redistributable was not installed (exit code {code:?})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(linker: [u8; 2], import: &str) -> Vec<u8> {
        let mut data = vec![0; 0x80];
        data[0x3c] = 0x40;
        data[0x40..0x44].copy_from_slice(b"PE\0\0");
        data[0x5a..0x5c].copy_from_slice(&linker);
        data.extend(import.as_bytes());
        data
    }

    #[test]
    fn the_needed_runtime_follows_the_linker() {
        assert_eq!(required(&program([14, 50], "VCRUNTIME140.dll")), Some((14, 50)));
        assert_eq!(required(&program([2, 40], "vcruntime140_1.dll")), Some((14, 0)));
        assert_eq!(required(&program([14, 50], "KERNEL32.dll")), None, "No shared runtime");
        assert_eq!(required(b"vcruntime140"), None, "Not a program");
    }

    #[test]
    fn the_registry_version_is_parsed() {
        let text = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\...\\x64\r\n    Version    REG_SZ    v14.44.35211.00\r\n\r\n";
        assert_eq!(parse_version(text), Some((14, 44)));
        assert_eq!(parse_version("ERROR: The system was unable to find the specified registry key"), None);
    }
}
