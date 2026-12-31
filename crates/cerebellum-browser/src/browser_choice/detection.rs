//! Read-only projection of Automatic resolution, without launch service state.

use super::{
    resolution::{ResolutionBudget, ResolutionFailure, ResolutionWorkers},
    BrowserProduct,
};
use crate::browser_config::BrowserConfig;
use std::time::{Duration, Instant};
use tokio::{sync::oneshot, time};

const MAX_DETECTION_BUDGET: Duration =
    Duration::from_millis(crate::browser::budgets::BROWSER_DETECT_MS);

#[doc(hidden)]
pub enum DetectionChoice {
    Disabled,
    Automatic { product: BrowserProduct },
}

#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct DetectedName(&'static str);

impl DetectedName {
    #[doc(hidden)]
    pub fn as_str(&self) -> &'static str {
        self.0
    }
}

#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum Detection {
    Detected { name: DetectedName },
    NotInstalled,
    Unverified,
    Off,
    Unsupported,
}

#[cfg(any(test, browser_fixtures))]
#[derive(Clone, Copy)]
pub struct DetectionHooks {
    pub supported: bool,
    pub workers: &'static ResolutionWorkers,
}

#[cfg(target_os = "linux")]
#[doc(hidden)]
pub async fn detect_linux(choice: DetectionChoice, config: &BrowserConfig) -> Detection {
    detect(
        choice,
        config,
        |product, budget| {
            let reader = cerebellum_linux::identity::IdentityReader::new()
                .map_err(|_| ResolutionFailure::Unverified)?;
            super::linux::resolve(&reader, product, budget)
        },
        #[cfg(any(test, browser_fixtures))]
        None,
    )
    .await
}

#[cfg(target_os = "macos")]
#[doc(hidden)]
pub async fn detect_macos(choice: DetectionChoice, config: &BrowserConfig) -> Detection {
    detect(
        choice,
        config,
        super::macos::resolve,
        #[cfg(any(test, browser_fixtures))]
        None,
    )
    .await
}

#[cfg(windows)]
#[doc(hidden)]
pub async fn detect_windows(choice: DetectionChoice, config: &BrowserConfig) -> Detection {
    #[cfg(windows_agent_browser_reviewed)]
    {
        detect(
            choice,
            config,
            |product, _| {
                let roots = crate::windows_launch::discovery::DiscoveryRoots::from_known_folders();
                super::windows::resolve(&roots, product)
            },
            #[cfg(any(test, browser_fixtures))]
            None,
        )
        .await
    }
    #[cfg(not(windows_agent_browser_reviewed))]
    {
        let _ = config;
        match choice {
            DetectionChoice::Disabled => Detection::Off,
            DetectionChoice::Automatic { .. } => Detection::Unsupported,
        }
    }
}

#[cfg_attr(
    not(any(
        test,
        target_os = "linux",
        target_os = "macos",
        all(windows, windows_agent_browser_reviewed)
    )),
    expect(dead_code, reason = "this build has no native Chrome resolver")
)]
pub async fn detect<T: Send + 'static>(
    choice: DetectionChoice,
    config: &BrowserConfig,
    resolve: impl FnOnce(BrowserProduct, ResolutionBudget) -> Result<T, ResolutionFailure>
        + Send
        + 'static,
    #[cfg(any(test, browser_fixtures))] hooks: Option<DetectionHooks>,
) -> Detection {
    let DetectionChoice::Automatic { product } = choice else {
        return Detection::Off;
    };

    let supported = crate::browser_config::browser_build_admits();
    let workers = ResolutionWorkers::shared();
    #[cfg(any(test, browser_fixtures))]
    let (supported, workers) = hooks.map_or((supported, workers), |hooks| {
        (hooks.supported, hooks.workers)
    });
    if !supported {
        return Detection::Unsupported;
    }

    let budget = detection_budget(Instant::now(), config.launch_handshake_deadline_ms);
    let timeout_at = time::Instant::now()
        + budget
            .remaining_at(Instant::now(), Duration::MAX)
            .unwrap_or_default();
    let place = tokio::select! {
        biased;
        _ = time::sleep_until(timeout_at) => return Detection::Unverified,
        place = workers.place() => place,
    };
    let (send, receive) = oneshot::channel();
    let started = place.start(product.clone(), budget, resolve, move |outcome| {
        let detection = match outcome {
            Ok(evidence) => {
                // Discard the held executable and any private identity facts
                // on the worker; only the product name crosses back.
                drop(evidence);
                Detection::Detected {
                    name: product_name(product),
                }
            }
            Err(ResolutionFailure::NotInstalled) => Detection::NotInstalled,
            Err(ResolutionFailure::Unverified | ResolutionFailure::Expired) => {
                Detection::Unverified
            }
        };
        let _ = send.send(detection);
    });
    if started.is_err() {
        return Detection::Unverified;
    }

    tokio::select! {
        biased;
        _ = time::sleep_until(timeout_at) => Detection::Unverified,
        outcome = receive => {
            if budget.remaining_at(Instant::now(), Duration::MAX).is_none() {
                Detection::Unverified
            } else {
                outcome.unwrap_or(Detection::Unverified)
            }
        }
    }
}

#[cfg(test)]
mod tests;

fn detection_budget(now: Instant, launch_deadline_ms: u64) -> ResolutionBudget {
    let limit = MAX_DETECTION_BUDGET.min(Duration::from_millis(launch_deadline_ms));
    ResolutionBudget::until(now + limit)
}

fn product_name(product: BrowserProduct) -> DetectedName {
    DetectedName(match product {
        BrowserProduct::ChromeStable => "Google Chrome",
        #[cfg(target_os = "linux")]
        BrowserProduct::DebianChromium => "Chromium",
    })
}
