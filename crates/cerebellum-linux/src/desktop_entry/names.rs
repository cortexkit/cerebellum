use super::{is_package_subject, is_subject};

/// A checked desktop entry's name and the ID that selects that entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DesktopName {
    pub name: String,
    pub id: String,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum TargetMatch {
    Name,
    DesktopId,
    ExactDesktopId,
    Subject,
}

/// Names backed by package or executable identity, not properties of a
/// running window or accessibility peer.
pub struct AppNames<'a> {
    pub subject: &'a str,
    pub desktop: &'a [DesktopName],
}

impl AppNames<'_> {
    pub fn matches(&self, target: &str) -> Option<TargetMatch> {
        if self.subject.eq_ignore_ascii_case(target) {
            return Some(TargetMatch::Subject);
        }
        if is_subject(&target.to_ascii_lowercase()) {
            return None;
        }
        self.desktop
            .iter()
            .filter_map(|entry| desktop_match(&entry.id, Some(&entry.name), target))
            .chain(
                (package_name(self.subject).is_some_and(|name| name.eq_ignore_ascii_case(target)))
                    .then_some(TargetMatch::Name),
            )
            .max()
    }
}

pub(super) fn package_name(subject: &str) -> Option<&str> {
    is_package_subject(subject).then(|| subject.split_once(':').expect("package subject").1)
}

pub(super) fn desktop_match(id: &str, name: Option<&str>, target: &str) -> Option<TargetMatch> {
    if id == target {
        // A full ID from a refusal can still disambiguate desktop files
        // whose IDs differ only by case.
        Some(TargetMatch::ExactDesktopId)
    } else if id.eq_ignore_ascii_case(target) {
        Some(TargetMatch::DesktopId)
    } else if id
        .strip_suffix(".desktop")
        .is_some_and(|short| short.eq_ignore_ascii_case(target))
        || name.is_some_and(|name| name.eq_ignore_ascii_case(target))
    {
        Some(TargetMatch::Name)
    } else {
        None
    }
}
