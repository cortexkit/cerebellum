use std::path::Path;

pub const NOTE: &str = "restored.json";

/// A pending restore note prevents stores from opening against partially moved data.
/// If the note cannot be checked, treat the restore as pending.
pub fn waits(data: &Path) -> bool {
    data.join(NOTE).try_exists().unwrap_or(true)
}
