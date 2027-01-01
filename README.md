# Apler Devstack

A local development environment for Windows: PHP sites on Apache with a separate PHP version per site, databases, and JavaScript, TypeScript and Python projects behind local `.test` domains.

This repository holds the installers and updates.

## Install

1. Download `apler-devstack-<version>-setup.exe` from the [latest release](https://github.com/aleksandrp/apler-devstack/releases/latest).
2. Run it. Administrator rights are not needed.

Windows may warn about an unknown publisher, because the installer has no Windows publisher certificate.

The installed app looks for new versions once a day and installs them when you choose to. Sites, databases and settings stay in place. Every update is signed, and the app rejects a file with a wrong signature.

## License

[Apache License 2.0](LICENSE). Copies must keep the [NOTICE](NOTICE) file. Sites you build with Apler Devstack are yours, including for commercial use.
