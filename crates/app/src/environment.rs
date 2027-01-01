use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use devstack_core::{hosts, tools};
use serde::Serialize;

use crate::{blocking, no_window, paths, CmdResult};

#[derive(Serialize)]
pub struct RuntimeStatus {
    node: Option<String>,
    npm: Option<String>,
    managed_node: Option<String>,
    python: Option<String>,
    node_versions: Vec<String>,
    python_versions: Vec<String>,
    hosts_path: PathBuf,
    domains: Vec<String>,
    hosts_synced: Option<bool>,
}

fn version(command: &mut Command, args: &[&str]) -> Option<String> {
    no_window(command);
    let output = command.args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let output = if output.stdout.is_empty() {
        output.stderr
    } else {
        output.stdout
    };
    let value = String::from_utf8(output).ok()?.trim().to_owned();
    (!value.is_empty()).then_some(value)
}

fn managed_python(tools: &Path) -> Option<String> {
    let mut candidates: Vec<_> = fs::read_dir(tools.join("python"))
        .ok()?
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("cpython-3.13.")
        })
        .map(|entry| entry.path().join("python.exe"))
        .filter(|path| path.is_file())
        .collect();
    candidates.sort_by_cached_key(|path| {
        path.parent()
            .and_then(Path::file_name)
            .and_then(|folder| {
                folder
                    .to_str()?
                    .split('-')
                    .nth(1)?
                    .split('.')
                    .nth(2)?
                    .parse::<u32>()
                    .ok()
            })
            .unwrap_or_default()
    });
    candidates
        .into_iter()
        .rev()
        .find_map(|python| version(&mut Command::new(python), &["--version"]))
}

#[tauri::command]
pub async fn runtime_status() -> CmdResult<RuntimeStatus> {
    blocking(|| {
        let paths = paths()?;
        let node = version(&mut Command::new("node"), &["--version"]);
        let npm = node.as_ref().and_then(|_| {
            if cfg!(windows) {
                version(
                    &mut Command::new("cmd.exe"),
                    &["/D", "/C", "npm", "--version"],
                )
            } else {
                version(&mut Command::new("npm"), &["--version"])
            }
        });
        let managed_node = tools::managed_node_home(&paths)
            .and_then(|path| version(&mut Command::new(path.join("node.exe")), &["--version"]));
        let hosts_path = hosts::hosts_path();
        let domains = hosts::site_domains(&paths);
        let hosts_synced = fs::read_to_string(&hosts_path)
            .ok()
            .map(|current| hosts::apply_block(&current, &domains) == current);
        Ok(RuntimeStatus {
            node,
            npm,
            managed_node,
            python: managed_python(&paths.tools_dir()),
            node_versions: tools::runtime_versions(&paths, true),
            python_versions: tools::runtime_versions(&paths, false),
            hosts_path,
            domains,
            hosts_synced,
        })
    })
    .await?
}

#[tauri::command]
pub async fn node_catalog() -> CmdResult<Vec<String>> {
    blocking(|| {
        let client = devstack_core::download::http_client().map_err(crate::fmt_err)?;
        tools::node_lts(&client).map_err(crate::fmt_err)
    }).await?
}

#[derive(Serialize)]
pub struct PackageUpdate {
    name: String,
    label: String,
    installed: Option<String>,
    catalog: Option<String>,
}

#[tauri::command]
pub async fn package_updates() -> CmdResult<Vec<PackageUpdate>> {
    use devstack_core::manifest;

    blocking(|| {
        let installed = manifest::installed(&paths()?);
        let mut names: std::collections::BTreeSet<&str> =
            manifest::BUILTIN.iter().map(|(name, _)| *name).collect();
        names.extend(
            installed
                .iter()
                .filter(|item| item.manifest.run.is_some())
                .map(|item| item.manifest.name.as_str()),
        );
        let rows: Vec<PackageUpdate> = names
            .into_iter()
            .map(|name| {
                let current = installed.iter().find(|item| item.manifest.name == name);
                let catalog =
                    manifest::builtin(name).and_then(|data| manifest::Manifest::parse(data).ok());
                let label = catalog
                    .as_ref()
                    .and_then(|item| item.title.clone())
                    .or_else(|| current.and_then(|item| item.manifest.title.clone()))
                    .unwrap_or_else(|| name.to_owned());
                PackageUpdate {
                    name: name.to_owned(),
                    label,
                    installed: current.map(|item| item.manifest.version.clone()),
                    catalog: catalog.map(|item| item.version),
                }
            })
            .collect();
        Ok(rows)
    })
    .await?
}
