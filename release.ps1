<#
Build, sign, and publish a Devstack release.

  .\release.ps1 -Init       Create the signing key (once)
  .\release.ps1             Test and build the version from Cargo.toml
  .\release.ps1 -Publish    Publish the version built before

Release notes come from release-notes\<version>.md.
#>
param([switch]$Init, [switch]$Publish)

$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

$keyDir = Join-Path $env:USERPROFILE '.apler'
$key = Join-Path $keyDir 'devstack-update.key'
$cliVersion = '2.13.1'

function Invoke-Checked([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE) { throw "$Program $($Arguments -join ' ') failed with exit code $LASTEXITCODE" }
}

function Write-Utf8([string]$Path, [string]$Text) {
    [IO.File]::WriteAllText($Path, $Text, (New-Object Text.UTF8Encoding $false))
}

if (-not (cargo install --list | Select-String -SimpleMatch "tauri-cli v$cliVersion")) {
    Invoke-Checked cargo @('install', 'tauri-cli', '--version', $cliVersion, '--locked')
}

$configFile = 'crates\app\tauri.conf.json'
if ($Init) {
    if (Test-Path $key) { throw "The key already exists: $key" }
    New-Item -ItemType Directory -Force $keyDir | Out-Null
    Invoke-Checked cargo @('tauri', 'signer', 'generate', '--ci', '-w', $key)
    $public = (Get-Content "$key.pub" -Raw).Trim()
    $text = [IO.File]::ReadAllText((Resolve-Path $configFile))
    Write-Utf8 (Resolve-Path $configFile) ($text -replace '"pubkey": "[^"]*"', "`"pubkey`": `"$public`"")
    Write-Host "Key: $key"
    Write-Host 'Keep a copy in a safe place. Without this key installed apps cannot be updated.'
    return
}

$config = Get-Content $configFile -Raw | ConvertFrom-Json
$endpoint = $config.plugins.updater.endpoints | Select-Object -First 1
if ("$endpoint" -notmatch '^https://github\.com/([^/]+/[^/]+)/releases/latest/download/latest\.json$') {
    throw "Set the GitHub repository for releases in $configFile"
}
$repository = $Matches[1]
$version = ([regex]'(?ms)^\[workspace\.package\].*?^version = "([^"]+)"').Match((Get-Content Cargo.toml -Raw)).Groups[1].Value
if (-not $version) { throw 'Cargo.toml does not define the workspace version' }
$output = "target\release-files\$version"
$setup = "apler-devstack-$version-setup.exe"
$notes = "release-notes\$version.md"
if (-not (Test-Path $notes)) { throw "Describe the changes in $notes" }

if ($Publish) {
    foreach ($file in $setup, 'latest.json') {
        if (-not (Test-Path "$output\$file")) { throw "Run .\release.ps1 first: $output\$file is missing" }
    }
    # gh uploads to a draft and publishes it last, so the app never sees a version without its installer.
    Invoke-Checked gh @('release', 'create', "v$version", "$output\$setup", "$output\latest.json",
        '--repo', $repository, '--title', "Apler Devstack $version", '--notes-file', $notes, '--latest')
    return
}

if (-not (Test-Path $key)) { throw "The signing key is missing: $key" }
if (git status --porcelain) { throw 'Commit or discard your changes first' }

Invoke-Checked cargo @('test', '--workspace')
# A separate directory keeps the build working while target\release\devstack.exe is running.
$env:CARGO_TARGET_DIR = Join-Path $PSScriptRoot 'target\installer'
Invoke-Checked cargo @('build', '--release', '-p', 'devstack-cli')
New-Item -ItemType Directory -Force 'crates\app\bundle' | Out-Null
Copy-Item "$env:CARGO_TARGET_DIR\release\apler-ds.exe" 'crates\app\bundle\apler-ds.exe' -Force

$bundle = "$env:CARGO_TARGET_DIR\release\bundle\nsis"
if (Test-Path $bundle) { Remove-Item "$bundle\*" -Force }
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content $key -Raw
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ''
Push-Location crates\app
try { Invoke-Checked cargo @('tauri', 'build', '--config', 'tauri.bundle.conf.json') }
finally {
    Pop-Location
    Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY, Env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD, Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
}

$built = @(Get-ChildItem $bundle -Filter '*-setup.exe')
if ($built.Count -ne 1) { throw "Expected one installer in $bundle" }
New-Item -ItemType Directory -Force $output | Out-Null
Copy-Item $built[0].FullName "$output\$setup" -Force
$manifest = [ordered]@{
    version = $version
    notes = (Get-Content $notes -Raw -Encoding UTF8).Trim()
    pub_date = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    platforms = @{ 'windows-x86_64' = [ordered]@{
        signature = (Get-Content "$($built[0].FullName).sig" -Raw).Trim()
        url = "https://github.com/$repository/releases/download/v$version/$setup"
    } }
}
Write-Utf8 (Join-Path $PSScriptRoot "$output\latest.json") ($manifest | ConvertTo-Json -Depth 5)
Write-Host "Ready: $output. Install $setup, check it, then run .\release.ps1 -Publish"
