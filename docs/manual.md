# Apler DevStack manual

Apler Devstack is a local development environment for Windows. The Tauri desktop app and the `apler-ds` CLI share a Rust core. Apache and mod_fcgid serve PHP sites with a separate PHP version, profile, and `php.ini` per site. The app can also run JavaScript, TypeScript, and Python projects behind local `.test` domains.

## Build

Use the Rust stable MSVC toolchain, Visual Studio Build Tools with C++ and the Windows SDK, and WebView2.

```powershell
rustup default stable
cargo build --release
cargo test
```

Keep `target\release\devstack.exe` and `target\release\apler-ds.exe` together. The desktop app runs longer CLI tasks in the background and displays progress in **Log**. The desktop frontend uses plain HTML, CSS, and JavaScript. To build only the CLI, run `cargo build --release -p devstack-cli`.

## Releases and updates

The installer contains both programs and installs them to `%LOCALAPPDATA%\Apler DevStack` without administrator rights. Sites, databases and settings stay in `%LOCALAPPDATA%\devstack`, also after the app is removed.

The installed app looks for a new version 30 seconds after it starts and then once a day. Turn this off in **Settings**. **Environment → Updates** shows the new version and installs it. Devstack closes, the installer replaces both programs, and the app opens again. Services keep running. On the first start, a new version saves the settings of the previous one in `backups` in the data directory, keeps the last three copies, and refreshes the launchers, autostart and Apache configuration. A copy started from `target` does not offer updates.

Releases are published on GitHub. The address of the repository is `plugins.updater.endpoints` in `crates\app\tauri.conf.json`.

