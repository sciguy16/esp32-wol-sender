#![no_std]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, \
    especially those holding buffers for the duration of a data transfer."
)]
#![expect(clippy::large_stack_frames)]

use core::{
    net::Ipv4Addr,
    sync::atomic::{AtomicI32, Ordering},
};
use embassy_executor::Spawner;
use embassy_net::{
    DhcpConfig,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_time::{Duration, Timer};
use esp_backtrace as _;
pub use esp_hal::gpio::Level;
use esp_hal::{
    clock::CpuClock, gpio::Output, rng::Rng, rtc_cntl::Rtc,
    timer::timg::TimerGroup,
};
use esp_radio::{Controller as WifiController, wifi::WifiDevice};
use log::{error, info};

extern crate alloc;

mod wifi;

// https://github.com/embassy-rs/static-cell/issues/16
macro_rules! make_static {
    ($t:ty, $val:expr) => (make_static!($t, $val,));
    ($t:ty, $val:expr, $(#[$m:meta])*) => {{
        $(#[$m])*
        static STATIC_CELL: ::static_cell::StaticCell<$t> = ::static_cell::StaticCell::new();
        STATIC_CELL.init_with(|| $val)
    }};
}

include!("../wifi_creds.rs");

const LOCAL_PORT: u16 = 2000;
const WOL_PORT: u16 = 9;

const WOL_LEN: usize = 6 + 6 * 16;
const WOL_PREFIX: [u8; 6] = [0xff; 6];

static LED_MODE: AtomicI32 = AtomicI32::new(0);
const LED_MODE_ON: i32 = 0;
const LED_MODE_FAST_BLINK: i32 = 1;
const LED_MODE_SLOW_BLINK: i32 = 2;
const LED_MODE_OFF: i32 = 3;

pub async fn main(spawner: Spawner) -> ! {
    // generator version: 1.1.0

    esp_println::logger::init_logger_from_env();

    let config = esp_hal::Config::default().with_cpu_clock(CpuClock::max());
    let peripherals = esp_hal::init(config);

    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 98768);

    let mut rtc = Rtc::new(peripherals.LPWR);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0);

    let led = Output::new(
        peripherals.GPIO22,
        Level::Low,
        esp_hal::gpio::OutputConfig::default(),
    );
    spawner.spawn(led_task(led)).ok();
    LED_MODE.store(LED_MODE_ON, Ordering::Relaxed);

    info!("Embassy initialized!");

    let radio_init = &*make_static!(
        WifiController<'static>,
        esp_radio::init().expect("Failed to initialise Wi-Fi/BLE controller"),
    );

    let (wifi_controller, wifi_interface) =
        esp_radio::wifi::new(radio_init, peripherals.WIFI, Default::default())
            .expect("Failed to initialise Wi-Fi controller");

    let net_conf = embassy_net::Config::dhcpv4(DhcpConfig::default());

    let rng = Rng::new();
    let seed = u64::from(rng.random()) << 32 | u64::from(rng.random());

    LED_MODE.store(LED_MODE_FAST_BLINK, Ordering::Relaxed);

    // Init network stack
    info!("init network stack");
    let (stack, runner) = make_static!(
        (embassy_net::Stack, embassy_net::Runner<WifiDevice>),
        embassy_net::new(
            wifi_interface.sta,
            net_conf,
            make_static!(
                embassy_net::StackResources::<3>,
                embassy_net::StackResources::<3>::new()
            ),
            seed
        )
    );
    log::info!("spawn net management tasks");

    spawner.spawn(wifi::connection(wifi_controller)).ok();
    spawner.spawn(wifi::net_task(runner)).ok();

    info!("Waiting for link up...");
    loop {
        if stack.is_link_up() {
            break;
        }
        Timer::after(Duration::from_millis(500)).await;
    }

    info!("Waiting to get IP address...");
    loop {
        if let Some(config) = stack.config_v4() {
            info!("Got IP: {}", config.address);
            break;
        }
        Timer::after(Duration::from_millis(500)).await;
    }

    LED_MODE.store(LED_MODE_SLOW_BLINK, Ordering::Relaxed);

    let mut wol_packet = [0; WOL_LEN];
    wol_packet
        .first_chunk_mut::<6>()
        .unwrap()
        .copy_from_slice(&WOL_PREFIX);
    for chunk in wol_packet.as_chunks_mut::<6>().0.iter_mut().skip(1) {
        chunk.copy_from_slice(&TARGET_MAC);
    }

    // Send several WoL packets and then go into deep sleep mode.
    // TODO Wake from deep sleep on gpio interrupt

    let mut tx_buf = [0; 1024];
    let mut rx_buf = [0; 1024];
    let mut rx_meta = [PacketMetadata::EMPTY; 5];
    let mut tx_meta = [PacketMetadata::EMPTY; 5];
    for idx in 0..10 {
        info!("Sending WoL packet {idx}...");
        Timer::after(Duration::from_secs(1)).await;

        let mut sock = UdpSocket::new(
            *stack,
            &mut rx_meta,
            &mut rx_buf,
            &mut tx_meta,
            &mut tx_buf,
        );
        sock.bind((Ipv4Addr::UNSPECIFIED, LOCAL_PORT))
            .expect("Failed to bind socket");

        if let Err(err) = sock
            .send_to(&wol_packet, (Ipv4Addr::BROADCAST, WOL_PORT))
            .await
        {
            error!("Error: {err:?}");
        }
        sock.flush().await;
    }

    info!("WoL done! Entering sleep mode");
    LED_MODE.store(LED_MODE_OFF, Ordering::Relaxed);
    Timer::after(Duration::from_secs(1)).await;
    rtc.sleep_deep(&[]);
}

#[embassy_executor::task]
pub async fn led_task(mut led: Output<'static>) {
    log::info!("Start led_task");

    loop {
        let mode = LED_MODE.load(Ordering::Relaxed);
        let mut sleep_time_ms = 200;
        #[expect(clippy::wildcard_in_or_patterns)]
        match mode {
            LED_MODE_ON => {
                led.set_high();
            }
            LED_MODE_FAST_BLINK => {
                led.toggle();
                sleep_time_ms = 100;
            }
            LED_MODE_SLOW_BLINK => {
                led.toggle();
                sleep_time_ms = 300;
            }
            LED_MODE_OFF | _ => {
                led.set_low();
            }
        }

        Timer::after(Duration::from_millis(sleep_time_ms)).await;
    }
}
