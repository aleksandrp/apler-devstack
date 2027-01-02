![Apler DevStack: local PHP, Node.js and Python sites on Windows](docs/cover.png)

# Apler DevStack

A free, open-source local development environment for Windows. Run PHP, JavaScript, TypeScript and Python projects side by side on `.test` domains, each PHP site with its own PHP version.

## Why it exists

On Windows, several popular tools of this kind keep everyday features behind a paid plan or a limit. As of January 2027:

- [Laravel Herd](https://herd.laravel.com/) has a free version, but MySQL, PostgreSQL, Redis and mail catching are part of Herd Pro, $99 a year.
- [ServBay](https://www.servbay.com/pricing) is free for up to 5 websites. The mail server and scheduled backups need Pro, $59 a year.
- [Laragon](https://laragon.org/pricing) is free for non-commercial use. A commercial license starts at $49 a year.
- [FlyEnv](https://flyenv.com/license.html) is open source, but without a license it manages up to 3 sites. A license is a one-time $10 per device, or free for contributors.

Apler DevStack has one edition with everything in it. There is no site limit, and commercial use is free too. Help yourself.

## Light by design

- The installer is 4.3 MB, and the installed app takes about 15 MB on disk.
- An idle app uses almost no processor time: 0.03 seconds over a 40-second check with the window open.
- No bundled browser. The interface runs in WebView2, which is part of Windows 11, and the rest is native Rust code.
- Close the window and the interface is unloaded from memory. The tray icon stays, and your sites keep running.

The figures are for version 0.2.0 on Windows 11. PHP, Apache and databases are separate downloads, so you install only what you need.

## What it does

- **Sites.** Create a site from a template or connect an existing folder. Each site gets a `.test` domain, and HTTPS through a local certificate authority is optional.
- **PHP per site.** Install several PHP versions and choose the version, settings profile and `php.ini` values for each site. `php`, `composer` and `wp` in the terminal follow the site you are in.
- **Node.js and Python.** Development servers run behind Apache on the same kind of domain.
- **Databases.** MariaDB, MySQL and PostgreSQL 17, 18 and 19, with Adminer built in. Remote servers can be saved as well.
- **Services.** Apache, Redis, Memcached and Mailpit for catching mail, with ports, memory use and logs in one window or from the tray.
- **Command line.** `apler-ds` does the same work from a terminal.
- **12 interface languages**, light and dark themes.

Templates include WordPress, Laravel, Symfony, Drupal, PrestaShop, OpenCart, Sylius, Grav, Next.js, React, Vue, Astro, Payload, Django, Wagtail and FastAPI.

## Screenshots

The sites and databases shown are demo data.

| | |
|---|---|
| ![New site dialog](docs/screenshots/new-site.png) | ![Sites as cards, dark theme](docs/screenshots/sites-dark.png) |
| ![Services](docs/screenshots/services.png) | ![Databases](docs/screenshots/databases.png) |
| ![PHP versions and profiles](docs/screenshots/php.png) | ![Sites and services](docs/screenshots/sites.png) |

## Install

Installers are published on the [Releases](https://github.com/aleksandrp/apler-devstack/releases) page. You can also [build the app from source](#build-from-source).

1. Download `apler-devstack-<version>-setup.exe` from the latest release.
2. Run it. Administrator rights are not needed.

Windows may warn about an unknown publisher, because the installer has no Windows publisher certificate.

On the first start, **Quick start** downloads and installs Apache and the parts you choose: a PHP version, MariaDB, MySQL or PostgreSQL, Node.js, Mailpit, Composer and WP-CLI. Windows may ask once for permission to install a Microsoft component that Apache and PHP need. The [manual](docs/manual.md#quick-start) has the full first-run steps.

The installed app looks for new versions once a day and installs them when you choose to. Sites, databases and settings stay in place. Every update is signed, and the app rejects a file with a wrong signature.

## Build from source

You need the Rust stable MSVC toolchain, Visual Studio Build Tools with C++ and the Windows SDK, and WebView2.

```powershell
git clone https://github.com/aleksandrp/apler-devstack.git
cd apler-devstack
cargo build --release
cargo test
```

The programs are `target\release\devstack.exe` (desktop app) and `target\release\apler-ds.exe` (command line). Keep them in the same folder.

| Path | Contents |
|---|---|
| `crates/core` | Shared logic: sites, PHP, services, databases, HTTPS |
| `crates/app` | Desktop app: Tauri, with a plain HTML, CSS and JavaScript interface |
| `crates/cli` | The `apler-ds` command |
| `packages` | Manifests of the services that can be installed |
| `templates` | Site templates |

The [manual](docs/manual.md) covers every feature, the command line and troubleshooting.

## Author

Made by Aleksandr Pahharev, [aleks-r.com](https://aleks-r.com).

## License

[Apache License 2.0](LICENSE). Copies must keep the [NOTICE](NOTICE) file. Sites you build with Apler DevStack are yours, including for commercial use.

Adminer and the Montserrat and Roboto fonts are included under their own licenses, which are stored next to them.
