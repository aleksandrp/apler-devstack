use std::path::PathBuf;

use anyhow::{Context, Result};

/// Directory layout. Default root: `%LOCALAPPDATA%\devstack`
/// Override with the `DEVSTACK_HOME` environment variable.
/// Test builds set `DEVSTACK_BUILD_DATA_DIR` at compile time to keep away from the real data.
#[derive(Debug, Clone)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub fn discover() -> Result<Self> {
        if let Some(p) = std::env::var_os("DEVSTACK_HOME") {
            return Ok(Self { root: p.into() });
        }
        let base = dirs::data_local_dir().context("Could not locate LOCALAPPDATA")?;
        Ok(Self { root: base.join(option_env!("DEVSTACK_BUILD_DATA_DIR").unwrap_or("devstack")) })
    }

    pub fn downloads(&self) -> PathBuf {
        self.root.join("cache").join("downloads")
    }
    pub fn package_dir(&self, name: &str, version: &str) -> PathBuf {
        self.root.join("packages").join(name).join(version)
    }
    pub fn php_dir(&self, branch: &str) -> PathBuf {
        self.package_dir("php", branch)
    }
    pub fn sites_dir(&self) -> PathBuf {
        self.root.join("sites")
    }
    pub fn conf_dir(&self) -> PathBuf {
        self.root.join("conf")
    }
    pub fn vhosts_dir(&self) -> PathBuf {
        self.conf_dir().join("vhosts")
    }
    pub fn php_ini_dir(&self, site: &str) -> PathBuf {
        self.conf_dir().join("php").join(site)
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }
    pub fn data_dir(&self, service: &str) -> PathBuf {
        self.root.join("data").join(service)
    }
    pub fn service_conf_dir(&self, service: &str) -> PathBuf {
        self.conf_dir().join("services").join(service)
    }
    pub fn run_dir(&self) -> PathBuf {
        self.root.join("run")
    }
    pub fn pid_file(&self, service: &str) -> PathBuf {
        self.run_dir().join(format!("{service}.pid"))
    }
    pub fn service_log(&self, service: &str) -> PathBuf {
        self.logs_dir().join(format!("{service}.log"))
    }
    pub fn sites_conf(&self) -> PathBuf {
        self.conf_dir().join("devstack-httpd.conf")
    }
    pub fn tools_dir(&self) -> PathBuf {
        self.root.join("tools")
    }
    pub fn bin_dir(&self) -> PathBuf {
        self.root.join("bin")
    }
    pub fn default_php_file(&self) -> PathBuf {
        self.root.join("default-php")
    }
    pub fn ca_dir(&self) -> PathBuf {
        self.root.join("ca")
    }
    pub fn ca_cert(&self) -> PathBuf {
        self.ca_dir().join("ca.pem")
    }
    pub fn ca_key(&self) -> PathBuf {
        self.ca_dir().join("ca-key.pem")
    }
    pub fn ssl_dir(&self) -> PathBuf {
        self.conf_dir().join("ssl")
    }
    /// Combine cacert.pem with the local CA so PHP trusts public and local HTTPS sites.
    pub fn ca_bundle(&self) -> PathBuf {
        self.root.join("cacert-bundle.pem")
    }
    /// CA certificate bundle referenced by php.ini.
    pub fn php_cacert(&self) -> Option<PathBuf> {
        [self.ca_bundle(), self.cacert()].into_iter().find(|p| p.exists())
    }
    pub fn settings_file(&self) -> PathBuf {
        self.root.join("settings.toml")
    }
    /// Database credentials for local servers and saved remote connections.
    pub fn servers_file(&self) -> PathBuf {
        self.root.join("servers.toml")
    }
    pub fn profiles_file(&self) -> PathBuf {
        self.root.join("php-profiles.toml")
    }
    pub fn cacert(&self) -> PathBuf {
        self.root.join("cacert.pem")
    }

    pub fn ensure(&self) -> Result<()> {
        for d in [
            self.downloads(),
            self.sites_dir(),
            self.vhosts_dir(),
            self.logs_dir(),
            self.run_dir(),
            self.tools_dir(),
            // mariadb-install-db and initdb require the parent directory to exist.
            self.root.join("data"),
            self.root.join("packages"),
        ] {
            std::fs::create_dir_all(&d).with_context(|| format!("Could not create {}", d.display()))?;
        }
        Ok(())
    }
}

/// Apache expects forward slashes even on Windows.
pub fn fwd(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}
