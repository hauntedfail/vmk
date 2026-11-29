#![no_std]
#![no_main]

#[macro_use]
mod macros;

use defmt::{info, unwrap};
use defmt_rtt as _;
use embassy_executor::Spawner;
use embassy_nrf::gpio::{Input, Level, Output, OutputDrive, Pull};
use embassy_nrf::interrupt::{self, InterruptExt};
use embassy_nrf::mode::Async;
use embassy_nrf::peripherals::{RNG, SAADC, TWISPI0, USBD};
use embassy_nrf::saadc::{self, AnyInput, Input as _, Saadc};
use embassy_nrf::{Peri, bind_interrupts, rng, twim, usb};
use embassy_time::Timer;
use nrf_mpsl::Flash;
use nrf_sdc::mpsl::MultiprotocolServiceLayer;
use nrf_sdc::{self as sdc, mpsl};
use panic_probe as _;
use rmk::ble::{SDC_PACKET_SIZE, SDC_RX_BUFFERS, SDC_TX_BUFFERS};
use rmk::config::StorageConfig;
use rmk::debounce::default_debouncer::DefaultDebouncer;
use rmk::futures::future::join3;
use rmk::input_device::adc::{AnalogEventType, NrfAdc};
use rmk::input_device::battery::{BatteryProcessor, ChargingStateReader};
use rmk::input_device::iqs5xx::{Iqs5xx, Iqs5xxConfig, Iqs5xxMode};
use rmk::input_device::touch::{TouchProcessor, TouchProcessorConfig};
use rmk::matrix::Matrix;
use rmk::run_all;
use rmk::split::peripheral::run_rmk_split_peripheral;
use rmk::storage::new_storage_without_keymap;
use rmk::watchdog::Nrf52Watchdog;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    USBD => usb::InterruptHandler<USBD>;
    SAADC => saadc::InterruptHandler;
    RNG => rng::InterruptHandler<RNG>;
    TWISPI0 => twim::InterruptHandler<TWISPI0>;
    EGU0_SWI0 => nrf_sdc::mpsl::LowPrioInterruptHandler;
    CLOCK_POWER => nrf_sdc::mpsl::ClockInterruptHandler, usb::vbus_detect::InterruptHandler;
    RADIO => nrf_sdc::mpsl::HighPrioInterruptHandler;
    TIMER0 => nrf_sdc::mpsl::HighPrioInterruptHandler;
    RTC0 => nrf_sdc::mpsl::HighPrioInterruptHandler;
});

#[embassy_executor::task]
async fn mpsl_task(mpsl: &'static MultiprotocolServiceLayer<'static>) -> ! {
    mpsl.run().await
}

fn build_sdc<'d, const N: usize>(
    p: nrf_sdc::Peripherals<'d>,
    rng: &'d mut rng::Rng<Async>,
    mpsl: &'d MultiprotocolServiceLayer,
    mem: &'d mut sdc::Mem<N>,
) -> Result<nrf_sdc::SoftdeviceController<'d>, nrf_sdc::Error> {
    sdc::Builder::new()?
        .support_adv()
        .support_peripheral()
        .support_dle_peripheral()
        .support_phy_update_peripheral()
        .support_le_2m_phy()
        .central_count(0)?
        .peripheral_count(1)?
        .buffer_cfg(
            SDC_PACKET_SIZE as u16,
            SDC_PACKET_SIZE as u16,
            SDC_TX_BUFFERS,
            SDC_RX_BUFFERS,
        )?
        .build(p, rng, mpsl, mem)
}

