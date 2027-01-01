#[cfg(any(test, ability_fixtures))]
pub type TestResolver =
    Box<dyn Fn(&str) -> Option<cerebellum_ability::package::Package> + Send + Sync>;

#[derive(Default)]
pub(crate) struct Fixtures {
    #[cfg(any(test, ability_fixtures))]
    pub(crate) resolve: Option<TestResolver>,
    #[cfg(any(test, ability_fixtures))]
    pub(crate) before_grant_commit: Option<crate::RouteTestHandler>,
    pub(crate) invoke_app_command: Option<crate::ability_use::host_command::TestAdapter>,
    #[cfg(any(test, ability_fixtures))]
    pub(crate) fail_app_command_spawn: bool,
    #[cfg(any(test, ability_fixtures))]
    pub(crate) serve_changes: bool,
    #[cfg(all(
        any(test, ability_fixtures),
        notes_reviewed,
        organizer_changes_reviewed
    ))]
    pub(crate) notes_turns: Option<std::sync::Arc<crate::notes_port::turns::NotesTurns>>,
    #[cfg(any(test, ability_fixtures))]
    pub(crate) finish_change: Option<crate::ability_use::organizer::TestFinish>,
    #[cfg(any(test, ability_fixtures))]
    pub(crate) before_change_commit: Option<crate::RouteTestHandler>,
    #[cfg(any(test, ability_fixtures))]
    pub(crate) after_change_commit: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    #[cfg(any(test, ability_fixtures))]
    pub(crate) computer: Option<(&'static str, &'static str)>,
    /// Runs once an `ability_use` call's journal entry is written, before the
    /// call goes on to its reply.
    #[cfg(any(test, ability_fixtures))]
    pub(crate) audit_written: Option<Box<dyn Fn() + Send + Sync>>,
}
