use super::*;

#[test]
fn three_consecutive_samples_above_85_percent_and_reset_on_missing_data() {
    let mut monitor = Monitor::default();
    for (free, total, pressure) in [
        (0, 0, 0),
        (14, 100, 1),
        (28, 200, 2),
        (43, 300, 0),
        (51, 400, 1),
        (52, 500, 2),
        (62, 600, 3),
        (62, 700, 3),
    ] {
        monitor.observe(Some((free, total)));
        assert_eq!(monitor.pressure, pressure);
    }
    monitor.observe(None);
    monitor.observe(Some((62, 1000)));
    assert_eq!(monitor.pressure, 0);
}
