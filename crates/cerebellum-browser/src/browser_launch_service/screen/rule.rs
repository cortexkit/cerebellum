//! Whose display server a browser may be started on.
//!
//! The parts of a `Rule` are private to this module, and outside of tests only
//! `Rule::real` makes one. So a real start can't use another rule than the one
//! that the test below checks.

use std::future::Future;
use std::pin::Pin;

use cerebellum_linux::bridge::{read_effective_uid, PeerCredentials};
use cerebellum_linux::session::{accounts_of_display, display_owner, DisplayOwner};
use tokio::time::{timeout_at, Instant};

/// Sees who runs a display server, before anything is sent to it. `None` refuses
/// the server.
type Admit<'a> = dyn Fn(&PeerCredentials) -> Option<DisplayOwner> + Sync + 'a;

/// The accounts whose sessions have a display, or `None` without an answer.
pub(super) type Accounts = Option<Vec<u32>>;

/// Asks for the accounts of the display with this number.
type AskAccounts<'a> = dyn Fn(u16) -> Pin<Box<dyn Future<Output = Accounts>>> + Sync + 'a;

pub(super) struct Rule<'a> {
    admit: Box<Admit<'a>>,
    accounts: Box<AskAccounts<'a>>,
}

impl<'a> Rule<'a> {
    /// The rule of every real start: a server of this account or of root, and
    /// logind says whose display a root server shows.
    pub(super) fn real() -> Self {
        Self {
            admit: Box::new(display_owner),
            accounts: Box::new(|number| Box::pin(accounts_of_display(number))),
        }
    }

    /// A rule for tests, which can't run a server as root or another account.
    #[cfg(test)]
    pub(super) fn pretend<F: Future<Output = Accounts> + 'static>(
        admit: impl Fn(&PeerCredentials) -> Option<DisplayOwner> + Sync + 'a,
        accounts: impl Fn(u16) -> F + Sync + 'a,
    ) -> Self {
        Self {
            admit: Box::new(admit),
            accounts: Box::new(move |number| Box::pin(accounts(number))),
        }
    }

    pub(super) fn admit(&self) -> &Admit<'a> {
        &*self.admit
    }

    /// Whether a browser may use the X11 display with this number, which has let
    /// this account in. Without an answer by `deadline`, it may.
    ///
    /// A root server is refused only if its display is known to belong to another
    /// account and not to this one. It can let this account in all the same, for
    /// example after `xhost +`, and then the other person would see the browser.
    ///
    /// No answer, or no session that has the display, isn't a reason to refuse. A
    /// computer may run without logind, and somebody who starts X with `startx`
    /// has a session without a display name. They would get no browser at all.
    pub(super) async fn allows_display(
        &self,
        number: u16,
        owner: DisplayOwner,
        deadline: Instant,
    ) -> bool {
        match owner {
            DisplayOwner::ThisAccount => true,
            DisplayOwner::Root => {
                let accounts = timeout_at(deadline, (self.accounts)(number)).await;
                let accounts = accounts.ok().flatten().unwrap_or_default();
                accounts.is_empty() || accounts.contains(&read_effective_uid())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_real_start_admits_only_servers_of_this_account_and_of_root() {
        let rule = Rule::real();
        let admit = |uid| {
            rule.admit()(&PeerCredentials {
                pid: 1,
                uid,
                gid: 0,
            })
        };
        let own = read_effective_uid();
        assert_eq!(admit(own), Some(DisplayOwner::ThisAccount));
        assert_eq!(admit(own + 1), None);
        if own != 0 {
            assert_eq!(admit(0), Some(DisplayOwner::Root));
        }
    }
}
