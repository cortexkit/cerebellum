//! A one-shot signed session that only speaks the permission handshake.

use super::*;
use cerebellum_ability::Token;

#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    Prompting,
    Settled(PermissionStatus),
    Failed(Failure),
}

#[cfg(all(target_os = "macos", not(test)))]
pub async fn ask(
    token: Token,
    deadline: Instant,
    stopped_before_proceed: &(dyn Fn() -> bool + Sync),
    tearing_down: &(dyn Fn() -> bool + Sync),
    report: impl FnOnce(Start) + Send,
) {
    use crate::ability::{ability_launcher_kind, AbilityLauncherKind};

    // Permission fixtures call Reader::ask with a scripted launcher. The
    // default path can start a signed helper and ask the person for access.
    let path = (!cfg!(ability_fixtures)
        && ability_launcher_kind() == AbilityLauncherKind::Verified)
        .then(|| macos::installed_directory(UnitKind::Pim))
        .flatten()
        .map(|dir| dir.join(helper_identifier(UnitKind::Pim)));
    let Some(path) = path else {
        report(Start::Failed(Failure::Unverified));
        return;
    };
    let reader = Reader {
        launcher: &macos::AbilityHelperLauncher::default(),
        path: &path,
        commit: env!("CEREBELLUM_BUILD_REV"),
    };
    reader
        .ask(
            token,
            deadline,
            stopped_before_proceed,
            tearing_down,
            report,
        )
        .await;
}

pub struct Reader<'a> {
    launcher: &'a dyn Launcher,
    path: &'a Path,
    commit: &'a str,
}

impl Reader<'_> {
    #[cfg(any(test, ability_fixtures))]
    pub fn fixture(launcher: &dyn Launcher) -> Reader<'_> {
        Reader {
            launcher,
            path: Path::new("/fixture/pim"),
            commit: "fixture",
        }
    }

    pub async fn ask(
        &self,
        token: Token,
        deadline: Instant,
        stopped_before_proceed: &(dyn Fn() -> bool + Sync),
        tearing_down: &(dyn Fn() -> bool + Sync),
        report: impl FnOnce(Start) + Send,
    ) {
        let mut session = Session {
            process: None,
            last_reply: None,
        };
        let start = self
            .start(&mut session, token, deadline, stopped_before_proceed)
            .await
            .unwrap_or_else(Start::Failed);
        if start == Start::Prompting {
            // Once Proceed was sent, the route may reply and close. Only the
            // reader's deadline or module teardown cuts the question short.
            let deadline = prompt_deadline();
            report(start);
            let _ = receive(&mut session, deadline, tearing_down, true).await;
            reap(session).await;
        } else {
            reap(session).await;
            report(start);
        }
    }

    async fn start(
        &self,
        session: &mut Session,
        token: Token,
        deadline: Instant,
        stopped: &(dyn Fn() -> bool + Sync),
    ) -> Result<Start, Failure> {
        launch_verified(
            session,
            UnitKind::Pim,
            self.commit,
            self.launcher,
            self.path,
            deadline,
            stopped,
        )
        .await?;
        send(session, &Request::Setup { token }, deadline, stopped).await?;
        match receive(session, deadline, stopped, true).await? {
            Reply::Prompting => {
                send(session, &Request::Proceed, deadline, stopped).await?;
                Ok(Start::Prompting)
            }
            Reply::Setup { status } => Ok(Start::Settled(status)),
            Reply::Error {
                code: ErrorCode::HelperUnverified,
            } => Err(Failure::Unverified),
            _ => Err(Failure::Failed),
        }
    }
}

async fn reap(mut session: Session) {
    if let Some(mut process) = session.process.take() {
        // The helper would otherwise stay alive for its idle interval, even
        // after answering this session's only request.
        let _ = process.kill();
        process.close_channel();
        let _ = process.reap().await;
    }
}
