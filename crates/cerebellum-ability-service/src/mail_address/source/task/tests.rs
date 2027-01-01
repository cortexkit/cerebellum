use super::*;

#[test]
fn elapsed_time_controls_the_pause_with_both_limits() {
    assert_eq!(pause(Duration::from_secs(2)), Duration::from_secs(60));
    assert_eq!(pause(Duration::from_secs(10)), Duration::from_secs(200));
    assert_eq!(pause(Duration::from_secs(55)), Duration::from_secs(600));
}
