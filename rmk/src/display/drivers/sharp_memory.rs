//! [`DisplayDriver`] implementation for Sharp Memory LCD panels
//! (LS013B7DH03 / nice!view, LS013B7DH05, LS027B7DH01).
//!
//! Sharp Memory LCDs use an active-high chip select (`SCS`) and expect LSB-first
//! bit order on the wire. To work with standard MSB-first SPI buses without
//! special controller configuration, this driver bit-reverses command and gate
//! line address bytes and packs framebuffer pixels MSB-first so each scanline
//! transfers directly.
//!
//! # Example
//!
//! ```rust,ignore
//! use rmk::display::{DisplayProcessor, drivers::sharp_memory::{Ls013b7dh03, Rotation}};
//!
//! let display = Ls013b7dh03::new(spi_bus, cs_pin).with_rotation(Rotation::Deg90);
//! let mut processor = DisplayProcessor::with_renderer(display, my_renderer);
//! run_all!(matrix, processor);
//! ```

use core::convert::Infallible;

use embassy_time::Timer;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_hal::digital::OutputPin;
use embedded_hal_async::spi::SpiBus;

use super::super::DisplayDriver;

// Sharp Memory LCD mode bits in MSB-first SPI wire order (LSB-first on the panel:
// M0 = write 0x01, M1 = VCOM 0x02, M2 = clear 0x04).
const CMD_WRITE: u8 = 0x80;
const CMD_VCOM: u8 = 0x40;
const CMD_CLEAR: u8 = 0x20;
const DUMMY_BYTE: u8 = 0x00;

/// Minimum SCS setup time before the first SCLK edge (LS013B7DH03 datasheet: 6 us).
const CS_SETUP_US: u64 = 6;
/// Minimum SCS hold time after the last SCLK edge (LS013B7DH03 datasheet: 2 us).
const CS_HOLD_US: u64 = 2;

/// Clockwise display rotation applied when mapping [`DrawTarget`] coordinates
/// to the panel's native scanlines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Rotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

/// Async driver for Sharp Memory LCD panels over an MSB-first SPI bus.
///
/// # Generics
///
/// - `SPI` — async SPI bus (`embedded_hal_async::spi::SpiBus<u8>`), configured
///   for SPI Mode 0 (CPOL=0, CPHA=0), MSB-first, <= 1–2 MHz.
/// - `CS` — chip-select output pin (active-high for Sharp Memory LCDs).
/// - `ROW_BYTES` — bytes per panel scanline (`width / 8`).
/// - `HEIGHT` — number of panel scanlines (`1..=255`).
pub struct SharpMemoryDisplay<SPI, CS, const ROW_BYTES: usize, const HEIGHT: usize>
where
    SPI: SpiBus<u8>,
    CS: OutputPin,
{
    spi: SPI,
    cs: CS,
    framebuffer: [[u8; ROW_BYTES]; HEIGHT],
    dirty: [bool; HEIGHT],
    vcom: bool,
    rotation: Rotation,
    invert: bool,
}

/// Sharp LS013B7DH03 (160x68, used by nice!view).
pub type Ls013b7dh03<SPI, CS> = SharpMemoryDisplay<SPI, CS, 20, 68>;

/// Sharp LS013B7DH05 (144x168).
pub type Ls013b7dh05<SPI, CS> = SharpMemoryDisplay<SPI, CS, 18, 168>;

/// Sharp LS027B7DH01 (400x240).
pub type Ls027b7dh01<SPI, CS> = SharpMemoryDisplay<SPI, CS, 50, 240>;

