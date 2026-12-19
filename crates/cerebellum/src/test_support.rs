/// A generous real-clock bound for tests to detect a wait that never finishes.
/// This is a hang detector, not a claim about how quickly work should complete;
/// timing claims belong in tests with a simulated or injected clock.
pub(crate) const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

/// The real-clock budget for a call whose own deadline the test is not
/// checking, such as an ability catalog reconcile. Those calls make files and
/// directories durable as they go. On macOS every such sync flushes the whole
/// drive cache, so while other tests in a parallel run write to the same disk
/// one call can take many times as long as it does alone, and a deadline of a
/// few seconds can expire on a correct run. Like the hang guard, this only
/// catches work that never finishes. Tests of what happens when a deadline
/// expires keep their own short deadlines.
pub(crate) const UNTIMED_CALL_BUDGET: std::time::Duration = HANG_GUARD;
