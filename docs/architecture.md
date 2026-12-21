# Architecture

pasmo is one desktop process. The GPUI window owns presentation state. A Tokio runtime executes device operations and online catalog requests. There is no background audio engine, separate daemon or local HTTP server.

## Where changes belong

| Responsibility | Entry point |
| --- | --- |
| Startup, navigation, command dispatch, offline working copy | [main.rs](../crates/pasmo/src/main.rs) |
| Status messages rendered in the selected GUI language | [message.rs](../crates/pasmo/src/message.rs) |
| Scanning, device controls and human-readable errors | [device.rs](../crates/pasmo/src/device.rs) |
| PEQ graph, keyboard input and draft state | [editor.rs](../crates/pasmo/src/editor.rs) |
| Local library, file dialogs, focus and preview rendering | [library.rs](../crates/pasmo/src/library.rs) |
| Preview transitions and load decisions | [state.rs](../crates/pasmo/src/library/state.rs) |
| Single instance, settings, tray, native menus and login items | [platform.rs](../crates/pasmo/src/platform.rs) |
| Build diagnostics, licenses and manual GitHub release checks | [about.rs](../crates/pasmo/src/about.rs) |
| Device types, endpoints, transport interface and errors | [pasmo-core](../crates/pasmo-core/src/lib.rs) |
| Target selection, validation, readback and partial results | [session.rs](../crates/pasmo-core/src/session.rs) |
| Filter response and file or catalog formats | [peq.rs](../crates/pasmo-core/src/peq.rs), [profiles.rs](../crates/pasmo-core/src/profiles.rs), [fiio.rs](../crates/pasmo-core/src/profiles/fiio.rs) |

## From a draft to a confirmed value

`Editor` holds a confirmed profile, a numeric draft and the entered text for each band. Only valid values update the numeric draft. Selecting another band preserves invalid text; that band cannot be applied until the input is corrected or cancelled. Applying a field emits an `Edit`. Offline, `Desktop` updates its working copy. Online, it dispatches a `Command::Set` with the revision of the active `Snapshot`. The view never builds a device frame.

`Desktop` lends the `Session` to one task at a time. While idle and connected, it probes every eight seconds. A user command arriving during a probe can run only if the probe succeeded and the state did not change. The UI blocks additional submits while a write is pending. Closing to the tray preserves the session. Quitting waits for an outstanding session operation before disconnecting.

When a BTR17 preset changes mid-read, pasmo discards the incomplete bank and makes one fresh read after 500 ms. If the selection is still moving, editing stays locked and the next idle probe reads both linked banks again. A stable disagreement, failed write or lost confirmation does not qualify for automatic recovery. When a probe finishes without a change, the window updates its connection controls without replacing the draft.

If a BLE request fails because the peripheral is no longer available, the transport reports a lost connection, not a preset change. The session drops the failed route and selects the linked USB connection, if present. Its cached settings remain read-only until an explicit refresh succeeds. This does not retry the failed operation. If the USB peer fails a check during a BLE edit, drop the failed USB route and keep verified BLE fields. One explicit BLE refresh can then unlock editing. A preset mismatch alone does not remove a route.

For a hardware edit, `Session`:

1. Rejects a stale revision, a blocked session or a disagreement between linked presets. It checks the requested field against the capabilities of the active connection.
2. Rechecks the preset and compares the live field with the snapshot. BTR17 band and preamp writes target the **current** preset without carrying its ID, so the session checks the slot again just before writing. These checks reduce risk but cannot make the operation atomic with front-panel input.
3. Skips a value that already matches. Otherwise it sends one write and reads back the field on the same connection. Sending a frame or receiving an acknowledgement is not enough.
4. Compares the reply with the expected device representation and rechecks the preset. A preset change requires a fresh snapshot. Only confirmed state reaches the editor.

