---
title: Hardware Compatibility
description: Supported Fujitsu ScanSnap scanners (S1500, iX500, iX1500), non-Fujitsu SANE backends, and USB discovery with discover-scanner.
---

`scan-station` works out of the box with Fujitsu ScanSnap duplex document scanners and supports any USB scanner backed by SANE and `scanbd`.

## Fujitsu ScanSnap Scanners

Fujitsu ScanSnap models such as the **S1500**, **iX500**, and **iX1500** (using the SANE `fujitsu` backend) are supported with zero configuration. Used ScanSnap S1500 units are inexpensive and feature a gravity-fed ADF duplex tray with a physical scan button.

| View | Photo |
|---|---|
| **Front** (ADF tray &amp; scan button) | ![Fujitsu ScanSnap S1500 Front](../../assets/ScanSnap_S1500_Front.jpg) |
| **Rear** (USB &amp; power connections) | ![Fujitsu ScanSnap S1500 Rear](../../assets/ScanSnap_S1500_Rear.jpg) |

## Non-Fujitsu SANE Backends

`vendor` is the **SANE backend name**—it names `/etc/sane.d/<vendor>.conf` and `/etc/scanbd/<vendor>.conf`, and is passed to `sane-scan-pdf` as the device backend. Common non-Fujitsu backends include:

- `canon_dr` (Canon imageFORMULA / DR-series)
- `epsonds` (Epson WorkForce / ES-series)
- `epjitsu` (Fujitsu fi-series / S1100 / S1300i requiring firmware)

By default, `discover-scanner` searches `lsusb` output for the `vendor` name. Because SANE backend names rarely appear verbatim in `lsusb` descriptions, set `usb_match` (via `--usb-match`, `SCAN_USB_MATCH`, or `[scan] usb_match`) to either a case-insensitive description substring or a USB ID (`vvvv` or `vvvv:pppp` from `lsusb`):

```toml
[scan]
vendor = "canon_dr"
usb_match = "1083"   # or "Canon Electronics"; env: SCAN_USB_MATCH
```

## Discovering Your Scanner

Run `discover-scanner` inside the container (or standalone) to verify USB detection:

```sh
# Auto-detect Fujitsu scanner (default)
discover-scanner

# Specify a SANE backend explicitly
discover-scanner --vendor canon_dr

# Match by lsusb description substring or USB VID:PID
discover-scanner --vendor canon_dr --usb-match "Canon Electronics"
discover-scanner --vendor canon_dr --usb-match 1083:1660
```

At container startup and whenever the scanner wakes from sleep or reconnects, `discover-scanner --watch` writes `usb 0x<vid> 0x<pid>` into `/etc/sane.d/<vendor>.conf` and `/etc/scanbd/<vendor>.conf`, restricts `dll.conf` in both directories to `<vendor>` (so unrelated backends like `escl` do not interfere), waits until SANE can open the device, and restarts `scanbd` automatically.
