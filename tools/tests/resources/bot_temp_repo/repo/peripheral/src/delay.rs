//! Delay helper.

pub async fn wait_ready() {
    embassy_time::Timer::after_millis(1).await;
}