1. Run `.\release.ps1 -Init` once. It creates the signing key `%USERPROFILE%\.apler\devstack-update.key` and writes the public key to the app configuration. Keep a copy of the key in a safe place: without it, installed apps cannot be updated.
2. Change `version` in `Cargo.toml`, describe the changes in `release-notes\<version>.md`, and commit.
3. Run `.\release.ps1`. It runs the tests and puts the signed installer and `latest.json` in `target\release-files\<version>`.
4. Install and check that build.
5. Run `.\release.ps1 -Publish`. This needs the [GitHub CLI](https://cli.github.com/) signed in to an account with access to the repository.

To withdraw a bad release, publish a fixed version with a higher number. Installed apps never move to a lower version.

## Quick start

Open **Sites** after the first start. **Quick start** installs Apache, which every site needs, and the parts you choose: a PHP version, a database (MariaDB, MySQL or PostgreSQL), Node.js, Mailpit, Composer and WP-CLI. The recommended set is already selected: PHP 8.4, MariaDB, Mailpit, Composer and WP-CLI. Node.js is optional and not selected at first. Then choose **Install selected**. Nothing has to be downloaded by hand. If something fails, choose **Try again**: installed parts stay in place.

Apache and PHP need Microsoft Visual C++ Redistributable x64. If Windows does not have it yet, Devstack downloads it from Microsoft, checks its signature and starts it. Windows then asks for permission once: choose **Yes**.

The same from a terminal:

```powershell
apler-ds setup
apler-ds quick-start apache php@8.4 mariadb node mailpit tools
apler-ds site new myshop --template wordpress
apler-ds https setup
apler-ds status
```

Open a new terminal after `apler-ds setup` so the PATH update takes effect. Projects can also be created from **Sites → New site**. HTTPS is optional.

## Desktop app

- **Services** shows process state, port, PID, memory, uptime, and logs. Use it to install, start, stop, or restart services.
- **Databases** manages local MariaDB, MySQL, and PostgreSQL servers and saved remote connections. It shows databases and estimated sizes and can open them in Adminer.
- **Sites** manages project folders, domains, PHP versions, profiles, templates, and available admin links.
- **Sites → Connect project** registers an existing folder. Review the detected stack, document root and local domain before connecting it. **Find projects** checks the folders listed in Settings. Site details contain runtime selection, project database actions, logs, PHP limits, stack profiles and a portable settings export.
- **Environment** contains service ports, PHP, runtimes, networking, tools, and updates.
- **Environment → Updates** checks the official Adminer GitHub release when opened or refreshed. Devstack automatically downloads newer versions and verifies the SHA-256 digest and PHP version header before activation. Open Adminer again to use the update. If offline, Devstack uses the last verified copy or the bundled version.
- **Sites → Local tools** lists existing Node-RED, Webhook Inspector, Mockoon and Playwright projects separately below the regular sites. Use the buttons below the tools to add another project. Search, filters and view settings apply to both lists.
- **Playwright** creates a Node.js project with Playwright Test and a sample test for Microsoft Edge. Start the project and open it from Sites to run tests in Playwright UI on the loopback address. Run `npm test` from the project folder for headless tests. Set `BASE_URL` and use `page.goto('/')` in your own tests to target a local site.
- **Settings** contains the theme, interface language, projects folder, and terminal. The app uses the Windows display language if supported and falls back to English. It remembers the selected language.
- **Log** shows background task output. **Diagnostics** can collect and copy the diagnostic report for troubleshooting.

Closing the window releases the main WebView and keeps the tray icon. Reopening the app opens the existing instance. Launch with `devstack.exe --tray` to start in the tray. The tray can start, restart, or stop services. It also lets you exit while keeping services running or stop them and exit.

## PHP and CLI tools

- `apler-ds php list` lists official Windows x64 NTS builds and installed branches. Downloads with a published SHA-256 are verified. If the download fails, use `apler-ds php install 8.3 --from C:\Downloads\php-8.3-x64.zip`.
- `apler-ds php use 8.3` sets the default branch. `apler-ds php which` explains which version applies to the current directory.
- `apler-ds site set myshop --php 8.4` changes a site's PHP version. To register an existing project, use `apler-ds site add myshop --path C:\www\myshop --php 8.3 --docroot public`. Use `--domain` to override `myshop.test`.
- `apler-ds setup` puts the `apler-ds`, `php`, `composer`, and `wp` launchers on the user PATH. PHP selection follows the registered site, the nearest `.php-version` file, the configured default, then the newest installed version.
- `apler-ds tools install` installs or updates Composer, WP-CLI, and the CA bundle, then updates the generated PHP configuration. Each download must match its published SHA-256.
- `apler-ds php profiles` lists PHP profiles. Assign one with `apler-ds site set myshop --profile prestashop`. Devstack applies default PHP settings first, then profile settings, then site overrides. The default profile and profiles assigned to sites are protected from deletion.
- `apler-ds php ext list 8.3` lists installed extension DLLs. Install a compatible PECL build with `apler-ds php ext install imagick --php 8.3`, then enable it in a profile. Availability depends on the PHP branch, architecture, and compiler. Dependency DLLs such as ImageMagick go beside `php.exe`. Xdebug uses `zend_extension`.

## Templates and sites

Run `apler-ds template list` to see the built-ins. Custom templates are TOML files in `%LOCALAPPDATA%\devstack\templates`. Template steps can download and extract archives, run commands, set environment values, write files, or print setup notes. Commands named `php`, `composer`, or `wp` use the site's PHP version.

```powershell
apler-ds site new myshop --template wordpress --path D:\Sites\myshop
apler-ds site new myapp --template laravel --var stack=react --var database=sqlite
apler-ds site list
apler-ds site render
apler-ds site remove myshop
```

The project directory must be empty. Without `--path`, the CLI creates a directory named after the site in the current directory. The desktop wizard uses the configured projects folder. For database-backed templates Devstack starts the selected local database server and uses its current credentials. Successful creation updates the hosts file and applies the Apache and development server configuration. Removing a registered site keeps its project files.

Laravel supports Blade and starter kits for Livewire, React, Vue, and Svelte. All five stacks support local PostgreSQL. Install the desired branch in **Databases** and select it in the wizard, or pass its package name through the CLI, for example `--var database=postgres18`. The desktop wizard defaults to SQLite. The CLI defaults to Blade and a local MariaDB or MySQL database. The starter kit builds its frontend with Node.js and npm. Pass `--var build_frontend=false` to defer the build or run `apler-ds site build-frontend myapp` to retry a pending build.

PrestaShop offers 8.2 and 9 in the wizard. The CLI accepts a branch or exact release through `--var version=...`. Exact versions can use a direct archive download. React and Vue use Vite, with HMR proxied through Apache. Each managed dev server has a separate port and appears as a `node-<site>` process.

A failed setup normally rolls back the site registration and project folder. Downloaded archives and created databases are kept. Use `--keep` to retain partial project files for debugging.

## Packages and ports

`apler-ds pkg install <name>` installs a built-in package such as MariaDB, MySQL, PostgreSQL, Mailpit, Redis, or Memcached. A custom manifest path can also be supplied. Use `--from` to install from an existing archive. `apler-ds apache install` downloads httpd and mod_fcgid from Apache Lounge and checks their SHA-256. If the site is unavailable, it uses matching archives from Downloads. `--from` and `--fcgid` take explicit archives. To update Apache, stop it and install it again. Package extraction is staged and validated before replacing an installation.

```powershell
apler-ds pkg list
apler-ds start
apler-ds restart apache
apler-ds stop
apler-ds logs apache -n 40
apler-ds ports
apler-ds ports set apache=8080 apache-ssl=8443 mariadb=3307
apler-ds ports reset
apler-ds doctor
```

Start, stop, and restart apply to all installed services when no names are supplied. Startup checks port availability and service readiness. Service configuration is generated from package manifests. Supported placeholders include `{root}`, `{data}`, `{conf}`, `{logs}`, `{run}`, `{port}`, `{listen}`, and `{sites_conf}`.

Sites are available on this computer only. To open them from a phone or another computer, turn on access from the local network in **Environment → Services and ports** or run `apler-ds lan on`, and allow Apache in Windows Firewall. Sites often use simple test passwords, so turn it off on networks you do not trust.

Before Apache restarts, Devstack checks the generated configuration. If the check fails, the running Apache keeps its previous configuration. A site whose PHP version is missing answers with an explanation and does not affect other sites.

Port changes validate the requested assignments, restart affected running services, and regenerate the configuration. Local site URLs include nonstandard ports. Existing application configuration, such as WordPress's saved `siteurl`, may need to be updated after a port change.

## Databases

By default MariaDB uses port 3306, MySQL uses 3307, and PostgreSQL 17, 18, and 19 use 5432, 5433, and 5434 respectively. Their packages (`postgres`, `postgres18`, and `postgres19`) have separate data directories. New local installations use the administrator name `root` or `postgres` and the default password `root`. Change the password from **Databases** or with `apler-ds db password <id> <new-password>`. Existing local databases with an empty password retain that password until it is changed explicitly. Update dependent project configuration after a password change.

Use `apler-ds db` to list connections and `apler-ds db test <id>` or `apler-ds db list <id>` to inspect one. Add and remove remote entries with `apler-ds db add-remote` and `apler-ds db remove-remote <id>`. New remote connections require a verified TLS certificate by default. Edit an existing connection to enable TLS and specify a PEM CA file when needed. DevStack migrates saved remote passwords to Windows DPAPI when you open Databases or list connections. The built-in database actions use the selected TLS configuration. Adminer is available for local and legacy connections.

## Domains, HTTPS, and local files

Devstack manages its own block in the Windows hosts file. `apler-ds hosts sync` applies the current site list and requests elevation if needed. The file supports exact hostnames, so additional subdomains need their own entries.

`apler-ds https setup` creates a local CA, adds it to the current user's trusted root store, issues local certificates, and generates Apache HTTPS configuration. Windows may prompt for confirmation. Firefox can use the Windows root store with `security.enterprise_roots.enabled = true`. `apler-ds https status` reports CA and certificate status, and `apler-ds https uninstall` removes them. Keep the private CA key on the local machine.

Devstack stores packages, PHP, generated configuration, logs, settings, and the local CA under `%LOCALAPPDATA%\devstack`. Set `DEVSTACK_HOME` to use another data directory.

## Troubleshooting

- If Apache cannot bind to port 80 or 443, run `apler-ds doctor` or inspect **Environment → Services and ports** to identify the listener. Choose another port if the listener is needed.
- If Apache reports VCRUNTIME or `0xc000007b`, install Apache again: Devstack adds the Microsoft Visual C++ Redistributable x64 if it is missing or too old. If a service executable is missing, reinstall the package and inspect any archive layout error.
- For HTTP 403 or a site that fails to load, use **Sites → Check**. Verify the document root and inspect the site's error log for a missing index file or a failed template setup.
- If a development server is unavailable, check its process and log in **Services** and verify that its assigned port is free.
- Run `apler-ds debug --save` or collect a report in **Diagnostics**. The report includes environment and port information, Apache configuration checks, site probes, and log excerpts. Review it before sharing.

