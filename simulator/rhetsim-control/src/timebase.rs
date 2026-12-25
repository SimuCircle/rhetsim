//! Exact guest-timebase conversions for CLI schedules.

/// Milliseconds to guest ticks via `u128`, flooring to whole ticks.
pub fn millis_to_ticks(millis: u64, timebase_hz: u64) -> u64 {
    let ticks = u128::from(millis) * u128::from(timebase_hz) / 1000;
    ticks.min(u128::from(u64::MAX)) as u64
}
