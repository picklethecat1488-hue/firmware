//! Delay helper.

pub async fn wait_ready() {
    cortex_m::asm::delay(1000);
}
