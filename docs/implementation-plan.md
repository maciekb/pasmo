# pasmo implementation plan

The first release targets the FiiO BTR17 on macOS. A user should be able to connect over USB alone, inspect the active settings, edit a parametric equalizer (PEQ) and see what the device accepted. The app uses Rust and GPUI Kit. See the [stack research](research-stack.md) for the decision, [architecture](architecture.md) for the implementation and [development guide](development.md) for build commands.

A checked implementation task means the code exists. It does not certify hardware compatibility or a public release. The version numbers below describe planned delivery order. Some later features are already in the development build.

## First release: 0.1 on macOS

The original USB scope includes preset selection, the EQ switch, XMOS version on `2972:0088`, ten bands and a preamp. The initial Bluetooth LE scope was discovery, preset, EQ state and Bluetooth firmware. Work on 0.2 added editing without requiring a linked USB connection.

### 1. Desktop shell and packaging

- [x] Create the Cargo workspace, pin Rust and GPUI Kit, commit the lockfile and check for duplicate GPUI dependencies.
- [x] Open a single offline-capable window with English and Polish controls and system appearance.
- [x] Configure formatting, Clippy, core tests, dependency checks and native packaging in CI for three platforms.
- [x] Build a local macOS app with a Bluetooth usage description.

Acceptance: the packaged app opens without a terminal, attached hardware or an unsolicited Bluetooth prompt.

### 2. BTR17 over USB HID

- [x] Select a compatible input and output collection for report 7 by descriptor and device path, not vendor and product IDs alone.
- [x] Read the preset, EQ switch, XMOS version, preamp and available bands. Validate command, length and payload even when the sequence and CRC are zero.
- [x] Show connection details and a refresh action. Distinguish missing hardware, access denial, invalid replies and disconnects.
- [x] Protect factory slot zero against confusion with front-panel EQ OFF and allow read-only inspection of USB Bypass.

Acceptance: a front-panel preset change appears after refresh. Unplugging invalidates the session. Malformed or late replies cannot enable writes. Discovery and readback do not change settings.

### 3. BTR17 over Bluetooth LE

- [x] Start scanning on request. Handle cancellation, unavailable adapters, disabled Bluetooth and permission errors.
- [x] Discover GAIA after connecting even if the device did not advertise it. Subscribe before sending the first request. Separate notifications from replies.
- [x] Read the preset, EQ state and Bluetooth firmware without carrying over the USB version.

Acceptance: test with and without an advertised service UUID. Missing services and rejected probes must not yield a usable session. Denying Bluetooth must leave USB available. Two devices with the same name must remain separate choices.

### 4. Offline PEQ editor

