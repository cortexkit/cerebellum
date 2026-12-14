//! Ability namespaces and the checks every ability guide must pass.
//!
//! Codemode exposes an ability as `tools.<namespace>.<operation>`, so a
//! namespace must be a plain JavaScript identifier that can't shadow an object
//! property programs rely on. A guide is the only documentation a model gets
//! for an ability, so it must at least name the namespace and every operation.

/// The longest namespace in bytes.
pub const MAX_NAMESPACE_BYTES: usize = 32;

/// Names a JavaScript object treats specially. A namespace with one of these
/// names would break property lookups or promise resolution in codemode.
pub const RESERVED_NAMESPACES: [&str; 3] = ["constructor", "prototype", "then"];

/// Whether `value` is 1-32 bytes of `[a-z][a-z0-9_]*` and not a reserved name.
pub fn valid_namespace(value: &str) -> bool {
    let mut bytes = value.bytes();
    value.len() <= MAX_NAMESPACE_BYTES
        && bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        && !RESERVED_NAMESPACES.contains(&value)
}

/// Why a guide was refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GuideProblem {
    /// The guide is not valid UTF-8.
    NotUtf8,
    /// The guide has no text other than whitespace.
    Empty,
    /// The guide never mentions the ability's namespace.
    NamespaceMissing(String),
    /// The guide never mentions this operation name.
    OperationMissing(String),
}

impl GuideProblem {
    /// A stable rule name for diagnostics.
    pub const fn rule(&self) -> &'static str {
        match self {
            Self::NotUtf8 => "guide_utf8",
            Self::Empty => "guide_empty",
            Self::NamespaceMissing(_) => "guide_namespace_missing",
            Self::OperationMissing(_) => "guide_operation_missing",
        }
    }

    /// The namespace or operation name the guide leaves out, if that is the problem.
    pub fn missing(&self) -> Option<&str> {
        match self {
            Self::NamespaceMissing(name) | Self::OperationMissing(name) => Some(name),
            Self::NotUtf8 | Self::Empty => None,
        }
    }
}

/// Check a guide's text: it must be non-empty UTF-8 and contain the namespace,
/// when the ability declares one, and every operation name as plain substrings.
/// The caller enforces the size limit, which depends on where the guide is stored.
pub fn check_guide<'a>(
    guide: &[u8],
    namespace: Option<&str>,
    operations: impl IntoIterator<Item = &'a str>,
) -> Result<(), GuideProblem> {
    let text = std::str::from_utf8(guide).map_err(|_| GuideProblem::NotUtf8)?;
    if text.trim().is_empty() {
        return Err(GuideProblem::Empty);
    }
    if let Some(namespace) = namespace.filter(|namespace| !text.contains(namespace)) {
        return Err(GuideProblem::NamespaceMissing(namespace.to_owned()));
    }
    match operations
        .into_iter()
        .find(|operation| !text.contains(operation))
    {
        Some(operation) => Err(GuideProblem::OperationMissing(operation.to_owned())),
        None => Ok(()),
    }
}

/// The name codemode gives an operation inside its namespace: each `.` becomes `_`.
pub fn codemode_operation_name(operation: &str) -> String {
    operation.replace('.', "_")
}

#[cfg(test)]
#[path = "guide/tests.rs"]
mod tests;
