# MCU Decoupling

## 1. Timing
<!-- bot-review: id=MCU_DECOUPLING.TIMING_DELAY -->
* Do NOT use `cortex_m::asm::delay`; use `embassy_time::Timer`.
