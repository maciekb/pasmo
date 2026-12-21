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
cargo test --locked --workspace
cargo tree --locked -d
```

For a focused run, append a test filter, for example `cargo test --locked -p pasmo-core session::tests`. The [session fixtures](../crates/pasmo-core/src/session/tests.rs) simulate replies, front-panel changes and lost confirmations. Keep routine checks independent of physical devices. Follow the [hardware checks](implementation-plan.md#hardware-checks) separately.

Use GPUI Kit's re-exports. When updating dependencies, check the duplicate tree for multiple versions of `gpui`, `gpui-pre` or `gpui-kit`. The [research notes](research-stack.md#gpui-version-boundaries) explain the version boundary. CI also builds debug packages on macOS, Windows and Linux. Building a package does not establish hardware support.

The [Desktop workflow](../.github/workflows/desktop.yml) checks pull requests and pushes to `main`. A new commit cancels the previous run for that PR. Debug jobs have a 30-minute limit and keep installers for seven days. The Rust cache includes Cargo binaries and separates build profiles and packager versions.

In **Actions → Release packages → Run workflow**, select the reviewed ref and enter its full commit SHA and version without `v`. The [workflow](../.github/workflows/release.yml) checks the selected commit and package versions. By default it only builds, tests and attests the three optimized packages (60 minutes per platform, 30 days of artifact retention). Each has a SHA-256 file and a target-specific CycloneDX SBOM. Run `gh attestation verify PACKAGE --repo maciekb/pasmo` on the downloaded installer or ZIP, replacing `PACKAGE` with its filename.

For a draft, first complete the [release checklist](implementation-plan.md#release-checklist) and include one `## [VERSION] - YYYY-MM-DD` section with English release notes in the reviewed changelog. After approval to tag, use `git tag -s "v$VERSION" "$REVIEWED_SHA" -m "pasmo v$VERSION"` and `git push origin "refs/tags/v$VERSION"` with the reviewed values and a GitHub-verifiable signing key. Version tags cannot be moved or deleted. Select the draft option only after GitHub verifies the annotated tag. The workflow checks the tag and release status again before uploading. It does not sign installers, notarize or publish. Review the draft, assets and attestations before manual publication: newly published releases are immutable.

Dependabot checks Cargo and GitHub Actions weekly. Review pinned actions first, then general dependencies, formats, transports and cryptography, and finally GPUI. Require all platform checks for each change. Exercise file round trips for format updates, protocol fixtures and authorized hardware checks for transport changes, and both languages and themes for GPUI. Review AES with ECB and RSA with its random number provider when their API versions change. Keep external actions pinned to full commit hashes with version comments.

### Offline Rust checks on Ubuntu 24.04 amd64

To run the checks without installing Rust or desktop development libraries, [prepare a bundle](../tools/prepare-offline.sh) on a connected machine. Use Ubuntu 24.04 amd64 on both ends with `build-essential`, Git, `pkg-config` and `zstd`. Preparation needs current APT indexes (including Universe) and access to Ubuntu packages, Rust and crates.io, but no administrator privileges.

```sh
tools/prepare-offline.sh ../pasmo-offline
tar -C .. --zstd -cf ../pasmo-offline.tar.zst pasmo-offline
```

