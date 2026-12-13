# Changelog

This project follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- View build information, copy diagnostics and manually check for updates in About pasmo.
- Generate a CycloneDX software bill of materials and attest each release package on GitHub.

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

[Unreleased]: https://github.com/maciekb/pasmo/compare/v0.1.0-alpha.1...main
[0.1.0-alpha.1]: https://github.com/maciekb/pasmo/releases/tag/v0.1.0-alpha.1
