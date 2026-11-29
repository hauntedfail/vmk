# VMK Toucan 2 Firmware (Pure Rust / RMK + Rynk)

Pure-Rust split BLE/USB firmware for the **beekeeb Toucan 2** (Seeed XIAO nRF52840 + Sharp 144x168 Memory LCD + Azoteq TPS43 / IQS572 trackpad), configured with **Rynk** live keymap/layout protocol for VMK Studio.

## Hardware Mapping

- **Left half (`toucan2_left`, central):**
  - Matrix (`col2row`, 4x6): rows `P0.19, P0.28, P1.01, P0.29`, cols `P0.09, P0.04, P0.10, P0.05, P1.11, P1.12`
  - Display: Sharp LS013B7DH05 (144x168 native `Deg0`) over `SPIM0` (`SCK=P1.13`, `MOSI=P1.15`, `MISO=P1.14`, `CS=P0.03` active-high, 1 MHz)
  - Battery sense: `P0.31` (SAADC, 1M/510k divider enabled by `P0.14` open-drain active-low), charger state `P0.17` (active-low)
  - Host protocol: USB HID + BLE HID (5 profiles) + **Rynk** (`GetLayout` baked from `keyboard.toml`, hardware unlock keys `(0,0)+(0,5)`) + hardware watchdog
- **Right half (`toucan2_right`, peripheral):**
  - Matrix (`col2row`, 4x6): rows `P0.19, P0.28, P1.01, P0.29`, cols `P1.12, P1.11, P0.05, P0.10, P0.04, P0.09`
  - Trackpad: Azoteq TPS43 (`IQS572`) over `TWIM0` (`SDA=P1.13`, `SCL=P1.15`, `RST=P1.14`, `RDY=P0.02`, 400 kHz, `switch_xy=true`, 8 ms active / 640 ms LP2, filter `0x0B`)
  - Local `TouchProcessor`: 1-finger cursor, 2-finger scroll (inverted Y, releases `Touch` layer on scroll), 1/2/3-finger tap, hold drag, 2-finger double-tap (`F19`), pinch in/out, 3-finger swipes
  - Battery sense: `P0.31` (`P0.14` open-drain active-low), charger state `P0.17` (active-low) + hardware watchdog

## Flash & Bootloader Compatibility Warning (Seeed XIAO nRF52840)

- RMK (`nrf-sdc`) links at `FLASH ORIGIN = 0x00001000` (bounded to `< 0x000A0000`, below `StorageConfig` at `0xA0000` and the Adafruit bootloader at `0xF4000`).
- **One-way SoftDevice reclaim**: The stock Seeed XIAO nRF52840 ships with Nordic SoftDevice S140 at `0x00001000..0x00027000`, while default ZMK builds link at `0x00027000`. Flashing an RMK UF2 starting at `0x00001000` overwrites the pre-flashed S140 SoftDevice.
- **Switching back to ZMK later**: Either rebuild ZMK with `-S nrf52840-nosd` (linking ZMK at `0x00001000`) or restore your backed-up `CURRENT.UF2` containing S140 before flashing a `0x00027000` ZMK image.

## Build UF2 Images

```bash
./scripts/build-uf2.sh
```

Outputs `dist/toucan2_left.uf2` and `dist/toucan2_right.uf2` (nRF52840 UF2 family `0xADA52840`, base `0x00001000`, bounded `< 0x000A0000`).
