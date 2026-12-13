# pasmo: choosing a stack for a FiiO controller

Research snapshot, 12 December 2026. The comparison targeted macOS, Windows and Linux, starting with a BTR17 on macOS. It used documentation, source code and published packages, not benchmarks or device tests. See the [implementation plan](implementation-plan.md#hardware-checks) for subsequent results.

## Recommendation

Start with **Rust and GPUI Kit**. The editor, filter calculations and hardware control can share one language. GPUI Kit supplies inputs, sliders, lists and dialogs. The parametric equalizer (PEQ) graph is the main custom drawing task. Frame-rate claims alone do not justify a toolkit choice: this app controls settings rather than processing an audio stream. [Controls][widgets] · [Drawing][canvas]

If simultaneous delivery on three platforms takes priority, consider **Tauri 2, Svelte and TypeScript** with the same Rust core. The strongest argument is the built-in desktop integration and packaging, not the graph. If BTR7 is required at launch, test Bluetooth Classic on all target systems before building the full GUI. [Tauri integration][tray-tauri] · [Distribution][bundle]

## Desktop toolkit trade-offs

Evaluate the window toolkit and hardware adapters separately. A GUI framework alone does not provide all the required Bluetooth, HID and serial connections.

| Stack | What it offers | Trade-off |
| --- | --- | --- |
| **Rust + GPUI Kit** | [Controls][widgets], [`canvas`][canvas] and [drag events][drag]. The app renders its own UI without a WebView. | A good fit for a custom Rust editor. Coordinate dependency versions and integrate the tray, login launch and packaging separately. [GPUI][gpui] · [Kit project response][kit-tray] |
| **Rust + Tauri 2 + Svelte** | Local UI with an SVG graph, [tray][tray-tauri], [single instance][single], [autostart][login] and [packaging][bundle]. | Less integration work, but a [JavaScript–Rust boundary][ipc] and tests across [WebView2, WKWebView and WebKitGTK][webviews]. |
| **Rust + Iced 0.14** | [Interactive canvas][iced-canvas], [operation without an open window][daemon] and a [software renderer using `tiny-skia`][iced]. | Worth considering if GPU acceleration and a WebView are both unsuitable. The project describes itself as experimental. Background mode alone does not provide a tray menu. |

### GPUI version boundaries

On 9 December, Zed [moved GPUI into its own repository][split]. Standalone [GPUI 0.3.0][gpui] supports the three desktop platforms but makes no API or minimum Rust version stability guarantee. Linux needs a [compatible Vulkan or OpenGL driver][linux].

The published `gpui-kit 0.13.0` defaults to `gpui-pre 0.3.16`. A [later change][migration] switched the default on the development branch to standalone `gpui 0.3.0`. Pin `gpui-kit = "=0.13.0"`, use its re-exports and commit `Cargo.lock`. Avoid introducing a second GPUI dependency. For upgrades check `cargo tree -d` and all three platforms. [Release manifest][kit-tag] · [Default features][features] · [Dependency registry][kit-deps] · [Kit API][kit]

- **Graph:** draw the device curve and draft separately on a logarithmic frequency axis. Provide keyboard-accessible Hz, dB and Q fields. Dragging changes only the draft. Label the 48 kHz calculation as a preview, not a measurement. [GPUI accessibility][a11y]
- **Background operation:** evaluate `tray-icon` and, on Linux, `ksni` without a GTK loop. On macOS create the icon on the main thread with the event loop running. Consider `QuitMode::Explicit` only when there is a reliable way back to the window. Handle Dock reopen through `on_reopen`. Consider `cargo-packager` for distribution. [Tray rules][tray] · [Quit modes][quit] · [Reopen][reopen] · [Package formats][packager]
- **Tauri constraints:** Linux needs an explicit Open menu item because Tauri does not emit clicks on the icon itself. The autostart example uses `LaunchAgent`. [Events][tray-tauri] · [Plugin][login]

## Hardware adapters in Rust

These are proposed adapters, not manufacturer guarantees. [FiiO documents WebHID for BTR17 on Windows and macOS][fiio]. That does not establish compatibility with a Rust library, Linux or every firmware revision.

| Connection | Rust candidate | Constraint |
| --- | --- | --- |
| BTR17/15/13, USB HID | [`hidapi` 2.6.7][hid] off the UI thread | Select input and output report 7 by descriptor, not just VID/PID. Reopen after timeout instead of letting a late reply satisfy the next request. |
| BTR17 and EH11, BLE/GATT | [`btleplug` 0.13.5][ble-api] | Discover the service after connecting, subscribe to replies and check the preset. EH11 has different service identifiers and message formats. |
| BTR17/15/13/7, Bluetooth Classic | macOS: [`objc2-io-bluetooth`][mac]. Linux: [`bluer`][bluez]. Windows: [Winsock Bluetooth][winsock]. | [`btleplug` excludes Classic][ble]. Test discovery and RFCOMM on each OS. BTR7 requires Classic; BTR13 and BTR15 would otherwise be limited to USB. |
| K17, USB serial | [`serialport`][serial] | Select the RS232 USB port, not the audio input. Registration and keep-alive precede reads. A single band can be updated. |
| K17, LAN | TCP, manually entered IPv4 address, port 12100 | Use one client at a time. Editing one point requires sending all 31 bands in the active preset. Preserve the raw untouched records and read back the result. |

## Boundary between hardware and the window

The proposed design uses one process with three responsibilities. See the [architecture](architecture.md) for the implemented session rules.

1. **Protocol and PEQ:** encode, decode, calculate filter responses and validate against the current model, route and firmware. Firmware from another connection cannot expand the range.
2. **Device session:** serialize operations per connection and keep the session alive independently of window visibility. Check the active user slot again before writing because the BTR17 band command does not carry a slot ID. Read back through the same route. A lost confirmation means an unknown outcome, never an automatic retry over another link.
3. **Interface:** display confirmed values, available actions and reasons for blocking edits. Send an intent such as applying a band with enough context to identify the expected session and preset. Discard a stale draft when the target changes. With Tauri, do not forward every pointer move to hardware or expose HID directly to the WebView.

## How to evaluate the choice

Record results separately for each OS, model, firmware and connection.

1. **Read-only test:** in an installed, signed macOS app, read the BTR17 preset and bands over USB and its preset and Bluetooth version over BLE. Deny Bluetooth access and test USB alone. Do not automatically link devices by name or by a reused port after reconnection. [BLE requirements][ble]
2. **One GPUI Kit screen:** drag a band, edit it by keyboard and cancel without writing. In a user preset, make one reversible change, verify it, restore the original value and verify again. Simulate a preset switch and a disconnect before confirmation. Expect no write to another preset and no replay over BLE.
3. **Each desktop:** check tray close and reopen, a missing tray, a second launch, login launch and full process exit. On Linux test Wayland and X11. If accessibility or window integration fails, try Tauri over the same core. RFCOMM failures require adapter changes or narrower model support, not another GUI.

## Reuse and licensing

[GPUI][split], [GPUI Kit 0.13.0][kit-license] and [gpui-pre 0.3.16][pre-license] declare Apache-2.0. Review the remaining dependencies and assets before distribution.

[widgets]: https://docs.rs/gpui-component/0.13.0/gpui_component/index.html
[canvas]: https://docs.rs/gpui-kit/0.13.0/gpui_kit/fn.canvas.html
[drag]: https://docs.rs/gpui-kit/0.13.0/gpui_kit/trait.InteractiveElement.html#method.on_drag_move
[gpui]: https://docs.rs/gpui/0.3.0/gpui/
[kit-tray]: https://github.com/longbridge/gpui-kit/issues/3843
[tray-tauri]: https://v2.tauri.app/learn/system-tray/#listen-to-tray-events
[single]: https://v2.tauri.app/plugin/single-instance/
[login]: https://v2.tauri.app/plugin/autostart/#setup
[bundle]: https://v2.tauri.app/distribute/#bundling
[ipc]: https://v2.tauri.app/develop/calling-rust/
[webviews]: https://v2.tauri.app/concept/process-model/#footnote-label
[iced-canvas]: https://docs.rs/iced/0.14.0/iced/widget/canvas/trait.Program.html
[daemon]: https://github.com/iced-rs/iced/blob/0.14.0/src/daemon.rs#L16-L26
[iced]: https://github.com/iced-rs/iced#features
[split]: https://zed.dev/blog/gpui-own-repository
[linux]: https://gpui.rs/docs/platforms/linux/
[migration]: https://github.com/longbridge/gpui-kit/commit/8ee238fcef5ab071529a628fb5a506eb86111144
[kit-tag]: https://github.com/longbridge/gpui-kit/blob/v0.13.0/Cargo.toml#L62-L71
[features]: https://docs.rs/crate/gpui-kit/0.13.0/features
[kit-deps]: https://crates.io/api/v1/crates/gpui-kit/0.13.0/dependencies
[kit]: https://docs.rs/gpui-kit/0.13.0/gpui_kit/
[a11y]: https://gpui.rs/docs/app/accessibility/
[tray]: https://docs.rs/tray-icon/0.28.0/tray_icon/
[quit]: https://docs.rs/gpui-kit/0.13.0/gpui_kit/enum.QuitMode.html
[reopen]: https://docs.rs/gpui-kit/0.13.0/gpui_kit/struct.Application.html#method.on_reopen
[packager]: https://github.com/crabnebula-dev/cargo-packager
[fiio]: https://www.fiio.com/newsinfo/977135.html
[hid]: https://docs.rs/hidapi/2.6.7/hidapi/struct.HidDevice.html
[ble-api]: https://docs.rs/btleplug/0.13.5/btleplug/api/trait.Peripheral.html
[mac]: https://docs.rs/objc2-io-bluetooth/0.3.2/objc2_io_bluetooth/struct.IOBluetoothRFCOMMChannel.html
[bluez]: https://docs.rs/bluer/latest/bluer/rfcomm/index.html
[winsock]: https://learn.microsoft.com/en-us/windows/win32/bluetooth/bluetooth-and-connect
[ble]: https://github.com/deviceplug/btleplug#btleplug
[serial]: https://docs.rs/serialport/latest/serialport/
[kit-license]: https://crates.io/api/v1/crates/gpui-kit/0.13.0
[pre-license]: https://crates.io/api/v1/crates/gpui-pre/0.3.16
