# Development

The application identifier is `com.maciekb.pasmo`. Keep it consistent across packaging and the desktop window. Changing the configuration namespace on macOS or Windows requires migrating settings and saved profiles.

## Prerequisites

Run commands from the workspace root. Install [rustup](https://rustup.rs/). The [toolchain file](../rust-toolchain.toml) selects the tested compiler, rustfmt and Clippy. Use the checked-in `Cargo.lock`.

- **macOS:** install Xcode and its command line tools. The app bundle targets macOS 13 or later. Use the packaged app for Bluetooth permission tests so macOS can read the usage description from `Info.plist`.
- **Windows:** use the MSVC Rust toolchain, Visual Studio C++ build tools and the Windows SDK.
- **Linux:** start with the Ubuntu 24.04 packages in the [desktop workflow](../.github/workflows/desktop.yml). The GUI needs a working graphics driver and Wayland or X11. Bluetooth uses BlueZ and D-Bus. The Debian package installs [udev rules](../packaging/70-pasmo.rules) for HID access. Check device permissions rather than running the GUI as root.

Run `cargo run --locked -p pasmo` for desktop development. You can edit curves, preview local files and test the core without connecting hardware.

## Checks

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked -p pasmo-core
cargo tree --locked -d
```

For a focused run, append a test filter, for example `cargo test --locked -p pasmo-core session::tests`. The [session fixtures](../crates/pasmo-core/src/session/tests.rs) simulate replies, front-panel changes and lost confirmations. Keep routine checks independent of physical devices. Follow the [hardware checks](implementation-plan.md#hardware-checks) separately.

Use GPUI Kit's re-exports. When updating dependencies, check the duplicate tree for multiple versions of `gpui`, `gpui-pre` or `gpui-kit`. The [research notes](research-stack.md#gpui-version-boundaries) explain the version boundary. CI also builds debug packages on macOS, Windows and Linux. Building a package does not establish hardware support.

The [Desktop workflow](../.github/workflows/desktop.yml) checks pull requests and pushes to `main`. A new commit cancels the previous run for that PR. Debug jobs have a 30-minute limit and keep installers for seven days. The Rust cache includes Cargo binaries and separates build profiles and packager versions.

To prepare release candidates, select **Actions → Release packages → Run workflow** and choose the reviewed ref. The [manual workflow](../.github/workflows/release.yml) runs the same checks, builds optimized packages with a 60-minute limit per platform and retains artifacts for 30 days. It does not publish a GitHub release or perform distribution signing or notarization. Follow the [release checklist](implementation-plan.md#release-checklist) before distribution.

Dependabot checks Cargo and GitHub Actions weekly. Review GPUI updates separately, including changes to pinned versions and the duplicate tree. Keep external actions pinned to full commit hashes with version comments.

## Localization

Project text is English. The app GUI supports English and Polish. Keep translations in `crates/pasmo/src`, including native menus, accessibility labels, status messages and validation errors. The core returns values and English diagnostics. Never translate serialized keys, protocol identifiers, file format tokens, user names or catalog entries.

- For a label, use `Language::tr` with English first and Polish second. Keep the two strings together. Format dynamic values separately. Use the same localized term in every view.
- Give symbol-only and repeated buttons a localized `accessibility_label`. Include the target, not just the verb. For device adjustments, expose the current reading and the direction of change. Check the native accessibility tree, including disabled buttons at a limit.
- For a status that survives a language change, store the event and its data, then render it in the current language. Do not concatenate the two translations or show a Rust debug name as a label.
- The first launch follows `sys-locale` for Polish and otherwise falls back to English. The header switches languages and `Preferences` stores the choice. Keep the tray and app menu in sync with the window.
- Test each changed view in both languages. Switch while a draft, preview or error is visible. Check keyboard access, accessibility names, clipping at minimum window size and persistence after relaunch. Restore the original preference after verification. Use English for published screenshots.

**Adding a third language:** replace the two-way selector and `polish` preference with a locale identifier and migrate existing settings without losing the window or tray preferences. Move paired strings to keyed resources with an English fallback, add the new locale to the picker and check all keys and placeholders. Include native permission prompts and installer resources where supported. Do not add a separate Boolean for each language.

## Local data

`directories::ProjectDirs` resolves the configuration directory for `com`, `maciekb`, `pasmo`. Typical locations are:

| Platform | Configuration directory |
| --- | --- |
| macOS | `~/Library/Application Support/com.maciekb.pasmo/` |
| Windows | `%APPDATA%\maciekb\pasmo\config\` |
| Linux | `$XDG_CONFIG_HOME/pasmo/` or `~/.config/pasmo/` |

`settings.json` stores language, window dimensions and close behavior. `library.json` holds named profiles and has an 8 MiB limit. Quit pasmo before restoring files from a backup. The instance lock and wake-up file are not preferences. Login items are managed by the OS.

## Packaging

Use Python 3.11 or later and run on the target OS:

```sh
cargo install cargo-packager --version 0.11.8 --locked
python3 packaging/package.py
```

On Windows use `py -3` in place of `python3` if needed. Add `--debug` for `target/debug` instead of `target/release`. The [packaging script](../packaging/package.py) checks that the versions in [Cargo.toml](../Cargo.toml) and [Packager.toml](../Packager.toml) match, builds the binary and bundles third-party notices. It produces `pasmo.app` and `pasmo-macos.zip` on macOS, an NSIS installer on Windows or a `.deb` on Linux.

Use [Semantic Versioning](https://semver.org/). Keep the workspace, lockfile and packager versions in sync. For prereleases use `alpha.N`, `beta.N` or `rc.N` (N from 1 to 255). Debian uses `~` before the prerelease so upgrades sort correctly. macOS uses the numeric version for display and a build suffix such as `a1` for the alpha.

Release builds write a `.sha256` file next to the finished installer or ZIP, after any signing and stapling. From the download directory, run `shasum -a 256 -c pasmo-macos.zip.sha256` on macOS, `sha256sum -c *.deb.sha256` on Linux, or compare `Get-FileHash -Algorithm SHA256 <installer>` with the sidecar on Windows. Verify the inner package, not the GitHub Actions artifact wrapper.

The packaged resources include `LICENSE.txt` for pasmo and `ThirdPartyNotices.txt` for the target's normal Cargo dependencies. Each entry links to the exact crate source archive. For MPL-2.0 components, keep those sources available and provide any distributed modifications as well. The native HIDAPI library uses the BSD option, separate from the Rust wrapper. GPUI Kit's code and its Lucide icon notices are also separate.

When a crate omits its license file, review the upstream repository at the release revision. The packager uses checked-in terms in `packaging/licenses/` for reviewed cases and stops on unrecognized missing texts. Preserve copyright lines, not just SPDX identifiers. The standard texts come from [Apache](https://www.apache.org/licenses/LICENSE-2.0.txt), [Mozilla](https://www.mozilla.org/media/MPL/2.0/index.815ca599c9df.txt) and [SPDX](https://github.com/spdx/license-list-data/tree/main/text). Recheck the MIT attributions against the repositories listed in the packaging script when updating dependencies.

### macOS signing

For local hardware tests, run `security find-identity -v -p codesigning` and save the 40-character fingerprint of one Apple Development certificate as the only line of `packaging/macos-identity.local`. Git ignores this file. The private key stays in Keychain. Both debug and release packages use the chosen certificate. If the file is absent, local builds use ad hoc signing. If the configured identity is malformed or unavailable, packaging fails instead of silently switching identities.

Launch the packaged `pasmo.app` rather than the bare Cargo binary. Keep the bundle identifier and signing identity stable so [macOS can recognize updates](https://developer.apple.com/forums/thread/695689). Changing from ad hoc signing may require granting Bluetooth access once more.

For **authorized public distribution only**, install the Developer ID Application certificate and configure a notarytool Keychain profile. Set `PASMO_SIGN_IDENTITY` to the distribution identity and `PASMO_NOTARY_PROFILE` to the profile name outside the repository. `python3 packaging/package.py --notarize` ignores the local identity, signs a release build, uploads the archive to Apple, staples and validates the ticket, checks Gatekeeper and rebuilds the ZIP. Never commit signing material.

Before release, review the generated notices and asset licenses, then complete the [release checklist](implementation-plan.md#release-checklist). Update affected documentation in the same change as the behavior it describes.
