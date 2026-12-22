//! The name a person sees an application called, for consent questions,
//! reply headers and restore notices.
//!
//! The name is chosen by the application, so it never proves who the
//! application is. A whole window-server listing (a ScreenCaptureKit
//! enumeration, tens of milliseconds) is not worth taking just to show it:
//! the application's own running-application record is asked first, and the
//! listing is taken only when that record has no name.
//!
//! One safety check does read names: an application whose bundle identity or
//! executable can't be read is refused when a name it goes by suggests it is
//! one of the person's own confirmation apps. The two sources can disagree,
//! so that check asks for the listed name as well as this one.

/// The display name: `running_name` first, and `listed_name` only when the
/// first answers no name, so the listing runs only as a fallback.
pub(crate) fn display_name(
    running_name: impl FnOnce() -> Option<String>,
    listed_name: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let named = |name: &String| !name.trim().is_empty();
    running_name()
        .filter(named)
        .or_else(|| listed_name().filter(named))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// One read for target resolution and three name reads (the consent
    /// question, the reply header and the restore notice), as one picture
    /// read makes them, with a counting listing.
    fn listings_for_one_read(running: Option<&str>) -> (usize, Vec<Option<String>>) {
        let listings = Cell::new(0);
        let list = || {
            listings.set(listings.get() + 1);
            Some("Listed".to_owned())
        };
        // Target resolution takes its own listing.
        let _ = list();
        let names = (0..3)
            .map(|_| display_name(|| running.map(str::to_owned), list))
            .collect();
        (listings.get(), names)
    }

    #[test]
    fn a_named_application_takes_no_listing_for_its_display_name() {
        let (listings, names) = listings_for_one_read(Some("Picture text test"));
        assert_eq!(listings, 1, "only target resolution lists windows");
        assert!(names
            .iter()
            .all(|name| name.as_deref() == Some("Picture text test")));
    }

    #[test]
    fn an_unnamed_application_falls_back_to_the_listing() {
        for running in [None, Some(""), Some("  ")] {
            let (listings, names) = listings_for_one_read(running);
            assert_eq!(listings, 4, "{running:?}");
            assert!(names.iter().all(|name| name.as_deref() == Some("Listed")));
        }
    }
}