- [x] Calculate peak, low-shelf, high-shelf, band-pass, low-pass, high-pass and all-pass responses at 48 kHz. Test a flat profile, preamp changes and representative frequencies.
- [x] Expose the four pass-filter types where the model supports them; keep BTR13-only types 3–6 out of other models' edits and previews.
- [x] Draw a logarithmic 20 Hz to 20 kHz graph. Distinguish the calculated draft from the confirmed curve by line style and color.
- [x] Share one draft between pointer and keyboard input. Support cancellation without a hardware write.
- [x] Enforce [route-specific limits](architecture.md#device-specific-constraints) and protect factory presets and Bypass.

Acceptance: entering the same frequency and gain by mouse or keyboard produces the same draft. Releasing a point does not apply it. Cancel restores the confirmed value. A changed target invalidates the old draft.

### 5. Verified USB writes

- [x] Implement preset selection, EQ switching, band and preamp writes. Reload the selected bank after a preset change.
- [x] Distinguish a draft, pending operation, verified result, conflict, rejection and unknown outcome.
- [x] Simulate duplicate submissions, external slot changes, lost confirmations, late replies and mismatches. Assert the number and destination of writes.

Acceptance: follow the reversible procedure below for each exposed operation. No uncertain write may cause a second write.

### 6. Desktop integration

- [x] Add open, USB scan and quit actions. Handle Dock reopen, a second launch and closing the last window without a tray.
- [x] Save language and window preferences locally. Do not persist a device link by name or port. Identify the operation and error without publishing device identifiers.

## Hardware checks

Use one record per app version, OS, model, firmware and route. Obtain explicit permission before changing hardware settings. Pause playback and record the original preset, EQ state and affected values. On an editable user preset, make one reversible change, verify it by readback, restore the original value and verify again. Stop on any uncertain write. Reconnect for inspection rather than retrying. Do not infer persistence across power cycles from a successful readback.

### BTR17 over USB HID

**Test configuration:** pasmo 0.1.0 development build, macOS 27.2.1 on Apple Silicon, FiiO BTR17, XMOS 1.31, USB HID.

| Scenario | Observed result |
| --- | --- |
| Preset 2 to User 1 | The device initially returned the new slot ID with the previous curve. Delayed reads returned the user curve. The client now waits for the bank switch. |
| Band 1 and preamp on User 1 | Each changed independently from 0.0 to −0.1 dB and back to 0.0 dB. Readback confirmed each change. |
| USB EQ switch off → on → off | Each write was confirmed. Later the device stopped answering some queries. |
| Front-panel EQ OFF | The preset query returned `0x00`. Separate EQ and preamp reads timed out, including after reconnecting the cable. |
| Manual switch to Bypass | The device returned `0xF0`, a readable curve and a false USB EQ flag. The editor remained read-only. |
| Bypass to preset 2, then refresh | Both reads matched the original settings: USB EQ flag off, first band 32 Hz, +3.4 dB, Q 0.71, preamp −6.0 dB. |

The live transition from factory slot zero to EQ OFF was covered by simulation, not by an additional physical write. See [recovery steps](user-guide.md#btr17-eq-off-and-bypass).

In a separate read-only check on the same configuration, USB discovery, connection and refresh showed User 1, the USB EQ switch off and a 0.0 dB preamp. The device view showed the same preset in English and Polish. The tester previewed a Sennheiser HD 600 profile from AutoEq and a Sennheiser HD600 profile from FiiO Community against the live curve. Both previews showed differences for all ten bands and the preamp. Neither profile was applied.

### BTR17 over Bluetooth LE

**Test configuration:** pasmo 0.1.0, local ad hoc signed macOS app, macOS 27.2.1 on Apple Silicon, FiiO BTR17, Bluetooth firmware 1.28, GAIA over GATT. No linked USB session.

| Scenario | Observed result |
| --- | --- |
| First scan and macOS permission | The 15-second scan deadline expired while the permission prompt was open. After the user granted access, a new scan found one BTR17 without restarting the app. |
| Connect, refresh, disconnect, cancel a scan, scan again and reconnect | Both connections succeeded. Preset 2, EQ on, preamp −6.0 dB and the frequency, gain and Q of all ten bands matched across reads. Factory band and preamp writes were disabled. |
| Telemetry and limits | The app displayed Bluetooth firmware 1.28, battery 80%, codec ID 0, volume 46, balance 0, gain 0 and filter 0. The graph showed a −24 dB lower limit. No write at that limit was attempted. |
| Preset 2 → User 1 | Readback confirmed the switch. A separate refresh confirmed band 1 at 32 Hz, 0.0 dB, Q 0.71 and preamp 0.0 dB. |
| Band 1 gain and preamp on User 1 | Each changed independently from 0.0 to −0.1 dB and back. Readback confirmed all four writes. A separate refresh confirmed both original values. |
| User 1 → preset 2 | Readback confirmed preset 2. A fresh read matched all ten original frequency, gain and Q values, preamp, EQ state and volume. Disconnect returned the app to offline mode. |

This test did not cover denied permission, loss of a live connection, simultaneous USB/BLE operation, other firmware versions or writes to the EQ switch, volume, balance, gain or filter. The session did not capture advertised UUIDs or test multiple devices with the same name.

#### Standalone Bluetooth LE desktop check

On macOS 27.2.1 (Apple Silicon), a locally signed pasmo 0.1.0 debug build connected to a FiiO BTR17 running Bluetooth firmware 1.28 over GAIA over GATT, without linking USB. User 1, EQ on, the 0.0 dB preamp and all ten frequencies, gains and Q values matched after **Refresh** and after disconnecting, cancelling a scan, scanning again and reconnecting. Band 5 read −0.1 dB at 500 Hz. Both languages identified the active preset and disabled the gain and filter decrements at zero. No settings were written.

At 810 × 570, the filter controls initially extended below the visible area. With the revised spacing, **Refresh** and the full filter row were visible together in both languages and both themes. One scan after relaunch found no supported devices. The next scan found the BTR17 and connected without another restart. A separate USB HID read (XMOS 1.31) matched the Bluetooth preamp and all ten frequency, gain and Q values. The USB EQ switch reported off while Bluetooth reported EQ on.

### BTR17 with USB HID and Bluetooth LE linked

**Test configuration:** pasmo 0.1.0, local ad hoc signed macOS app, macOS 27.2.1 on Apple Silicon, one FiiO BTR17, XMOS 1.31 over USB HID and Bluetooth firmware 1.28 over BLE.

#### Switching and cable recovery (read-only)

| Scenario | Observed result |
| --- | --- |
| Connect over USB, scan for BLE and link the same unit | USB remained active. The device view listed BLE as the second connection. |
| Switch from USB to BLE and back | Both routes reported preset 2, the same frequency, gain and Q for all ten bands, and a −6.0 dB preamp. The graph minimum changed from −12 dB (USB) to −24 dB (BLE) and back. The USB EQ switch reported off while BLE reported EQ on. Both curves were readable. |
| Unplug the active USB cable with the BTR17 still on | pasmo detected the loss, selected BLE and locked editing. **Refresh** cleared the lock without reconnecting BLE. The preset and all compared PEQ values matched the initial USB read. |
| Plug USB back in | BLE stayed active. A new USB scan and explicit link restored both connections. Switching to USB returned the original readings. |
| Unlink BLE while using USB | USB still refreshed with the original preset and PEQ values. **Disconnect** returned pasmo to offline mode. |

That cable removal happened while USB was idle. Two automated tests cover interrupted reads: losing the USB worker while a band request is pending, and losing USB on band 6 of a linked refresh. The latter checks that pasmo keeps the last complete BLE snapshot, blocks edits until a fresh BLE read and sends no writes.

#### Removing USB during a linked refresh

With USB active and BLE linked, both connections reported User 1 and agreed on the preamp and all ten bands. The tester unplugged USB while **Refresh** showed a read in progress. pasmo reported the interrupted read, switched to BLE and disabled the EQ switch and preset controls. One explicit BLE refresh restored editing. The preamp and all ten frequencies, gains and Q values matched the baseline.

In the first run, reconnecting the cable left BLE active, but the next USB scan crashed the app in macOS HID discovery.

After the HID fix, the tester repeated the unplug during a linked refresh in a rebuilt 0.1.0 app. The same lock and BLE recovery worked. With the cable reconnected and BLE still active, the USB scan found one BTR17. Linking it again and switching to USB succeeded without restarting pasmo. The USB and BLE readings both matched the original User 1 preamp and all ten bands. Neither run wrote settings.

#### Removing USB during a preset write

With playback paused, USB active and BLE linked, the tester authorized one change from User 1 to User 2 and unplugged USB while **Write and verify** was in progress. pasmo switched to BLE, reported an unknown write outcome and kept the last confirmed User 1 settings visible. The preset and EQ controls and both apply buttons were disabled.

One manual BLE refresh unlocked editing and showed User 2. After reconnecting and linking USB, both routes confirmed User 2. The device had accepted the change before pasmo could finish verification. The tester separately authorized restoring User 1 over USB. Readback confirmed the restoration. Both routes matched the original preamp and all ten bands (frequency, gain and Q). The USB EQ switch still reported off and BLE still reported EQ on.

This run covered lost confirmation, not the exact instant of HID transmission. The [session tests](../crates/pasmo-core/src/session/tests.rs) check that a lost confirmation results in one USB write and no replay over BLE.

#### Cross-checking writes over the other connection

In a separate session, both connections initially reported preset 2 and the same curve. Playback was paused. Each of the four writes below completed with readback on the active connection. After each write, the tester switched to the other connection for a fresh read without repeating the write.

| Write | Result on the other connection |
| --- | --- |
| BLE: select User 1 | USB reported User 1. Both connections agreed on all ten frequencies, gains and Q values, and the 0.0 dB preamp. Band 1 was a 32 Hz peak filter at 0.0 dB, Q 0.71. |
| USB: lower band 1 gain to −0.1 dB | BLE reported −0.1 dB at 32 Hz. No other compared value changed. |
| BLE: restore band 1 gain to 0.0 dB | USB reported 0.0 dB. All ten bands and the preamp matched the User 1 baseline, including the existing −0.1 dB gain at 500 Hz. |
| USB: restore preset 2 | BLE reported preset 2. Both connections matched the initial frequencies, gains, Q values and −6.0 dB preamp. The USB EQ switch still reported off, BLE still reported EQ on and volume remained 46. |

#### Changing presets on the BTR17

Before the preset recovery fix, the user selected presets on the device while both connections were linked. No settings were sent from pasmo. Both connections initially reported factory preset 2, +3.4 dB at 32 Hz and a −6.0 dB preamp.

| Action | Observed result |
| --- | --- |
| Select User 1 on the device with BLE active | The editor detected a change but showed preset 3 and locked editing. One manual refresh showed preset 6 with the lock still in place. Switching to USB cleared the lock and showed User 1. Switching back to BLE confirmed User 1 and the same ten band frequencies, gains, Q values and preamp. |
| With USB active, draft −0.2 dB at 32 Hz on User 1 without applying it, then change presets on the device | The editor automatically showed User 2, discarded the draft and disabled **Apply band**. A fresh USB read and a switch to BLE both confirmed User 2, not factory preset 2. |
| Select UserEq 1 on the device with BLE active | The device view showed User 1 without a manual refresh. Both connections matched the original User 1 readings, including 0.0 dB at 32 Hz. User 1 remained selected at disconnect. |

On the final return to **Device**, the connection controls were disabled without an error message. Selecting **Device** again enabled them and **Disconnect** returned pasmo to offline mode.

#### External preset regression check

The rebuilt pasmo 0.1.0 app used the same Mac, BTR17 firmware and linked connections. The starting preset was User 1. No hardware writes were sent from pasmo.

| Action | Observed result |
| --- | --- |
| Draft −0.2 dB at 32 Hz and navigate between Device and Equalizer without changing the preset | The draft survived an idle check. The confirmed gain stayed at 0.0 dB. |
| Step through presets on the device to User 4 with BLE active | The editor showed User 4 without a manual refresh, discarded the draft and disabled **Apply band**. USB confirmed User 4. |
| Return to User 1 on the device with USB active | The device view showed User 1 without a manual refresh. Both routes matched the initial frequency, gain and Q of every band and the original preamp. |

Repeated visits to **Device** in English and Polish left the connection controls enabled. The check did not capture a visit during the brief interval when an unchanged background read was in progress.

#### Loss of the active BLE connection

With BLE active and USB linked, the tester chose **Disconnect** for the BTR17 alone in macOS Bluetooth settings. The Bluetooth adapter stayed on and the USB cable stayed connected. Both routes initially reported User 1, 0.0 dB preamp and the same ten bands. No settings were written.

**Before the fix:** The idle check reported that the device was unavailable and locked editing. After 18 seconds, BLE was still active. **Refresh** incorrectly reported a device or preset change. **Switch connection** selected USB, but refreshing still failed until the tester chose **Unlink** to remove the failed BLE connection. A USB refresh then unlocked editing. A new BLE scan and explicit link restored both connections.

**After the fix:** In a repeat of the same test, pasmo selected USB automatically and removed the failed BLE connection. The change was visible about 13 seconds after the disconnect action in this run. Editing stayed locked in both English and Polish. One **Refresh** over USB unlocked editing. A new scan and explicit link restored BLE. The USB and BLE readings both matched the original User 1 frequencies, gains, Q values and preamp.

#### Reversible control, profile and window checks

The same local macOS build and BTR17 started on User 1. The tester saved a local backup before editing. The app confirmed each control change and restoration by readback.

| Scenario | Observed result |
| --- | --- |
| BLE active with USB linked | Volume went from 46 to 45 and back. Balance, gain and filter each went from 0 to 1 and back, one control at a time. |
| BLE alone | EQ switched from on to off and back. A fresh read confirmed EQ on. |
| Band 1 at 32 Hz | BLE accepted −24 dB and a return to 0 dB. USB accepted −12 dB. Each editor rejected a draft 0.1 dB below its minimum. The BLE editor accepted +12 dB and rejected +12.1 dB; no positive boost was written. |
| Replace the USB profile from the backup | The preview identified only band 1 as different. Applying the full profile restored 0 dB there. All ten bands and the preamp matched the backup. This did not exercise a replacement with multiple changed fields. |
| Close to tray while refreshing and again while selecting User 2 over USB | Both times the window reopened in the same process with both routes linked. The second reopening showed User 2 and a successful readback. |
| Quit while restoring User 1 over USB | The app exited. After relaunch, a fresh USB connection confirmed User 1 and the original curve. The test did not capture the final reply inside the exiting process or count wire transactions. |

After disconnecting and reconnecting both routes, the preamp and all ten frequencies, gains and Q values matched the baseline on USB and BLE. USB was active with BLE linked.

These sessions did not test applying a draft during a preset change, interrupting a multi-field profile replacement, deliberately mismatched presets, persistence after power loss or the exact firmware cutoffs for the gain limits.

### Desktop checks

On macOS, the four main views and app menu were exercised in English and Polish. A gain validation error switched languages with the draft intact. Dragging, typing, Tab from gain to Q and cancelling worked.

With pasmo 0.1.0 on macOS 27.2.1, the native accessibility tree distinguished scan results, presets, EQ bands, local profiles, AutoEq results and page buttons in both languages. With a BTR17 linked over USB HID (XMOS 1.31) and Bluetooth LE (1.28), all eight BLE adjustment buttons exposed their setting, value and direction. The unavailable gain and filter decrements were marked disabled at zero. No settings were written during this check. Full VoiceOver navigation remains unverified.

On the same Mac and BTR17, switching from ad hoc signing to [Apple Development signing](development.md#macos-signing) prompted for Bluetooth access once. After approval in the debug app, the release app discovered the BTR17 over BLE without a second prompt and linked it to the active USB HID connection. The two pasmo 0.1.0 binaries had different code hashes but identical designated requirements. This does not cover Developer ID distribution or a change of signing team.

Connections and Equalizer followed light and dark system appearance. The login launch switch changed from off to on and back; no new login was performed. An attempted display scale change left the original 2048 × 1152 mode selected. Cross-target checks covered the core on x86-64 Linux and Windows, not the native desktops or installers.

The saved local profile survived relaunch. Its offline preview identified the 500 Hz difference, and loading it restored −0.1 dB there. Core checks covered Equalizer APO and FiiO XML round trips, malformed input, the 128-band limit and live search, browse and previews from both catalogs.

### Distribution audit

In the local macOS 0.1.0 ZIP, the MIT license matched the project file and all 526 dependency entries referenced nonempty texts, up from 475. The native HIDAPI BSD terms were present alongside the Rust wrapper license, and GPUI Kit code and icon notices were separate. Both MPL-2.0 source downloads (`option-ext` 0.2.0 and `serialport` 4.10.1) matched the checksums in `Cargo.lock`.

These are packaging checks, not a legal review. In particular, `seahash` 4.1.0 supplied author names and an MIT declaration but no copyright line. Check upstream attribution before publication and audit the Windows and Linux packages separately.

### Published alpha.1 packages

Anonymous downloads of the three [alpha.1 packages](https://github.com/maciekb/pasmo/releases/tag/v0.1.0-alpha.1) matched their SHA-256 files. On Apple Silicon the isolated macOS installation launched offline and restored the language and a saved 32 Hz, +2 dB profile after relaunch. Removing the app left the profile intact. The ad hoc signature passed local verification; this was not a Gatekeeper or notarization test. The Windows archive passed an integrity check and the Debian archive contained the executable and udev rules. Neither archive check establishes installation or hardware compatibility.

## Release checklist

- [ ] Update the [changelog](../CHANGELOG.md), verify the signed tag against the reviewed commit and check the draft's notes, checksums, attestations and prerelease status before publication.
- [ ] Verify checksums on clean macOS, Windows and Linux hosts. Install and launch offline, save a profile, quit, upgrade in place and verify the profile and language survive. For a first release use an earlier development build as the baseline. Uninstall, check that the app and launcher are gone and record whether preferences remain.
- [ ] On physical Windows and Linux machines, record the OS, app version, device, firmware, connection and result for each hardware check. Do not infer device support from CI.
- [ ] Run the remote CI matrix. Sign the macOS app with the publisher's identity before permission testing.
- [ ] Repeat stages 1–6 on the installed build, including BLE discovery, denied access, reconnects and cable removal during a read.
- [ ] Verify keyboard navigation, VoiceOver, both languages, light and dark appearance, display scaling, sleep and resume.
- [ ] Close the window during readback. Confirm that verification completes, reopening works and quitting releases connections without repeating a write.
- [ ] Review dependency and asset licenses. Sign and notarize the public package. Test a fresh install and an upgrade using the same bundle identifier and signing identity.

## Later milestones

These features have implementations in the development build. Their acceptance tests remain separate from first-release certification.

| Milestone | Scope | Acceptance |
| --- | --- | --- |
| 0.2: wireless BTR17 | BLE PEQ reads and writes, battery, codec, volume, balance, filter, gain and explicit USB/BLE linking. | Verify the Bluetooth 1.27 gain threshold independently of XMOS. Mismatched presets block editing. Switching never replays an interrupted write. |
| 0.3: desktop platforms | Windows and Linux packages, HID permissions, BlueZ, system tray, Wayland and X11. Opt-in login launch on all platforms. | Read, change and restore settings on each supported route and OS. Check login launch and desktops with no tray. |
| 0.4: profiles | Local library, Equalizer APO text and FiiO XML exchange, differences, optional AutoEq and FiiO catalogs. | Import and preview work offline without writes. Interrupted replacement reports verified fields and requires a fresh read. |
| Additional models | BTR13/15 HID, EH11 BLE, K17 serial and LAN, and a separate Classic adapter for BTR7/13/15/17. | Test each model and route independently. Verify full 31-band K17 LAN uploads and RFCOMM on each OS before claiming BTR7 support. |

Development code also includes the GAIA V1.2 Classic frame and status handling, BTR13 filter types 0–6, EH11 configuration versions 1.0–1.3 with a cached handshake firmware value, BTR17 HID firmware command `0x0B` with [one fresh USB open on an initial firmware timeout](architecture.md#device-specific-constraints), and K17 Serial **Save to device** plus disconnect. Unit tests cover these paths; they remain unverified on hardware.

The [USB session fixtures](../crates/pasmo-core/src/usb/recovery.rs) simulate a missing version and a late 1.34 reply. On hardware, separately check connecting and linking with no firmware reply, the reported descriptor or unknown version after refresh, and loss of the active USB route. Do not infer firmware cutoffs or driver timing from these simulations.

K17 Serial regression checks use a scripted port and clock with the session and serial worker. They cover stale acknowledgements in both input queues, split preset replies, the two-second boundary, preparation and transmission failures, write counts and disconnect. Desktop tests check save status in both languages. These checks do not establish driver behavior, real reply timing or persistence after power loss.

For BTR13/15/7 Classic, simulated streams cover fragmented replies, an extra band reply during a preset check, preset changes and lost write confirmation. The six- and seven-byte layouts come from protocol tests, not independent hardware captures. Verify both the layout and reply order separately on each model before claiming hardware compatibility.

If BTR7 becomes a first-release requirement, move RFCOMM validation ahead of stage 2. Changing GUI libraries cannot add Bluetooth Classic support to `btleplug`.
