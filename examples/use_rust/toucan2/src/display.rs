//! 144x168 status renderer for the Toucan 2 Sharp Memory LCD (LS013B7DH05).
//!
//! Displays output transport + BLE profile index, active per-endpoint Ctrl/GUI swap badge
//! (`CG: MAC` / `CG: STD`), active layer name, central/peripheral battery + charging state, and WPM.

use core::fmt::Write;

use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::ascii::{FONT_6X10, FONT_6X13_BOLD, FONT_9X18_BOLD};
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Line, PrimitiveStyle, Rectangle};
use embedded_graphics::text::Text;
use heapless::String;
use rmk::display::{DisplayRenderer, RenderContext};
use rmk::state::is_ctrl_gui_swapped;
use rmk::types::battery::{BatteryStatus, ChargeState};
use rmk::types::ble::BleState;
use rmk::types::connection::ConnectionType;

const LAYER_NAMES: [&str; 5] = ["BASE", "NAV", "SYM", "ADJ", "MOU"];

pub struct ToucanDisplayRenderer;

impl DisplayRenderer<BinaryColor> for ToucanDisplayRenderer {
    async fn render<D: DrawTarget<Color = BinaryColor>>(&mut self, ctx: &RenderContext, display: &mut D) {
        let _ = display.clear(BinaryColor::Off);

        let title = MonoTextStyle::new(&FONT_9X18_BOLD, BinaryColor::On);
        let bold = MonoTextStyle::new(&FONT_6X13_BOLD, BinaryColor::On);
        let text = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);
        let inverted = MonoTextStyle::new(&FONT_6X13_BOLD, BinaryColor::Off);
        let line_style = PrimitiveStyle::with_stroke(BinaryColor::On, 1);
        let fill_on = PrimitiveStyle::with_fill(BinaryColor::On);

        // Header (144px wide)
        let _ = Text::new("TOUCAN 2", Point::new(36, 18), title).draw(display);
        let _ = Line::new(Point::new(6, 25), Point::new(137, 25))
            .into_styled(line_style)
            .draw(display);

        // Output transport & BLE profile index
        let mut out_buf: String<24> = String::new();
        match ctx.connection.decide_active().unwrap_or(ctx.connection.preferred) {
            ConnectionType::Usb => {
                let _ = write!(out_buf, "OUT: USB");
            }
            ConnectionType::Ble => {
                let state = match ctx.connection.selected_profile().state {
                    BleState::Connected => "CONN",
                    BleState::Advertising => "ADV",
                    BleState::Inactive => "IDLE",
                };
                let _ = write!(out_buf, "BLE {} [{}]", ctx.connection.selected, state);
            }
        }
        let _ = Text::new(&out_buf, Point::new(8, 43), bold).draw(display);

        // Per-endpoint Ctrl/GUI swap badge
        let cg_on = is_ctrl_gui_swapped();
        if cg_on {
            let _ = Rectangle::new(Point::new(8, 52), Size::new(128, 20))
                .into_styled(fill_on)
                .draw(display);
            let _ = Text::new("CG SWAP: MAC", Point::new(36, 66), inverted).draw(display);
        } else {
            let _ = Rectangle::new(Point::new(8, 52), Size::new(128, 20))
                .into_styled(line_style)
                .draw(display);
            let _ = Text::new("CG SWAP: STD", Point::new(36, 66), bold).draw(display);
        }

        // Active layer
        let layer_name = LAYER_NAMES.get(ctx.layer as usize).copied().unwrap_or("L?");
        let _ = Text::new("LAYER", Point::new(8, 89), text).draw(display);
        let _ = Text::new(layer_name, Point::new(56, 94), title).draw(display);

        let _ = Line::new(Point::new(6, 104), Point::new(137, 104))
            .into_styled(line_style)
            .draw(display);

        // Split & battery
        let mut l_batt: String<24> = String::new();
        format_battery(&mut l_batt, "LEFT ", ctx.battery.0);
        let _ = Text::new(&l_batt, Point::new(8, 122), bold).draw(display);

        let mut r_batt: String<24> = String::new();
        if ctx.peripherals_connected.first().copied().unwrap_or(false) {
            let pb = ctx
                .peripheral_batteries
                .first()
                .map(|b| b.0)
                .unwrap_or(BatteryStatus::Unavailable);
            format_battery(&mut r_batt, "RIGHT", pb);
        } else {
            let _ = write!(r_batt, "RIGHT:  ---");
        }
        let _ = Text::new(&r_batt, Point::new(8, 140), bold).draw(display);

        // WPM footer
        let mut wpm_buf: String<24> = String::new();
        let _ = write!(wpm_buf, "WPM: {:>3}", ctx.wpm);
        let _ = Text::new(&wpm_buf, Point::new(8, 160), text).draw(display);
    }
}

fn format_battery(buf: &mut String<24>, side: &str, status: BatteryStatus) {
    match status {
        BatteryStatus::Available { charge_state, level } => {
            let chg = if matches!(charge_state, ChargeState::Charging) {
                "+"
            } else {
                " "
            };
            if let Some(pct) = level {
                let _ = write!(buf, "{}: {:>3}%{}", side, pct, chg);
            } else {
                let _ = write!(buf, "{}:  --%{}", side, chg);
            }
        }
        BatteryStatus::Unavailable => {
            let _ = write!(buf, "{}:  --%", side);
        }
    }
}
