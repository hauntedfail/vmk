MEMORY
{
  /* Seeed XIAO nRF52840 with Adafruit nRF52 UF2 bootloader (reclaims S140 SoftDevice 0x1000..0x27000).
   * Upper bound stops at StorageConfig::start_addr (0xA0000), well below storage and boot_partition (0xF4000).
   * WARNING: Flashing at 0x00001000 overwrites the pre-flashed S140 SoftDevice; returning to ZMK requires
   * building ZMK with `-S nrf52840-nosd` or restoring the backed-up CURRENT.UF2 SoftDevice image. */
  FLASH : ORIGIN = 0x00001000, LENGTH = 0x9F000
  RAM : ORIGIN = 0x20000008, LENGTH = 255K
}
