# 🟢 `[WORM-PINK-LARVA-127]` Motor ticks/starves at low speed (speed 1..2) and pole-slip stalls on speed transitions (speed >= 20, 0->100, 100->1, reversals)

- **UUID**: `79f0eb96-292e-4794-8e9d-28daf4f00c05`
- **ID**: `WORM-PINK-LARVA-127`
- **Status**: `CLOSED`
- **Severity**: `HIGH`
- **Category**: `CONTROLLER`
- **Component**: `cat_detector`
- **Resolved**: `2026-12-08 02:29:35 UTC`
- **Accepted**: `2026-12-08 02:29:38 UTC`

#### Description

Live bench characterization with HallSensor (GP26) and INA219 reveals multi-regime commutation & current-loop defects preventing smooth arbitrary-speed transitions: (1) Starting at 'motor speed 1' initializes Tmc6300Pio duty_cycle=1% (~0-4 mA in fast-decay DCM), tripping false DryRun (<15 mA) after 240 ms because startup_blanking_ticks=50 at 333 us is only 16.65 ms, and taking ~10 s to reach 450 mA breakaway torque at 1 Hz (+5%/s); (2) 66.7 ms (15 Hz) commutation intervals at speed 1..2 fall inside stepper-detent cogging resonance, snapping 10 deg and pausing stationary each step; (3) Stepping commutation_interval_ticks by +/-1 (333 us) per commutation step causes angular acceleration d(RPM)/dt ~ omega^3 to explode cubically above ~300 RPM (up to 833,000 RPM/s at 3->2 ticks) and quantizes speeds 50..100 into 417-834 RPM cliffs, causing live Hall RPM to drop from 400 RPM to 0 RPM (stalled) on speed >= 20 or 0->100; (4) Direct sign flips (+50 -> -50) reverse stator phase rotation instantaneously without decelerating through zero.

#### Attached Commits

- `7dd97f30`
- `5461e3f6`

#### Review Tasks & Functional Checklist

- [ ] Verify cold start at low speed (speed 1) enters CCM breakaway and smooth space-vector microstepping | `python tools/host.py cli 'motor speed 1' && python tools/host.py cli 'motor rpm' && python tools/host.py cli 'motor stop'` <!-- id:6971ba17 -->
- [ ] Verify smooth constant-angular-acceleration ramp across speed transitions (1 -> 50 -> 100 -> 1) | `python tools/host.py cli 'motor speed 1' && python tools/host.py cli 'motor speed 100' && python tools/host.py cli 'motor speed 1' && python tools/host.py cli 'motor stop'` <!-- id:f7ec21a8 -->
- [ ] Verify phase-continuous 4-quadrant direction reversal (+50 -> -50) | `python tools/host.py cli 'motor speed 50' && python tools/host.py cli 'motor speed -- -50' && python tools/host.py cli 'motor stop'` <!-- id:1e449e0d -->

#### Resolution Notes

Replaced coarse period-space stepping and 1% DCM starvation with physical MotorConfig microsecond constant-angular-acceleration profiling, 1.25 kHz inter-step space-vector phase blending (< 347 RPM), phase-continuous commutation mirroring (5 - step) across sign flips, multi-revolution Hall ring-buffer RPM timing, resonant breakaway chirp + coupled wet-impeller closed-loop current regulation, and Hall desync auto-recovery.