Transfer the archive privately to the offline machine. Put it next to the repository, with no existing `pasmo-offline` directory. From the workspace root, unpack it and prefix each [check](#checks) with the [launcher](../tools/run-offline.sh), for example:

```sh
tar -C .. --zstd -xf ../pasmo-offline.tar.zst
../pasmo-offline/run cargo test --locked --workspace
```

The launcher sets Cargo's offline mode and points the command at the bundled toolchain, registry and native libraries. It does not sandbox build scripts or tests. To check without network access on a host that allows unprivileged user namespaces, prefix each invocation with `unshare -Urn`. Keep the unpacked directory writable: Cargo expands crates there. Prepare a new bundle when `rust-toolchain.toml` or `Cargo.lock` changes. This covers local checks, not packaging or hardware access.

### Offline draft regression check

1. In a fresh offline session, save the flat curve in **Profiles**. In **Equalizer**, replace the gain in band 1 with `x` without applying it. Click band 2.
2. Start a scan in **Connections** and open **Profiles** while the scan is still running. Stay there until it finishes. Do not connect to a device.
3. Click **Preview** on the saved curve. Without clicking a text field, press **Tab** twice. Focus should move to **Delete…**, then **Load into editor**. At the minimum window size, the view should scroll to show the focused button.
4. Press **Enter**. Even though the curve matches the applied settings, pasmo must ask for confirmation with **Cancel** focused. Press **Escape**, return to **Equalizer** and check that band 1 still shows `x`.
5. Repeat with invalid preamp text and with a valid unapplied gain. Only **Discard changes and load** should restore the saved values. With no draft, the same flat profile should load immediately.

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

On Windows use `py -3` in place of `python3` if needed. Add `--debug` for `target/debug` instead of `target/release`. The [packaging script](../packaging/package.py) checks workspace and packager versions, builds the binary and bundles third-party notices. Release packages use `pasmo-VERSION-SYSTEM-ARCH` with `.zip` for macOS, `.exe` for Windows or `.deb` for Linux. About displays the Git revision from the checkout. For an archive build, set `PASMO_GIT_COMMIT` to the source commit hash.

Use [Semantic Versioning](https://semver.org/). Keep the workspace, lockfile and packager versions in sync. For prereleases use `alpha.N`, `beta.N` or `rc.N` (N from 1 to 255). Debian uses `~` before the prerelease so upgrades sort correctly. macOS uses the numeric version for display and a build suffix such as `a1` for the alpha.

Release builds write a `.sha256` file next to the finished installer or ZIP after any signing and stapling. [Verify the package](user-guide.md#installation), not the GitHub Actions artifact wrapper.

The packaged resources include `LICENSE.txt` for pasmo and `ThirdPartyNotices.txt` for the target's normal Cargo dependencies. Each entry links to the exact crate source archive. For MPL-2.0 components, keep those sources available and provide any distributed modifications as well. The native HIDAPI library uses the BSD option, separate from the Rust wrapper. GPUI Kit's code and its Lucide icon notices are also separate.

When a crate omits its license file, review the upstream repository at the release revision. The packager uses checked-in terms in `packaging/licenses/` for reviewed cases and stops on unrecognized missing texts. Preserve copyright lines, not just SPDX identifiers. The standard texts come from [Apache](https://www.apache.org/licenses/LICENSE-2.0.txt), [Mozilla](https://www.mozilla.org/media/MPL/2.0/index.815ca599c9df.txt) and [SPDX](https://github.com/spdx/license-list-data/tree/main/text). Recheck the MIT attributions against the repositories listed in the packaging script when updating dependencies.

### macOS signing

For local hardware tests, run `security find-identity -v -p codesigning` and save the 40-character fingerprint of one Apple Development certificate as the only line of `packaging/macos-identity.local`. Git ignores this file. The private key stays in Keychain. Both debug and release packages use the chosen certificate. If the file is absent, local builds use ad hoc signing. If the configured identity is malformed or unavailable, packaging fails instead of silently switching identities.

Launch the packaged `pasmo.app` rather than the bare Cargo binary. Keep the bundle identifier and signing identity stable so [macOS can recognize updates](https://developer.apple.com/forums/thread/695689). Changing from ad hoc signing may require granting Bluetooth access once more.

For **authorized public distribution only**, install the Developer ID Application certificate and configure a notarytool Keychain profile. Set `PASMO_SIGN_IDENTITY` to the distribution identity and `PASMO_NOTARY_PROFILE` to the profile name outside the repository. `python3 packaging/package.py --notarize` ignores the local identity, signs a release build, uploads the archive to Apple, staples and validates the ticket, checks Gatekeeper and rebuilds the ZIP. Never commit signing material.

Before release, review the generated notices and asset licenses, then complete the [release checklist](implementation-plan.md#release-checklist). Update affected documentation in the same change as the behavior it describes.
