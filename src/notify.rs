//! On-battery alert: state-change check and platform notification.

use crate::model::Summary;

/// True only when the UPS just entered the on-battery state and alerts are on.
/// Repeated on-battery readings do not fire again.
pub fn should_notify_on_battery(
    previous: Option<Summary>,
    current: Summary,
    enabled: bool,
) -> bool {
    enabled && current == Summary::OnBattery && previous != Some(Summary::OnBattery)
}

/// Show the Windows notification, or play the system sound when toasts are
/// off. Other platforms do nothing.
pub fn on_battery() {
    #[cfg(windows)]
    crate::gui::notify_on_battery();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DeviceInfo, Field, Reading};
    use std::time::SystemTime;

    fn reading(ac: bool) -> Reading {
        Reading {
            device: DeviceInfo::unknown("test"),
            read_at: SystemTime::now(),
            ac_present: Field::available(ac, "test"),
            on_battery: Field::available(!ac, "test"),
            charge_percent: Field::available(90, "test"),
            runtime_seconds: Field::available(1200, "test"),
            input_voltage: Field::available(if ac { 123 } else { 0 }, "test"),
            output_voltage: Field::available(123, "test"),
            load_percent: Field::available(30, "test"),
        }
    }

    /// Simulate a sequence of readings with AC present or absent and return
    /// whether the alert fires on each poll.
    fn simulate(enabled: bool, ac_states: &[bool]) -> Vec<bool> {
        let mut previous = None;
        let mut fired = Vec::new();
        for &ac in ac_states {
            let current = reading(ac).summary();
            fired.push(should_notify_on_battery(previous, current, enabled));
            previous = Some(current);
        }
        fired
    }

    #[test]
    fn notifies_once_when_ups_switches_to_battery() {
        // Online, online, on battery, still on battery, online, on battery.
        let fired = simulate(true, &[true, true, false, false, false, true, true, false]);
        assert_eq!(
            fired,
            vec![false, false, true, false, false, false, false, true]
        );
    }

    #[test]
    fn no_notification_when_setting_is_off() {
        let fired = simulate(false, &[true, false, false, true, false]);
        assert_eq!(fired, vec![false, false, false, false, false]);
    }

    #[test]
    fn starting_on_battery_notifies_once() {
        let fired = simulate(true, &[false, false, false]);
        assert_eq!(fired, vec![true, false, false]);
    }
}
