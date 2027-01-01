use std::fmt::Display;

use super::{Fonso, SiteAccess};

pub(super) fn who(fonso: &Option<Fonso>) -> &str {
    fonso.as_ref().map_or("this Fonso", |fonso| &fonso.name)
}

pub(super) fn website_question(
    fonso: &Option<Fonso>,
    access: SiteAccess,
    sites: &impl Display,
) -> String {
    let action = match access {
        SiteAccess::Browse => "browse",
        SiteAccess::Edit => "type on",
        SiteAccess::Full => "do everything on",
    };
    format!("Let {} {action} {sites}?", who(fonso))
}

pub(super) fn site_count(count: u64) -> String {
    if count == 1 {
        "this site".into()
    } else {
        format!("these {count} sites")
    }
}