impl<SPI, CS, const ROW_BYTES: usize, const HEIGHT: usize> SharpMemoryDisplay<SPI, CS, ROW_BYTES, HEIGHT>
where
    SPI: SpiBus<u8>,
    CS: OutputPin,
{
    /// Native panel width in pixels.
    pub const WIDTH: usize = ROW_BYTES * 8;
    /// Native panel height in scanlines.
    pub const HEIGHT: usize = HEIGHT;

    /// Create a new Sharp Memory LCD driver with a blank framebuffer.
    pub fn new(spi: SPI, cs: CS) -> Self {
        const {
            core::assert!(ROW_BYTES > 0, "Sharp Memory LCD row width must be non-zero");
            core::assert!(
                HEIGHT >= 1 && HEIGHT <= 255,
                "Sharp Memory LCD height must be in 1..=255"
            );
        }
        Self {
            spi,
            cs,
            framebuffer: [[0u8; ROW_BYTES]; HEIGHT],
            dirty: [false; HEIGHT],
            vcom: false,
            rotation: Rotation::Deg0,
            invert: false,
        }
    }

    /// Set the clockwise display rotation.
    pub fn with_rotation(mut self, rotation: Rotation) -> Self {
        self.rotation = rotation;
        self
    }

    /// Invert pixel polarity.
    ///
    /// By default `BinaryColor::On` maps to bit `1` (reflective/white) and
    /// `BinaryColor::Off` maps to bit `0` (dark). Enabling `invert` swaps this
    /// so `BinaryColor::On` draws dark ink on a light reflective background.
    pub fn with_invert(mut self, invert: bool) -> Self {
        self.invert = invert;
        self
    }

    /// Return the next VCOM mode flag and toggle the internal VCOM phase.
    fn next_vcom_flag(&mut self) -> u8 {
        self.vcom = !self.vcom;
        if self.vcom { CMD_VCOM } else { 0 }
    }

    /// Send the hardware All Clear command and reset the software framebuffer.
    pub async fn clear_panel(&mut self) {
        let cmd = [CMD_CLEAR | self.next_vcom_flag(), DUMMY_BYTE];
        let _ = self.cs.set_high();
        Timer::after_micros(CS_SETUP_US).await;
        let _ = self.spi.write(&cmd).await;
        let _ = self.spi.flush().await;
        Timer::after_micros(CS_HOLD_US).await;
        let _ = self.cs.set_low();

        let fill = if self.invert { 0xFF } else { 0x00 };
        self.framebuffer = [[fill; ROW_BYTES]; HEIGHT];
        self.dirty = [false; HEIGHT];
    }

    /// Map a logical coordinate (according to `self.rotation`) to native `(x, y)`.
    fn map_point(&self, point: Point) -> Option<(usize, usize)> {
        let (x, y) = match self.rotation {
            Rotation::Deg0 => (point.x, point.y),
            Rotation::Deg90 => (point.y, (HEIGHT as i32 - 1) - point.x),
            Rotation::Deg180 => ((Self::WIDTH as i32 - 1) - point.x, (HEIGHT as i32 - 1) - point.y),
            Rotation::Deg270 => ((Self::WIDTH as i32 - 1) - point.y, point.x),
        };
        if x < 0 || y < 0 || x >= Self::WIDTH as i32 || y >= HEIGHT as i32 {
            return None;
        }
        Some((x as usize, y as usize))
    }

    /// Update a single native pixel and mark its scanline dirty if it changed.
    fn set_native_pixel(&mut self, x: usize, y: usize, color: BinaryColor) {
        let lit = matches!(color, BinaryColor::On) ^ self.invert;
        let byte_idx = x / 8;
        let bit_mask = 0x80u8 >> (x & 7);
        let cell = &mut self.framebuffer[y][byte_idx];
        let next = if lit { *cell | bit_mask } else { *cell & !bit_mask };
        if next != *cell {
            *cell = next;
            self.dirty[y] = true;
        }
    }
}

impl<SPI, CS, const ROW_BYTES: usize, const HEIGHT: usize> OriginDimensions
    for SharpMemoryDisplay<SPI, CS, ROW_BYTES, HEIGHT>
where
    SPI: SpiBus<u8>,
    CS: OutputPin,
{
    fn size(&self) -> Size {
        match self.rotation {
            Rotation::Deg0 | Rotation::Deg180 => Size::new(Self::WIDTH as u32, HEIGHT as u32),
            Rotation::Deg90 | Rotation::Deg270 => Size::new(HEIGHT as u32, Self::WIDTH as u32),
        }
    }
}

