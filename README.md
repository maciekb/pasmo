# pasmo

[![Desktop CI](https://github.com/maciekb/pasmo/actions/workflows/desktop.yml/badge.svg?branch=main)](https://github.com/maciekb/pasmo/actions/workflows/desktop.yml)
[![Release](https://img.shields.io/github/v/release/maciekb/pasmo?include_prereleases)](https://github.com/maciekb/pasmo/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Rust 1.100.1](https://img.shields.io/badge/Rust-1.100.1-orange)](rust-toolchain.toml)

pasmo is a desktop controller for FiiO audio devices, written in Rust with GPUI Kit. Edit a parametric equalizer (PEQ), compare profiles and check what the device actually accepted. pasmo changes device settings. It does not process system audio, change your audio output or install firmware.

pasmo is an independent project. It is not affiliated with or endorsed by FiiO.

**Alpha release:** [v0.1.0-alpha.2](https://github.com/maciekb/pasmo/releases/tag/v0.1.0-alpha.2) is a prerelease. Hardware support is limited; see [compatibility](#compatibility).

![Offline equalizer with a 6 dB peak at 32 Hz](docs/screenshots/equalizer.png)

## Download

Choose the package for your system and download its matching checksum:

| Platform | Package | SHA-256 |
| --- | --- | --- |
| macOS 13+ on Apple Silicon | [ZIP](https://github.com/maciekb/pasmo/releases/download/v0.1.0-alpha.2/pasmo-0.1.0-alpha.2-macos-arm64.zip) | [Checksum](https://github.com/maciekb/pasmo/releases/download/v0.1.0-alpha.2/pasmo-0.1.0-alpha.2-macos-arm64.zip.sha256) |
| Windows x64 | [Installer](https://github.com/maciekb/pasmo/releases/download/v0.1.0-alpha.2/pasmo-0.1.0-alpha.2-windows-x86_64.exe) | [Checksum](https://github.com/maciekb/pasmo/releases/download/v0.1.0-alpha.2/pasmo-0.1.0-alpha.2-windows-x86_64.exe.sha256) |
| Linux amd64 | [Debian package](https://github.com/maciekb/pasmo/releases/download/v0.1.0-alpha.2/pasmo-0.1.0-alpha.2-linux-x86_64.deb) | [Checksum](https://github.com/maciekb/pasmo/releases/download/v0.1.0-alpha.2/pasmo-0.1.0-alpha.2-linux-x86_64.deb.sha256) |

The macOS build is ad hoc signed, not Developer ID signed or notarized, and Gatekeeper may block it. The Windows installer is unsigned and may trigger a security warning. Do not bypass operating system protections. See the [installation and verification guide](docs/user-guide.md#installation) before installing.

## Try it without hardware

Install [rustup](https://rustup.rs/) and the [native build prerequisites](docs/development.md#prerequisites). From the repository root, run:

```sh
cargo run --locked -p pasmo
```

1. Open **Equalizer** and drag a point or enter frequency, gain and Q. The solid line shows your draft. The dashed line shows the last applied values.
2. Choose **Apply band**. In offline mode this only changes the local working copy. To keep it, open **Profiles**, enter a name and choose **Save profile**.
3. Switch between English and Polish with the language button in the header. pasmo remembers your choice.

No account or internet connection is required for local editing. Online catalog searches are optional.

## Compatibility

| Model | Implemented connections | Verified hardware |
| --- | --- | --- |
| BTR17 | USB HID, Bluetooth LE, Bluetooth Classic | macOS on Apple Silicon: USB HID (XMOS 1.31) and Bluetooth LE (Bluetooth firmware 1.28) |
| BTR13, BTR15 | USB HID, Bluetooth Classic | Not yet verified |
| BTR7 | Bluetooth Classic | Not yet verified |
| EH11 | Bluetooth LE | Not yet verified |
| K17 | USB serial, LAN | Not yet verified |

The [desktop workflow](.github/workflows/desktop.yml) targets macOS, Windows and Linux. Windows and Linux still need physical testing. On macOS, the BTR17 passed [reads and reversible writes](docs/implementation-plan.md#hardware-checks), [linked USB and Bluetooth LE checks](docs/implementation-plan.md#btr17-with-usb-hid-and-bluetooth-le-linked) and recovery after USB disconnection. See [connection instructions](docs/user-guide.md#connections).

| BTR17 over Bluetooth LE | Comparing a saved profile |
| --- | --- |
| ![Device controls and presets](docs/screenshots/device.png) | ![Profile preview showing differences from applied settings](docs/screenshots/profiles.png) |

## Connect a BTR17

Use a USB data cable. In **Connections**, select **USB HID**, then **Connect** next to your device. Check the preset and firmware in **Device**. Pause playback before changing a preset, toggling EQ or applying edits. If the screen on the device says **EQ OFF** and reads fail, see [BTR17 troubleshooting](docs/user-guide.md#btr17-eq-off-and-bypass).

## Documentation

- [User guide](docs/user-guide.md): connections, editing, import, export, privacy and recovery.
- [Development](docs/development.md): build, test, localize and package the app.
- [Architecture](docs/architecture.md): UI and core boundaries, device limits and verified writes.
- [Implementation plan](docs/implementation-plan.md): milestones, hardware results and open release checks.
- [Stack research](docs/research-stack.md): toolkit trade-offs and hardware adapters.
- [Contributing](CONTRIBUTING.md): report issues, share compatibility results and submit changes.
- [Security](SECURITY.md): report sensitive issues privately.
- [Agent instructions](AGENTS.md): documentation and contribution rules for automated changes.

## License

The pasmo code and original application icons are available under the [MIT License](LICENSE). Third-party libraries and interface icons retain their own licenses. Distributed builds include `LICENSE.txt` and `ThirdPartyNotices.txt`. See [packaging](docs/development.md#packaging) for source archives and attributions.
