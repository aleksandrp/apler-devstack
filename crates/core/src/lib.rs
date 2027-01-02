//! Devstack core: paths, package downloads, PHP, sites, and configuration generation.
//! The GUI and CLI use this library.

pub mod apache;
pub mod browser_session;
pub mod databases;
pub mod debug;
pub mod download;
pub mod hosts;
pub mod https;
pub mod manifest;
pub mod paths;
pub mod pecl;
pub mod php;
pub mod phpprofiles;
pub mod ports;
pub mod project_info;
mod postgres_tls;
pub mod quickstart;
pub mod render;
pub mod services;
pub mod settings;
pub mod setup;
pub mod shim;
pub mod site;
pub mod templates;
pub mod tools;
pub mod uninstall;
pub mod upgrade;
pub mod util;
pub mod vcredist;