fn init_adc(adc_pin: AnyInput, adc: Peri<'static, SAADC>) -> Saadc<'static, 1> {
    let config = saadc::Config::default();
    let channel_cfg = saadc::ChannelConfig::single_ended(adc_pin.degrade_saadc());
    interrupt::SAADC.set_priority(interrupt::Priority::P3);
    saadc::Saadc::new(adc, Irqs, config, [channel_cfg])
}

fn ble_addr() -> [u8; 6] {
    let ficr = embassy_nrf::pac::FICR;
    let high = u64::from(ficr.deviceid(1).read());
    let addr = high << 32 | u64::from(ficr.deviceid(0).read());
    let addr = addr | 0x0000_c000_0000_0000;
    unwrap!(addr.to_le_bytes()[..6].try_into())
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    info!("VMK Toucan 2 peripheral (right) booting");
    let mut nrf_config = embassy_nrf::config::Config::default();
    nrf_config.dcdc.reg0_voltage = Some(embassy_nrf::config::Reg0Voltage::_3V3);
    nrf_config.dcdc.reg0 = true;
    nrf_config.dcdc.reg1 = true;
    let p = embassy_nrf::init(nrf_config);

    let mpsl_p = mpsl::Peripherals::new(p.RTC0, p.TIMER0, p.TEMP, p.PPI_CH19, p.PPI_CH30, p.PPI_CH31);
    let lfclk_cfg = mpsl::raw::mpsl_clock_lfclk_cfg_t {
        source: mpsl::raw::MPSL_CLOCK_LF_SRC_RC as u8,
        rc_ctiv: mpsl::raw::MPSL_RECOMMENDED_RC_CTIV as u8,
        rc_temp_ctiv: mpsl::raw::MPSL_RECOMMENDED_RC_TEMP_CTIV as u8,
        accuracy_ppm: 500,
        skip_wait_lfclk_started: mpsl::raw::MPSL_DEFAULT_SKIP_WAIT_LFCLK_STARTED != 0,
    };
    static MPSL: StaticCell<MultiprotocolServiceLayer> = StaticCell::new();
    static SESSION_MEM: StaticCell<mpsl::SessionMem<1>> = StaticCell::new();
    let mpsl = MPSL.init(unwrap!(mpsl::MultiprotocolServiceLayer::with_timeslots(
        mpsl_p,
        Irqs,
        lfclk_cfg,
        SESSION_MEM.init(mpsl::SessionMem::new()),
    )));
    spawner.spawn(mpsl_task(&*mpsl).unwrap());

    let sdc_p = sdc::Peripherals::new(
        p.PPI_CH17, p.PPI_CH18, p.PPI_CH20, p.PPI_CH21, p.PPI_CH22, p.PPI_CH23, p.PPI_CH24, p.PPI_CH25, p.PPI_CH26,
        p.PPI_CH27, p.PPI_CH28, p.PPI_CH29,
    );
    let mut rng = rng::Rng::new(p.RNG, Irqs);
    let mut sdc_mem = sdc::Mem::<
        { rmk::ble::calculate_sdc_memory_size(0, 1, SDC_PACKET_SIZE, SDC_TX_BUFFERS, SDC_RX_BUFFERS) },
    >::new();
    let sdc = unwrap!(build_sdc(sdc_p, &mut rng, mpsl, &mut sdc_mem));

    // Seeed XIAO nRF52840 battery sense: P0.14 open-drain active-low enables the 1M / 510k VBAT divider on P0.31.
    let _vbat_enable = Output::new(p.P0_14, Level::Low, OutputDrive::Standard0Disconnect1);
    let is_charging_pin = Input::new(p.P0_17, Pull::Up);
    let saadc = init_adc(p.P0_31.degrade_saadc(), p.SAADC);
    saadc.calibrate().await;

    // Toucan 2 right matrix (col2row): 4 rows x 6 cols (mirrored column order vs left).
    let (row_pins, col_pins) = config_matrix_pins_nrf!(
        peripherals: p,
        input: [P0_19, P0_28, P1_01, P0_29],
        output: [P1_12, P1_11, P0_05, P0_10, P0_04, P0_09]
    );

    // Azoteq TPS43 (IQS572) trackpad over TWIM0: SDA=P1.13, SCL=P1.15, RST=P1.14, RDY=P0.02.
    let mut tps_rst = Output::new(p.P1_14, Level::Low, OutputDrive::Standard);
    Timer::after_millis(10).await;
    tps_rst.set_high();
    Timer::after_millis(20).await;

    let mut twim_cfg = twim::Config::default();
    twim_cfg.frequency = twim::Frequency::K400;
    twim_cfg.sda_pullup = true;
    twim_cfg.scl_pullup = true;
    static I2C_BUF: StaticCell<[u8; 64]> = StaticCell::new();
    let i2c_buf = I2C_BUF.init([0u8; 64]);
    let tps_i2c = twim::Twim::new(p.TWISPI0, p.P1_15, p.P1_13, Irqs, i2c_buf, twim_cfg);
    let tps_rdy = Input::new(p.P0_02, Pull::None);

    let mut trackpad = Iqs5xx::new(0, tps_i2c, Some(tps_rdy))
        .with_mode(Iqs5xxMode::RawTouch)
        .with_config(Iqs5xxConfig {
            flip_x: false,
            flip_y: false,
            switch_xy: true,
            active_report_rate_ms: Some(8),
            idle_report_rate_ms: 25,
            lp2_report_rate_ms: Some(640),
            filter_settings: Some(0x0B),
        });
    let mut touch_processor = TouchProcessor::new(TouchProcessorConfig {
        device_id: 0,
        touchpad_id: 0,
        hold_ms: 500,
        two_finger_double_tap_window_ms: 250,
        invert_scroll_y: true,
        swipe_throttle_ms: 1200,
        release_touch_on_scroll: true,
        ..Default::default()
    });

    let storage_config = StorageConfig {
        start_addr: 0xA0000,
        num_sectors: 32,
        ..Default::default()
    };
    let flash = Flash::take(mpsl, p.NVMC);
    let mut storage = new_storage_without_keymap(flash, storage_config).await;

    let mut matrix = Matrix::<_, _, _, 4, 6, true>::new(row_pins, col_pins, DefaultDebouncer::new());
    let mut adc_device = NrfAdc::new(
        saadc,
        [AnalogEventType::Battery],
        [0],
        embassy_time::Duration::from_secs(12),
        None,
    );
    let mut battery_processor = const { BatteryProcessor::new(510, 1510) };
    let mut charging = ChargingStateReader::new(is_charging_pin, true);
    let mut watchdog_runner = Nrf52Watchdog::default_runner(p.WDT);

    join3(
        run_all!(matrix, trackpad, adc_device, charging, storage, watchdog_runner),
        run_all!(touch_processor, battery_processor),
        run_rmk_split_peripheral(0, sdc, ble_addr()),
    )
    .await;
}