`Command::Replace` validates the complete ten-band BTR17 profile before processing the preamp and bands in order. `Session::verified()` reports completed fields if a later step fails. A lost confirmation can leave a change on the device. Never retry automatically, roll back blindly or replay through a linked connection. See the [failure recovery instructions](user-guide.md#if-a-write-fails).

## Exchange results

A `Link` read or field write returns either success on a usable link or a `Failure` carrying both the public diagnostic and a private `Disposition`. `Session` uses the disposition to keep or retire that route. For example, `Stale` from a moving preset permits another read, but `Stale` from a cancelled USB worker does not. Only the USB reply deadline can supply the token for the initial firmware recovery below. It does not authorize reopening until the worker has joined. Classic V1.2 keeps a band local until both slot checks finish.

An input overflow before a USB write retires the handle without sending the edit. A local refusal on a healthy link does not retire it, but a failed BLE or LAN transport can return the same diagnostic with a retirement decision. Losing either linked peer during an edit removes that peer without discarding already verified fields. A fallback stays locked until a successful refresh.

K17 Serial save has a separate result: not sent (with the preparation failure), unconfirmed (retire the port), or a protocol acknowledgement. The acknowledgement says nothing about persistence after power loss. Ordinary field writes still require the session's independent readback and preset checks. Protocols do not share framing, queues or clocks.

## Device-specific constraints

- [USB HID](../crates/pasmo-core/src/usb.rs) uses a dedicated blocking worker per connection. On macOS, discovery and opening devices share a separate process-lifetime thread. The system HID manager uses the run loop of the thread that first initialized it, even after the last device disconnects. Discovery checks the input and output collection for report 7. HID requests start sequence at zero and increment per frame. Some BTR17 replies have zero sequence and CRC fields. Match the command, length and payload, including the band index. A reply must arrive before the 1.8 s deadline, including when a blocking read returns late. A timeout or terminal frame error fences the handle. The separate 5 s worker timeout cancels the link.
- BTR17 USB prefers a valid HID firmware reply (`0x0B`). Only when connecting or adding USB, a reply timeout on that command allows one fresh open after the worker exits. Recheck the selected path, model and bidirectional report 7 and restart the entire bank. That handle never queries firmware, even on refresh. Use only its own valid `bcdDevice` for `2972:0088`, otherwise leave the version unknown. A malformed matching reply without a valid replacement, lost device, cancellation, worker timeout or failed required read does not qualify. Never reopen automatically during use or replay a write. BTR13 and BTR15 USB do not request firmware.
- A BTR17 on XMOS 1.31 can return preset `0x00` for both factory slot zero and front-panel EQ OFF. Require a live EQ reply when validating that slot. A false EQ flag is a valid response. Bypass (`0xF0`) is readable over USB. After an observed USB slot change, including across a firmware-timeout reopen, wait 500 ms before reading the curve because the preset ID can change before the DSP bank does. This delay is a client precaution, not a firmware guarantee.
- [Bluetooth LE](../crates/pasmo-core/src/ble.rs) and [Bluetooth Classic](../crates/pasmo-core/src/classic.rs) are distinct transports. [GAIA](../crates/pasmo-core/src/gaia.rs) handles protocol framing. Discover services after connecting instead of relying solely on advertisements. BTR17 BLE requests discard notifications already queued before transmission. Those packets cannot be replies to the new request, even if the command matches. The EH11 uses its own BLE protocol. Its version handshake `0x0002` accepts configuration versions 1.0, 1.1, 1.1.1 and 1.3; that handshake version is also the reported firmware value, without the unverified `0x0802` command.
- BTR13/15/7 Bluetooth Classic use the GAIA V1.2 frame. Request bodies start with `00 0A 04`, followed by the command and payload; replies start with `00 0A 84`, command high byte, status, command low byte and payload. A nonzero status rejects the request, including a status-only ACK. Legacy band records carry a filter-type byte; replies without that byte default to peak. BTR13 supports peak, low shelf, high shelf, band pass, low pass, high pass and all pass (FiiO XML codes 0–6); BTR15, BTR7, BTR17, EH11 and K17 use peak, low shelf and high shelf only (0–2). Equalizer APO text uses `PK`, `LSC`, `HSC`, `BP`, `LP`, `HP` and `AP`; gain is omitted for the four pass filters.
- For BTR13/15/7 Classic, only six data bytes (peak) or seven (explicit supported type) form a band reply. Never strip a guessed prefix. The session requires all ten bands on a custom preset. For each band the adapter checks the preset (`0304`), requests the slot and index (`0302`), then checks the same preset again before returning the value. An extra `0302` during either preset check invalidates the exchange and retires the link. This assumes ordered replies: without a slot, index or transaction ID in the reply, a single substituted frame or a delay beyond the checked interval can escape detection. Equal values in separate exchanges are valid.
- A BTR17 USB and BLE link requires explicit user selection. Each route keeps its own firmware and limits. BTR17 band gain normally starts at −12 dB. The −24 dB lower limit requires XMOS 1.34 or newer on USB, or Bluetooth firmware 1.27 or newer on BLE. The preamp stays within ±12 dB.
- [K17 serial](../crates/pasmo-core/src/k17/serial.rs) and [K17 LAN](../crates/pasmo-core/src/k17/lan.rs) have different slot IDs and value grids. Serial can change a single band, commits the active preset with the explicit **Save to device** command, and sends the device disconnect command when closing. A save requires the current snapshot revision, an editable user slot 7–16 and a live preset check. Immediately before `A7 00 01`, discard the parser tail and clear only the serial driver's input. If clearing fails, retire the port without sending the save. After a possible send, require `BB` before the two-second deadline. Otherwise report an unknown outcome, drop the connection and block writes without retry. A byte already in flight can still arrive after clearing: `BB` carries no request ID. LAN sends a full 31-band bank and must preserve untouched records. Neither route has an independent global preamp.

## Data representation

The core represents frequency in whole Hz, gain and preamp in tenths of a dB, and Q in hundredths. The graph uses a logarithmic 20 Hz to 20 kHz axis and a 48 kHz response calculation. Keep rounding and route limits in the core even when the editor validates inputs.

`Desktop` supplies `PreviewState` with a target (applied profile and revision, hardware mode and Control document identity) separately from write availability. A change to either invalidates the preview, its confirmation and pending catalog or import requests. Only a target change resets the draft flag: a scan can lock or unlock editing without changing the text. The library checks the request generation before accepting a catalog result or an import file selection. Exports use the data prepared before the destination picker opens.

Each load button captures the current action and confirmation step. Showing another preview, reopening Profiles or cancelling retires the old action, even if the curve is identical. The view handles scrolling, focus and asynchronous work. Only a current load action can return a `Replace` event, and `Desktop` still checks pending work and the device revision before dispatch. Import, preview and local persistence do not issue hardware commands. See [Profiles and privacy](user-guide.md#profiles-and-privacy) for the network boundary.

On entry to Profiles, the library checks for offline drafts, including invalid text. A preview compares against applied settings, not those drafts. Loading requires confirmation if it would discard a draft or replace an applied curve that is neither the initial flat curve nor in the local library.

The file importer checks the XML root, module paths, parameters and indexed bands before returning a curve. The supported Control 0.0.1 layout maps exactly to the integer curve representation. The DSP 1.0 layout has flags, raw per-band codes and an Extended module; its recognition returns a refusal rather than a `Profile`. The importer does not fall back to another layout after an error.

Each importer owns its filter spellings. Equalizer APO (`apo_shape`) and Control (`control_shape`) independently accept their named aliases and single digits `0`–`6`. Community (`community_shape`) requires a JSON integer in that range, never a string. Add new spellings only to the intended importer. `Shape::from_code` defines the shared meaning of numeric codes; `Shape::uses_gain` governs when APO can omit gain. Importing a shape does not authorize writing it to a device.

A Control document owns the original bytes and replaceable field offsets separately from `Profile`. An imported preview carries that document to the offline working copy by source identity, even if another source has an identical curve. A failed import leaves the preview and draft intact. Source export patches only applied changes and an explicitly requested XML name; an ambiguous field prevents the save. The document is never serialized into the local library or sent with a hardware command.
