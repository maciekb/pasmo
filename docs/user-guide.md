# Using pasmo

## Installation

Download the package and matching `.sha256` file for your platform from the [download table](../README.md#download). Save both in the same folder and verify them before installation. A matching checksum detects a corrupted or changed download, but does not establish who published it; a checksum from the same source is not an independent signature.

### macOS

The ZIP is for Apple Silicon and macOS 13 or later. In Terminal, change to the download folder and run:

```sh
shasum -a 256 -c pasmo-0.1.0-alpha.2-macos-arm64.zip.sha256
```

Only continue if the result is `OK`. Open the ZIP and move `pasmo.app` to Applications. This build is ad hoc signed, not Developer ID signed or notarized; Gatekeeper may block it. Do not bypass system protections. If blocked, wait for a trusted signed and notarized release or build from source.

### Windows

The installer is for x64 Windows. In PowerShell, change to the download folder and compare the hash with the first value in the checksum file:

```powershell
Get-FileHash -Algorithm SHA256 .\pasmo-0.1.0-alpha.2-windows-x86_64.exe
Get-Content .\pasmo-0.1.0-alpha.2-windows-x86_64.exe.sha256
```

Only continue if the hashes match. Run the installer and follow its prompts. The installer is unsigned and Windows may warn or block it; do not bypass system protections. If blocked, wait for a trusted signed release or build from source.

### Linux

The Debian package is for amd64. In a terminal, change to the download folder and run:

```sh
sha256sum -c pasmo-0.1.0-alpha.2-linux-x86_64.deb.sha256
sudo apt install ./pasmo-0.1.0-alpha.2-linux-x86_64.deb
```

Run the install command only if the checksum reports `OK`. The package installs udev rules for device access; reconnect the device after installation if needed. Do not run the graphical app as root.

### Updates and removal

There is no automatic updater. Check the [releases page](https://github.com/maciekb/pasmo/releases) for a newer version, download and verify its package and checksum, then quit pasmo before installing it. Replace the app in Applications on macOS, run the new installer on Windows, or install the new Debian package with `sudo apt install ./<package>.deb` on Linux. Back up your profiles first.

To remove pasmo, quit it and move `pasmo.app` to Trash on macOS, uninstall it from Windows Settings → Apps, or run `sudo apt remove pasmo` on Debian-based Linux. Disable **Start at login** first if enabled. Removing the app does not necessarily remove your configuration or exported files; see [profiles and privacy](#profiles-and-privacy).

Start in **Connections**. If you only want to design a curve, go straight to **Equalizer**. Offline edits do not change the sound coming from your computer. Save the working copy in **Profiles** before quitting.

Use **Tab** and **Shift+Tab** to move between controls. The view scrolls to the focused row. Press **Enter** or **Space** to activate a focused button.

With a screen reader, the **Connect** and link buttons identify the scan result by name, connection and list number. In **Device**, the **−** and **+** buttons include the setting, current value and direction of change. **Equalizer** identifies each band by number. In **Profiles**, preview and delete buttons identify their target, and the arrows are named **Previous page** and **Next page**.

## Connections

These are the routes implemented in the app. For results on specific hardware, see the [verification record](implementation-plan.md#hardware-checks).

| Connection | Models | How to connect |
| --- | --- | --- |
| USB HID | BTR13, BTR15, BTR17 | Use a data cable, close other FiiO control apps and choose **USB HID**. |
| Bluetooth LE | BTR17, EH11 | Wake the device, enable Bluetooth and choose **Bluetooth LE**. Allow access when the system asks. |
| Bluetooth Classic | BTR7, BTR13, BTR15, BTR17 | Pair the device in system settings first, then scan in pasmo. |
| K17 USB Serial | K17 | Connect the RS232 USB port, not the USB audio input. Select the matching serial port. |
| K17 LAN | K17 | Enter the player's IPv4 address on your local network and choose **Connect via LAN**. Close other control clients first. |

For a scan, choose **Connect** next to the correct result. Matching names do not prove that two results are the same device. **Device** becomes available after a successful read. Check the connection, preset and any reported firmware before editing. **Refresh** reads settings again and may discard a draft. **Disconnect** returns to offline editing.

Reading a BTR13, BTR15 or BTR7 curve over Bluetooth Classic takes up to ten extra preset checks. Leave the preset unchanged until the read finishes. If pasmo detects an extra band reply, it disconnects instead of using a partial curve. Reconnect and check the settings before editing. If confirmation was lost, do not repeat the write.

On macOS, the first Bluetooth LE scan may time out while the permission prompt is open. If you grant access, select **Bluetooth LE** again to start a new scan. You do not need to restart pasmo.

On BTR17 you can connect by USB or Bluetooth LE alone. To use both, connect one way, scan the other way and choose **Same unit · link for this session** only if you know both results belong to the same physical unit. Use **Switch connection** to change the active route or **Unlink** to drop the second one. If the presets disagree, editing stops. Linking does not persist after disconnect.

When you connect or link BTR17 over USB, a missing firmware reply can delay connection. After 1.8 seconds pasmo can open the selected USB device once more and read all settings again. It then uses the USB descriptor version, if available, until you disconnect. With an unknown version or XMOS below 1.34, band gain starts at −12 dB instead of −24 dB. The preamp stays within ±12 dB. A timeout during later use ends the USB connection instead.

When both connections are linked, apply a change **once** on the active connection. Wait for **Verified by readback**. To check the result through the other connection, choose **Switch connection** and compare the preset and values. Do not apply the same change again.

If the active connection drops while the other one is still linked, pasmo selects the remaining connection and locks editing. Choose **Refresh** and check the preset and curve before editing. For example, if BLE drops while USB stays connected, check that **Device** shows USB HID before refreshing.

Restoring the cable or Bluetooth connection does not recreate the link. In **Connections**, scan for the missing route and choose **Same unit · link for this session** for the same BTR17.

### Changing presets on the BTR17

Changing presets on the device can discard an unapplied draft. After selecting a preset, give pasmo time to read the new curve. If the preset changes during a read, pasmo checks again automatically and keeps editing locked until the readings agree. If a conflict remains, choose **Refresh** and compare the preset and curve before editing. **User 2** and factory preset **2** are different slots.

### BTR17 EQ OFF and Bypass

On the tested BTR17, **EQ OFF** on the device screen stopped EQ reads even though USB still listed the device. Select **Bypass** or an active preset on the device, then reconnect in pasmo. Reconnecting the cable alone did not restore reads. Bypass allows inspection, not editing. The USB EQ switch alone does not tell you whether the device is in **EQ OFF**. In a linked session, USB reported the switch off while BLE reported EQ on and both connections returned the same curve.

## Editing a curve

**Pause playback before changing a preset, toggling EQ, adjusting volume or applying edits.** A device control can change the sound immediately. The draft controls in **Equalizer** work differently:

1. On a BTR device, choose a user preset in **Device**. Factory presets and Bypass protect the curve from edits.
2. Select a band by number. Drag its point for frequency and gain, or enter values in the fields. Q controls bandwidth. Choose the filter type with the buttons. BTR13 offers peak, low shelf, high shelf, band pass, low pass, high pass and all pass; other supported models offer peak and shelves. The graph uses Q and ignores gain for the four pass filters, and Equalizer APO text omits gain for them. A comma or period works as the decimal separator. `*` marks a changed band and `!` marks invalid input. Switching bands keeps the invalid text. Correct it using the range and step shown below the field, or choose **Cancel band**.
3. Compare the solid draft with the dashed curve (**Applied** offline, **Confirmed** on hardware). The values next to the buttons include the baseline filter type. For invalid input, the graph keeps the last valid value and lists it below the plot, even if you select another band. This is a calculation at 48 kHz, not a measurement. Releasing a point does not send anything.
4. Choose **Apply band** for the selected band or **Cancel band** to restore its confirmed values. The preamp has separate apply and cancel buttons where available.
5. On hardware, wait for **Verified by readback** before making the next change. This confirms the current value, not persistence after power loss.

The graph's screen reader summary gives the frequency and gain ranges, identifies the curves and lists changed bands and preamp changes. Use the numbered band buttons and fields to inspect or edit individual values.

The available controls depend on the route and firmware. A K17 LAN edit sends all 31 bands of the active preset, even when only one band changed. Avoid simultaneous edits from another controller.

On K17 Serial, choose **Save to device** in **Device** after editing a user preset (**User 1**–**User 10**, serial slot IDs 7–16). Keep the preset selected. pasmo discards queued replies before saving. **Saved to device** means an acknowledgement arrived in time, not that the settings will survive a power cycle. A delayed reply still in transit can look identical. If confirmation is lost, reconnect and inspect the preset without repeating the save. **Disconnect** sends the disconnect command on a healthy connection.

### If a write fails

- **Conflict or editing locked:** check the device and preset, then refresh. Compare the fresh values before editing again.
- **Unknown outcome:** do not repeat the write. Reconnect and read the device first. The device may have accepted the change before the connection failed.
- **Partial replacement:** note which fields were verified. A profile is applied in steps, not as one reversible transaction. Read the device again before deciding what remains to be changed.

## Profiles and privacy

**Profiles** works with the offline editor and BTR17. Saving or exporting uses the preview if one is open, otherwise the applied settings offline or the confirmed settings on the device. An unapplied edit is not part of that profile. Deleting a different local profile leaves the preview open. Deleting the profile being previewed closes it.

On macOS, the **File** menu opens the same import and export dialogs from any tab and takes you to **Profiles**. Each export command names its source. If no profile is available, import or preview one first.

- **Save profile** stores a local copy. Its confirmation clears when you edit the name or change the source. Names can use up to 256 UTF-8 bytes. If that name already holds a different curve, review the name and choose **Confirm overwrite** or **Cancel**. To remove a local copy, choose **Delete…**, check the name and choose **Confirm delete** or **Cancel**. Neither action changes the device.
- **Import** opens a preview of a UTF-8 Equalizer APO parametric text file or a FiiO Control 0.0.1 XML file with a compatible EQ layout, up to 1 MiB and 128 bands. Text files use decimal points, a `Preamp:` line and consecutively numbered `ON` filters (`PK`, `LSC`, `HSC`, `BP`, `LP`, `HP`, `AP`; `BPQ`, `LPQ`, `HPQ` and `APQ` are accepted as input aliases).
- FiiO DSP 1.0 files with the K17/K19 31-band layout do not open a curve preview. The code units are not confirmed and the file does not give a preamp value. This does not establish support for any hardware export.
- After import, check the file name above the differences. **Close preview** or **Escape** in Profiles closes a file, local or online preview without changing your draft. Save and Export return to the applied or confirmed settings. If a confirmation is open, **Escape** cancels it first. Press **Escape** again to close the preview.
- Import errors, export errors and export confirmations stay visible at the top of **Profiles** as you scroll. If another import fails, the error identifies the preview still in use. Changing the source clears the previous export confirmation.
- **Export source XML** writes the original Control document from the active preview or from the curve loaded into the offline editor in this session. With no applied edits it writes identical bytes. After applying edits it changes only those fields, by band index. It keeps the model, version, XML name, description and unrelated data. It refuses to round values or discard ambiguous source markup.
- To name a copy differently, enter **New XML name** and choose **Export XML with new name**. The limit is 256 UTF-8 bytes for the new name; pasmo does not shorten the source name. The library's **Name** field does not rename a source XML document.
- **Export new XML** creates a BTR17-style Control file when the selected curve has no source document, or a BTR13 file when the curve contains band-pass, low-pass, high-pass or all-pass filters. **Export text** converts the selected curve to Equalizer APO and does not carry XML metadata. **Save profile** stores only the name and curve in the library; opening that saved profile does not restore the XML document.
- **AutoEq** downloads the index from GitHub and filters it locally. Preview downloads the selected file. **Community** sends the query to FiiO. Leave it empty to browse.
- **Preview** compares the applied or confirmed settings with the profile, not with your draft. In the online catalog, differences appear under the selected result. **Close preview**, a new search, a page change or switching catalogs closes that online preview.
- Offline, choose **Load into editor**. To reach it by keyboard after clicking **Preview**, wait for the differences to appear. Press **Tab** twice for a saved profile (past **Delete…**) or once for a catalog result, then press **Enter**.
- Even if the preview matches the applied settings, pasmo asks before discarding a draft, including invalid text. This also applies if you open **Profiles** during a scan. Choose **Cancel** to keep your work or **Discard changes and load** to replace it.
- On a writable BTR17 preset, review all ten bands and the preamp, then choose **Replace hardware profile** and confirm. Save a copy of the original first.

Local preferences and profiles live in `settings.json` and `library.json` in the [application configuration directory](development.md#local-data). If pasmo cannot read the library or detects an external change, it blocks local saves and deletions. Export any unsaved curve before restarting. Back up the file before repairing it.

To back up settings and named profiles, quit pasmo and copy `settings.json` and `library.json` from the directory for your system to a safe location:

- macOS: `~/Library/Application Support/com.maciekb.pasmo/`
- Windows: `%APPDATA%\maciekb\pasmo\config\` (paste this path into File Explorer).
- Linux: `$XDG_CONFIG_HOME/pasmo/`, or `~/.config/pasmo/` if `XDG_CONFIG_HOME` is unset.

To restore, quit pasmo and copy the saved files back to that directory, replacing the current files. You can also export individual profiles as text or XML; exported files are separate from the library and must be backed up or deleted separately. To remove local preferences and saved profiles after uninstalling, delete the configuration directory after making any backup you want to keep. This does not reset device settings or remove profiles you exported elsewhere.

Local editing and saved profiles do not require an account or internet access. AutoEq requests its index and selected profiles from GitHub; Community searches send your query to FiiO. Those services receive the requests under their own privacy policies. Bluetooth and local-network connections communicate with your device.

## Build information and updates

Open **Settings → About pasmo** for the version, commit, platform, licenses and issue tracker. **Copy diagnostics** copies only the version, commit, operating system and CPU architecture, not profiles or device identifiers.

**Check for Updates…** requests the public release list from GitHub using the app version in the user agent. Stable builds consider only stable releases. Prerelease builds also consider prereleases. **Open release** opens the selected version in your browser. pasmo does not check in the background, download an installer or install updates automatically.

## Language and window behavior

On first launch pasmo selects Polish for a Polish system locale and English otherwise. The header button names the language you can switch to. The app follows the system's light or dark appearance.

Open **Settings** from the header or the pasmo menu. The shortcut is **Command+,** on macOS and **Ctrl+,** on Windows and Linux. **Close to tray** keeps the session alive when a tray is available. Reopen from the tray, the Dock on macOS, or by launching pasmo again. **Quit pasmo** ends the session. **Start at login** is opt-in and may require approval in system settings.