impl<SPI, CS, const ROW_BYTES: usize, const HEIGHT: usize> DrawTarget for SharpMemoryDisplay<SPI, CS, ROW_BYTES, HEIGHT>
where
    SPI: SpiBus<u8>,
    CS: OutputPin,
{
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(point, color) in pixels {
            if let Some((x, y)) = self.map_point(point) {
                self.set_native_pixel(x, y, color);
            }
        }
        Ok(())
    }

    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        let fill = if matches!(color, BinaryColor::On) ^ self.invert {
            0xFF
        } else {
            0x00
        };
        for y in 0..HEIGHT {
            if self.framebuffer[y].iter().any(|&b| b != fill) {
                self.framebuffer[y].fill(fill);
                self.dirty[y] = true;
            }
        }
        Ok(())
    }
}

impl<SPI, CS, const ROW_BYTES: usize, const HEIGHT: usize> DisplayDriver
    for SharpMemoryDisplay<SPI, CS, ROW_BYTES, HEIGHT>
where
    SPI: SpiBus<u8>,
    CS: OutputPin,
{
    async fn init(&mut self) {
        let _ = self.cs.set_low();
        self.clear_panel().await;
    }

    async fn flush(&mut self) {
        if !self.dirty.iter().any(|&d| d) {
            return;
        }

        let cmd = [CMD_WRITE | self.next_vcom_flag()];
        let _ = self.cs.set_high();
        Timer::after_micros(CS_SETUP_US).await;

        let mut ok = self.spi.write(&cmd).await.is_ok();
        if ok {
            for y in 0..HEIGHT {
                if !self.dirty[y] {
                    continue;
                }
                let line_addr = [((y + 1) as u8).reverse_bits()];
                if self.spi.write(&line_addr).await.is_err()
                    || self.spi.write(&self.framebuffer[y]).await.is_err()
                    || self.spi.write(&[DUMMY_BYTE]).await.is_err()
                {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            ok = self.spi.write(&[DUMMY_BYTE]).await.is_ok() && self.spi.flush().await.is_ok();
        }

        Timer::after_micros(CS_HOLD_US).await;
        let _ = self.cs.set_low();

        if ok {
            self.dirty = [false; HEIGHT];
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use embedded_hal::digital::{ErrorType as DigitalErrorType, OutputPin};
    use embedded_hal_async::spi::{ErrorType as SpiErrorType, SpiBus};

    use super::*;
    use crate::test_support::test_block_on;

    #[derive(Default)]
    struct BusLog {
        cs_high: bool,
        transactions: Vec<Vec<u8>>,
        current: Vec<u8>,
    }

    struct MockCs(Rc<RefCell<BusLog>>);
    impl DigitalErrorType for MockCs {
        type Error = Infallible;
    }
    impl OutputPin for MockCs {
        fn set_low(&mut self) -> Result<(), Self::Error> {
            let mut log = self.0.borrow_mut();
            if log.cs_high {
                let tx = core::mem::take(&mut log.current);
                log.transactions.push(tx);
                log.cs_high = false;
            }
            Ok(())
        }
        fn set_high(&mut self) -> Result<(), Self::Error> {
            let mut log = self.0.borrow_mut();
            assert!(!log.cs_high, "CS asserted while already high");
            log.cs_high = true;
            Ok(())
        }
    }

    struct MockSpi(Rc<RefCell<BusLog>>);
    impl SpiErrorType for MockSpi {
        type Error = Infallible;
    }
    impl SpiBus<u8> for MockSpi {
        async fn read(&mut self, _words: &mut [u8]) -> Result<(), Self::Error> {
            Ok(())
        }
        async fn write(&mut self, words: &[u8]) -> Result<(), Self::Error> {
            let mut log = self.0.borrow_mut();
            assert!(log.cs_high, "SPI write occurred while active-high CS was low");
            log.current.extend_from_slice(words);
            Ok(())
        }
        async fn transfer(&mut self, _read: &mut [u8], _write: &[u8]) -> Result<(), Self::Error> {
            Ok(())
        }
        async fn transfer_in_place(&mut self, _words: &mut [u8]) -> Result<(), Self::Error> {
            Ok(())
        }
        async fn flush(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
    }

    fn make_display<const ROW_BYTES: usize, const HEIGHT: usize>() -> (
        SharpMemoryDisplay<MockSpi, MockCs, ROW_BYTES, HEIGHT>,
        Rc<RefCell<BusLog>>,
    ) {
        let log = Rc::new(RefCell::new(BusLog::default()));
        let display = SharpMemoryDisplay::new(MockSpi(log.clone()), MockCs(log.clone()));
        (display, log)
    }

    #[test]
    fn init_sends_all_clear_with_active_high_cs() {
        let (mut display, log) = make_display::<2, 4>();
        test_block_on(display.init());

        let log = log.borrow();
        assert!(!log.cs_high);
        assert_eq!(log.transactions, vec![vec![CMD_CLEAR | CMD_VCOM, DUMMY_BYTE]]);
    }

    #[test]
    fn flush_skips_clean_buffer_and_sends_only_dirty_lines_with_vcom_toggle() {
        let (mut display, log) = make_display::<2, 4>();
        test_block_on(display.init());
        log.borrow_mut().transactions.clear();

        // Clean flush emits no SPI traffic.
        test_block_on(display.flush());
        assert!(log.borrow().transactions.is_empty());

        // Draw pixel (0, 0) and pixel (15, 2).
        Pixel(Point::new(0, 0), BinaryColor::On).draw(&mut display).unwrap();
        Pixel(Point::new(15, 2), BinaryColor::On).draw(&mut display).unwrap();
        test_block_on(display.flush());

        // VCOM was true after init, so this flush has VCOM=false (CMD_WRITE only).
        assert_eq!(
            log.borrow().transactions,
            vec![vec![
                CMD_WRITE,
                1u8.reverse_bits(),
                0x80,
                0x00,
                DUMMY_BYTE,
                3u8.reverse_bits(),
                0x00,
                0x01,
                DUMMY_BYTE,
                DUMMY_BYTE,
            ]]
        );

        // Next dirty flush toggles VCOM back to true.
        log.borrow_mut().transactions.clear();
        Pixel(Point::new(1, 0), BinaryColor::On).draw(&mut display).unwrap();
        test_block_on(display.flush());
        assert_eq!(
            log.borrow().transactions,
            vec![vec![
                CMD_WRITE | CMD_VCOM,
                1u8.reverse_bits(),
                0xC0,
                0x00,
                DUMMY_BYTE,
                DUMMY_BYTE,
            ]]
        );
    }

    #[test]
    fn rotation_maps_logical_dimensions_and_coordinates() {
        let (display, _log) = make_display::<20, 68>();
        assert_eq!(display.size(), Size::new(160, 68));

        let mut rotated = display.with_rotation(Rotation::Deg90);
        assert_eq!(rotated.size(), Size::new(68, 160));
        // Logical (0, 0) under Deg90 -> native (0, 67).
        Pixel(Point::new(0, 0), BinaryColor::On).draw(&mut rotated).unwrap();
        assert_eq!(rotated.framebuffer[67][0], 0x80);
        assert!(rotated.dirty[67]);
        assert!(!rotated.dirty[0]);

        // Logical (67, 159) under Deg90 -> native (159, 0).
        Pixel(Point::new(67, 159), BinaryColor::On).draw(&mut rotated).unwrap();
        assert_eq!(rotated.framebuffer[0][19], 0x01);
        assert!(rotated.dirty[0]);
    }

    #[test]
    fn invert_flips_pixel_polarity() {
        let (display, _log) = make_display::<2, 4>();
        let mut display = display.with_invert(true);
        test_block_on(display.init());
        assert_eq!(display.framebuffer[0], [0xFF, 0xFF]);

        Pixel(Point::new(0, 0), BinaryColor::On).draw(&mut display).unwrap();
        assert_eq!(display.framebuffer[0], [0x7F, 0xFF]);
    }
}
