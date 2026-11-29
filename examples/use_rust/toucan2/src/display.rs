//! Vertical 68x160 status renderer for the Toucan 2 `nice!view` (Sharp LS013B7DH03).
//!
//! Displays output transport + BLE profile index, active per-endpoint Ctrl/GUI swap badge
//! (`CG:MAC` / `CG:STD`), active layer name, central/peripheral battery, and WPM.

use core::fmt::Write;

use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::ascii::{FONT_6X10, FONT_6X13_BOLD};
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle};
use embedded_graphics::text::Text;
use heapless::String;
use rmk::display::{DisplayRenderer, RenderContext};
use rmk::state::is_ctrl_gui_swapped;
use rmk::types::battery::BatteryStatus;
use rmk::types::ble::BleState;
use rmk::types::connection::ConnectionType;

const LAYER_NAMES: [&str; 5] = ["BASE", "NAV", "SYM", "ADJ", "MOU"];

pub struct ToucanDisplayRenderer;

impl DisplayRenderer<BinaryColor> for ToucanDisplayRenderer {
    async fn render<D: DrawTarget<Color = BinaryColor>>(&mut self, ctx: &RenderContext, display: &mut D) {
        let _ = display.clear(BinaryColor::Off);

        let bold = MonoTextStyle::new(&FONT_6X13_BOLD, BinaryColor::On);
        let text = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);
        let inverted = MonoTextStyle::new(&FONT_6X10, BinaryColor::Off);
        let line_style = PrimitiveStyle::with_stroke(BinaryColor::On, 1);
        let fill_on = PrimitiveStyle::with_fill(BinaryColor::On);

        // Header
        let _ = Text::new("TOUCAN2", Point::new(8, 14), bold).draw(display);
        let _ = Line::new(Point::new(2, 20), Point::new(65, 20))
            .into_styled(line_style)
            .draw(display);

        // Output transport & BLE profile index
        let mut out_buf: String<16> = String::new();
        match ctx.connection.decide_active().unwrap_or(ctx.connection.preferred) {
            ConnectionType::Usb => {
                let _ = write!(out_buf, "OUT: USB");
            }
            ConnectionType::Ble => {
                let state = match ctx.connection.selected_profile().state {
                    BleState::Connected => "OK",
                    BleState::Advertising => "AD",
                    BleState::Inactive => "--",
                };
                let _ = write!(out_buf, "BT{} {}", ctx.connection.selected, state);
            }
        }
        let _ = Text::new(&out_buf, Point::new(4, 36), text).draw(display);

        // Per-endpoint Ctrl/GUI swap badge
        let cg_on = is_ctrl_gui_swapped();
        if cg_on {
            let _ = Rectangle::new(Point::new(4, 44), Size::new(60, 14))
                .into_styled(fill_on)
                .draw(display);
            let _ = Text::new("CG: MAC", Point::new(10, 54), inverted).draw(display);
        } else {
            let _ = Rectangle::new(Point::new(4, 44), Size::new(60, 14))
                .into_styled(line_style)
                .draw(display);
            let _ = Text::new("CG: STD", Point::new(10, 54), text).draw(display);
        }

        // Active layer
        let layer_name = LAYER_NAMES.get(ctx.layer as usize).copied().unwrap_or("L?");
        let _ = Text::new("LAYER", Point::new(4, 74), text).draw(display);
        let _ = Text::new(layer_name, Point::new(14, 90), bold).draw(display);

        let _ = Line::new(Point::new(2, 98), Point::new(65, 98))
            .into_styled(line_style)
            .draw(display);

        // Split & battery
        let mut l_batt: String<16> = String::new();
        format_battery(&mut l_batt, "L", ctx.battery.0);
        let _ = Text::new(&l_batt, Point::new(4, 114), text).draw(display);

        let mut r_batt: String<16> = String::new();
        if ctx.peripherals_connected.first().copied().unwrap_or(false) {
            let pb = ctx
                .peripheral_batteries
                .first()
                .map(|b| b.0)
                .unwrap_or(BatteryStatus::Unavailable);
            format_battery(&mut r_batt, "R", pb);
        } else {
            let _ = write!(r_batt, "R:  ---");
        }
        let _ = Text::new(&r_batt, Point::new(4, 128), text).draw(display);

        // WPM footer
        let mut wpm_buf: String<16> = String::new();
        let _ = write!(wpm_buf, "WPM:{:>3}", ctx.wpm);
        let _ = Text::new(&wpm_buf, Point::new(4, 148), text).draw(display);
    }
}

fn format_battery(buf: &mut String<16>, side: &str, status: BatteryStatus) {
    match status {
        BatteryStatus::Available { charge_state: _, level } => {
            if let Some(pct) = level {
                let _ = write!(buf, "{}: {:>3}%", side, pct);
            } else {
                let _ = write!(buf, "{}:  --%", side);
            }
        }
        BatteryStatus::Unavailable => {
            let _ = write!(buf, "{}:  --%", side);
        }
    }
}
