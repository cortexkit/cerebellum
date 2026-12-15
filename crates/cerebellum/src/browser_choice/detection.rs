//! Read-only projection of Automatic resolution, without launch service state.

use super::{
    resolution::{ResolutionBudget, ResolutionFailure, ResolutionWorkers},
    BrowserProduct,
};
use crate::BrowserConfig;
use std::time::{Duration, Instant};
use tokio::{sync::oneshot, time};

const MAX_DETECTION_BUDGET: Duration = Duration::from_secs(10);

#[cfg_attr(not(test), expect(dead_code, reason = "settings cutover"))]
pub(crate) enum DetectionChoice {
    Disabled,
    Automatic { product: BrowserProduct },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DetectedName(&'static str);

impl DetectedName {
    #[cfg_attr(not(test), expect(dead_code, reason = "settings cutover"))]
    pub(crate) fn as_str(&self) -> &'static str {
        self.0
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Detection {
    Detected { name: DetectedName },
    NotInstalled,
    Unverified,
    Off,
    Unsupported,
}

#[cfg(test)]
pub(crate) struct DetectionHooks {
    pub(crate) supported: bool,
    pub(crate) workers: &'static ResolutionWorkers,
}

#[cfg(target_os = "linux")]
#[cfg_attr(not(test), expect(dead_code, reason = "settings cutover"))]
pub(crate) async fn detect_linux(choice: DetectionChoice, config: &BrowserConfig) -> Detection {
    detect(
        choice,
        config,
        |product, budget| {
            let reader = cerebellum_linux::identity::IdentityReader::new()
                .map_err(|_| ResolutionFailure::Unverified)?;
            super::linux::resolve(&reader, product, budget)
        },
        #[cfg(test)]
        None,
    )
    .await
}

#[cfg(target_os = "macos")]
#[cfg_attr(not(test), expect(dead_code, reason = "settings cutover"))]
pub(crate) async fn detect_macos(choice: DetectionChoice, config: &BrowserConfig) -> Detection {
    detect(
        choice,
        config,
        super::macos::resolve,
        #[cfg(test)]
        None,
    )
    .await
}

#[cfg(windows)]
#[cfg_attr(not(test), expect(dead_code, reason = "settings cutover"))]
pub(crate) async fn detect_windows(choice: DetectionChoice, config: &BrowserConfig) -> Detection {
    #[cfg(windows_agent_browser_reviewed)]
    {
        detect(
            choice,
            config,
            |product, _| {
                let roots = crate::windows_launch::discovery::DiscoveryRoots::from_known_folders();
                super::windows::resolve(&roots, product)
            },
            #[cfg(test)]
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
    expect(dead_code, reason = "settings cutover")
)]
pub(crate) async fn detect<T: Send + 'static>(
    choice: DetectionChoice,
    config: &BrowserConfig,
    resolve: impl FnOnce(BrowserProduct, ResolutionBudget) -> Result<T, ResolutionFailure>
        + Send
        + 'static,
    #[cfg(test)] hooks: Option<DetectionHooks>,
) -> Detection {
    let DetectionChoice::Automatic { product } = choice else {
        return Detection::Off;
    };

    let supported = crate::browser_build_admits();
    let workers = ResolutionWorkers::shared();
    #[cfg(test)]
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
    let (send, receive) = oneshot::channel();
    let started = workers.start(product.clone(), budget, resolve, move |outcome| {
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
