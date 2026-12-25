use cerebellum_ability::app_command::address_eq;
use serde::Serialize;
use serde_json::json;
use tokio::time::Instant;

use crate::{
    email_rules::{LiveAccount, ReviewedAccount},
    Planes,
};

use super::Failure;

#[derive(Serialize)]
#[cfg_attr(test, derive(Clone))]
pub(super) struct MailAccount {
    pub(super) mail_account_id: String,
    pub(super) enabled: bool,
    pub(super) addresses: Vec<String>,
}

pub(super) fn check_reviewed(
    reviewed: &[ReviewedAccount],
    accounts: &[MailAccount],
) -> Result<(), Failure> {
    let live: Vec<_> = accounts
        .iter()
        .map(|account| LiveAccount {
            id: &account.mail_account_id,
            enabled: account.enabled,
            addresses: &account.addresses,
        })
        .collect();
    let changed: Vec<_> = reviewed
        .iter()
        .filter_map(|entry| {
            let addresses = entry.changed_addresses(&live);
            (!addresses.is_empty())
                .then(|| json!({"mail_account_id": entry.mail_account_id, "addresses": addresses}))
        })
        .collect();
    if changed.is_empty() {
        Ok(())
    } else {
        Err(Failure::Reply(
            json!({"outcome": "email_scope_changed", "detail": {"accounts": changed}}),
        ))
    }
}

/// Whether the request names every address that an email can be sent from here, as the
/// page listed them at this moment.
///
/// A switched-off account doesn't count: no request can name one, so a person who has one
/// could otherwise never say something about all of their accounts. If it's switched on
/// later, a "Don't allow" that counts for every account counts for it as well. That is
/// what the person said.
pub(super) fn names_every_sender(reviewed: &[ReviewedAccount], accounts: &[MailAccount]) -> bool {
    let named = |account: &MailAccount, address: &String| {
        reviewed.iter().any(|entry| {
            entry.mail_account_id == account.mail_account_id
                && entry
                    .addresses
                    .iter()
                    .any(|named| address_eq(named, address))
        })
    };
    accounts
        .iter()
        .filter(|account| account.enabled)
        .all(|account| {
            account
                .addresses
                .iter()
                .all(|address| named(account, address))
        })
}

// Reading the accounts can make macOS ask the person whether this program may
// control Mail. Only the person's own settings pages get here, never a Fonso, an
// automation or another program (`ability_access::admits_settings_write`). They can
// be on a paired phone or another computer, though, and then the question is on this
// computer, where maybe nobody sits. So the caller says whether macOS may ask.
//
// Holding the verified process generation across confirmation prevents a
// restarted Mail process from being chosen for the second account reading.
pub(super) struct Reader {
    /// If not, macOS refuses the reading instead of asking.
    #[cfg_attr(
        not(any(test, target_os = "macos")),
        allow(dead_code, reason = "only macOS asks")
    )]
    may_ask: bool,
    #[cfg(target_os = "macos")]
    process: Option<cerebellum_macos::apple_mail::MailProcess>,
}

#[cfg(test)]
pub(super) type TestRead = std::sync::Arc<
    dyn Fn(
            bool,
        ) -> crate::login_capture::vault::BoxFuture<
            'static,
            Result<Vec<MailAccount>, &'static str>,
        > + Send
        + Sync,
>;

impl Reader {
    pub(super) fn which_may_ask(may_ask: bool) -> Self {
        Self {
            may_ask,
            #[cfg(target_os = "macos")]
            process: None,
        }
    }

    pub(super) async fn read(
        &mut self,
        _planes: &Planes,
        deadline: Instant,
    ) -> Result<Vec<MailAccount>, &'static str> {
        #[cfg(test)]
        if let Some(read) = &_planes.management.email_fixture.read {
            return read(self.may_ask).await.map(eligible);
        }
        self.production(deadline).await
    }

    #[cfg(not(target_os = "macos"))]
    async fn production(&mut self, _deadline: Instant) -> Result<Vec<MailAccount>, &'static str> {
        Err("route_not_reviewed")
    }

    #[cfg(target_os = "macos")]
    async fn production(&mut self, deadline: Instant) -> Result<Vec<MailAccount>, &'static str> {
        use cerebellum_macos::apple_mail::{EventWindow, MailProcess, ACCOUNTS_TIMEOUT};

        // A unit test that installs no account reading gets the same answer
        // here as on a host without Mail, and never reaches the real one.
        if cfg!(test) {
            return Err("route_not_reviewed");
        }
        let (process, may_ask) = (self.process, self.may_ask);
        let (process, accounts) = tokio::task::spawn_blocking(move || {
            let deadline = deadline.into_std();
            let process = match process {
                Some(process) => process,
                None => MailProcess::running(deadline)?,
            };
            let process = if may_ask {
                process
            } else {
                process.never_asking()
            };
            let accounts = process.accounts(&mut EventWindow::new(deadline, ACCOUNTS_TIMEOUT))?;
            Ok((process, accounts))
        })
        .await
        .map_err(|_| "mail_failed")?
        .map_err(mail_refusal)?;
        self.process = Some(process);
        Ok(eligible(
            accounts
                .into_iter()
                .map(|account| MailAccount {
                    mail_account_id: account.id,
                    enabled: account.enabled,
                    addresses: account.addresses,
                })
                .collect(),
        ))
    }
}

#[cfg(any(test, target_os = "macos"))]
fn eligible(mut accounts: Vec<MailAccount>) -> Vec<MailAccount> {
    for account in &mut accounts {
        account
            .addresses
            .retain(|address| cerebellum_ability::app_command::address_parts(address).is_some());
    }
    accounts
}

#[cfg(target_os = "macos")]
fn mail_refusal(error: cerebellum_macos::apple_mail::MailError) -> &'static str {
    use cerebellum_macos::apple_mail::MailError;
    match error {
        MailError::NotRunning => "mail_not_running",
        MailError::IdentityChanged => "mail_identity_refused",
        MailError::Transport(-1743 | -1744) | MailError::Reply(-1743 | -1744) => {
            "automation_permission_required"
        }
        _ => "mail_failed",
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn permission_needed_and_permission_denied_both_name_automation() {
    use cerebellum_macos::apple_mail::MailError;
    for code in [-1743, -1744] {
        for error in [MailError::Transport(code), MailError::Reply(code)] {
            assert_eq!(mail_refusal(error), "automation_permission_required");
        }
    }
    assert_eq!(mail_refusal(MailError::Reply(-1745)), "mail_failed");
}
