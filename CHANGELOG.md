# Changelog

This project follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0-alpha.2] - 2026-12-13

This prerelease adds **Settings → About pasmo**. If you use alpha.1, download the new package manually. Quit pasmo and [back up your profiles](https://github.com/maciekb/pasmo/blob/v0.1.0-alpha.2/docs/user-guide.md#profiles-and-privacy) before upgrading.

### Added

- View build information, copy diagnostics and manually check for updates in About pasmo.
- Generate a CycloneDX software bill of materials and attest each release package on GitHub.

### Installation and limitations

Choose the macOS ARM64 ZIP, Windows x86_64 installer or Linux x86_64 Debian package. Download its matching `.sha256` file and follow the [installation and verification instructions](https://github.com/maciekb/pasmo/blob/v0.1.0-alpha.2/docs/user-guide.md#installation). The `.cdx.json` files describe dependencies, not installers.

The macOS build is ad hoc signed, not notarized. Gatekeeper may block it. Windows and Linux hardware testing is still pending. Check [device compatibility](https://github.com/maciekb/pasmo/blob/v0.1.0-alpha.2/README.md#compatibility) before connecting. Pause playback before changing device settings.

## [0.1.0-alpha.1] - 2026-12-13

First prerelease. See [compatibility](README.md#compatibility) for the combinations tested on physical devices.

### Added

- Edit a parametric equalizer offline, compare curves and save named profiles.
- Import and export Equalizer APO text and FiiO DSP XML. Browse AutoEq and community profiles.
- Read device settings and verify changes through the active connection. Link USB HID and Bluetooth LE on a BTR17 for the current session.
- Use English or Polish controls, native menus and keyboard navigation.
- Verify release installers and archives with accompanying SHA-256 files.

### Fixed

- Escape now cancels the active confirmation before closing a local, imported or online preview. It leaves editor drafts intact.
- Delete and overwrite confirmations use the same higher-contrast text as other destructive actions.

[Unreleased]: https://github.com/maciekb/pasmo/compare/v0.1.0-alpha.2...main
[0.1.0-alpha.2]: https://github.com/maciekb/pasmo/releases/tag/v0.1.0-alpha.2
[0.1.0-alpha.1]: https://github.com/maciekb/pasmo/releases/tag/v0.1.0-alpha.1
