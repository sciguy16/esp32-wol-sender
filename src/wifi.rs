use embassy_time::{Duration, Timer};
use esp_println::println;
use esp_radio::wifi::{WifiController, WifiDevice, WifiEvent, WifiStaState};

#[embassy_executor::task]
pub async fn connection(mut controller: WifiController<'static>) {
    println!("start connection task");
    println!("Device capabilities: {:?}", controller.capabilities());
    loop {
        if esp_radio::wifi::sta_state() == WifiStaState::Connected {
            // wait until we're no longer connected
            controller.wait_for_event(WifiEvent::StaDisconnected).await;
            Timer::after(Duration::from_millis(5000)).await
        }
        if !matches!(controller.is_started(), Ok(true)) {
            let client_config = esp_radio::wifi::ModeConfig::Client(
                esp_radio::wifi::ClientConfig::default()
                    .with_ssid(crate::WIFI_SSID.into())
                    .with_password(crate::WIFI_PSK.into()),
            );
            controller.set_config(&client_config).unwrap();
            println!("Starting wifi");
            controller.start_async().await.unwrap();
            println!("Wifi started!");
        }
        println!("About to connect...");

        match controller.connect_async().await {
            Ok(_) => println!("Wifi connected!"),
            Err(e) => {
                println!("Failed to connect to wifi: {e:?}");
                Timer::after(Duration::from_millis(5000)).await
            }
        }
    }
}

#[embassy_executor::task]
pub async fn net_task(
    runner: &'static mut embassy_net::Runner<'static, WifiDevice<'static>>,
) {
    log::info!("Start net_task");
    runner.run().await
}
