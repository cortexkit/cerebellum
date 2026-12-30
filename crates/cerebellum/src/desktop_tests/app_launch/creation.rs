use cerebellum_computer::app_state::LaunchLatch;
use cerebellum_desktop::for_tests::app_launch::creation::*;
use cerebellum_permissions::cancel_handle::CancelHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod tests;
