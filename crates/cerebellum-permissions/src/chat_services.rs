//! Chat apps and sites where a Fonso can write as the person to another Fonso.

use crate::app_names::{self, listed, NameKind, System};
use crate::authorization::OBSERVE;
use crate::browser_standing_grants::domain_covers;
use crate::computer_grants::AppCode;

const DISCORD_PROGRAMS: &[&str] = &[
    "Discord",
    "DiscordPTB",
    "DiscordCanary",
    "DiscordDevelopment",
];

fn matches(kind: NameKind, name: &str) -> bool {
    use NameKind::*;
    let names = match kind {
        Bundle => &[
            "com.tinyspeck.slackmacgap",
            "com.hnc.Discord",
            "com.hnc.DiscordPTB",
            "com.hnc.DiscordCanary",
            "com.hnc.DiscordDevelopment",
            "ru.keepcoder.Telegram",
            "com.tdesktop.Telegram",
            "org.telegram.desktop",
        ][..],
        WindowsPackage => &[
            "91750D7E.Slack",
            "com.tinyspeck.slackdesktop",
            "TelegramMessengerLLP.TelegramDesktop",
        ],
        WindowsProgram => {
            return listed(&["slack", "Telegram"], name) || listed(DISCORD_PROGRAMS, name)
        }
        Dpkg => &[
            "slack-desktop",
            "discord",
            "discord-ptb",
            "discord-canary",
            "telegram-desktop",
        ],
        Rpm => &["slack", "discord", "telegram-desktop"],
        Snap => &[
            "slack",
            "discord",
            "discord-ptb",
            "discord-canary",
            "telegram-desktop",
        ],
        LinuxProgram => {
            return listed(&["slack", "telegram-desktop", "Telegram"], name)
                || listed(DISCORD_PROGRAMS, name)
        }
    };
    listed(names, name)
}

/// Whether an approval identity names the app without reading its program.
pub(crate) fn named_app(identity: &str) -> bool {
    app_names::recognised(System::CURRENT, identity, None, matches)
}

pub(crate) fn of_app(identity: &str, code: &dyn AppCode) -> bool {
    named_app(identity) || app_names::recognised_program(identity, code, matches).unwrap_or(false)
}

pub(crate) fn of_origin(origin: &str) -> bool {
    // A wide website permission also covers plain HTTP and a host with a final
    // dot, which reach the same site.
    let host = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .unwrap_or_default()
        .trim_end_matches('.');
    let origin = &format!("https://{host}");
    [
        "slack.com",
        "slack-gov.com",
        "discord.com",
        "discordapp.com",
        "telegram.org",
    ]
    .iter()
    .any(|domain| domain_covers(domain, origin))
}

/// A broad website grant never authorizes acting on a chat site.
pub(crate) fn all_sites_allow_tier(origin: &str, tier: u8) -> bool {
    tier <= OBSERVE || !of_origin(origin)
}

/// A chat app as this computer's system identifies it, for tests of the rules.
#[cfg(any(test, permission_fixtures))]
pub const FIXTURE: &str = match System::CURRENT {
    System::MacOs => "com.tinyspeck.slackmacgap",
    System::Windows => "win-package:91750D7E.Slack_8she8kybcnzg4!App",
    System::Linux => "dpkg:slack-desktop",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_apps_use_the_platform_identity_not_similar_names() {
        let cases = [
            (System::MacOs, "COM.TINYSPECK.SLACKMACGAP", None, true),
            (System::MacOs, "com.hnc.DiscordDevelopment", None, true),
            (System::MacOs, "com.tdesktop.Telegram", None, true),
            (
                System::MacOs,
                "com.tinyspeck.slackmacgap.helper",
                Some("Slack"),
                false,
            ),
            (
                System::Windows,
                "win-package:91750d7e.SLACK_8she8kybcnzg4!App",
                None,
                true,
            ),
            (
                System::Windows,
                "win-package:TelegramMessengerLLP.TelegramDesktop_test!App",
                None,
                true,
            ),
            (
                System::Windows,
                "win-package:91750D7E.SlackHelper_test!App",
                None,
                false,
            ),
            (
                System::Windows,
                "win-package:Discord_test!App",
                Some("Discord.exe"),
                false,
            ),
            (System::Linux, "dpkg:Slack-Desktop", None, true),
            (System::Linux, "rpm:DISCORD", None, true),
            (System::Linux, "snap:discord-ptb", None, true),
            (System::Linux, "sha256:digest", Some("TELEGRAM"), true),
            (System::Linux, "rpm:slack-desktop", None, false),
            (
                System::Linux,
                "sha256:digest",
                Some("discord-helper"),
                false,
            ),
        ];
        for (system, id, program, expected) in cases {
            assert_eq!(
                app_names::recognised(system, id, program, matches),
                expected,
                "{id} {program:?}"
            );
        }
        let unsigned = |image: &str| format!("win-unsigned:{}/{image}", "ab".repeat(32));
        assert!(app_names::recognised(
            System::Windows,
            &unsigned("DiscordCanary.EXE"),
            None,
            matches
        ));
        assert!(app_names::recognised(
            System::Windows,
            &unsigned("renamed.exe"),
            Some("discord.exe"),
            matches
        ));
        assert!(!app_names::recognised(
            System::Windows,
            &unsigned("Discord.exe.txt"),
            None,
            matches
        ));
    }

    #[test]
    fn chat_origins_include_subdomains_but_not_look_alikes() {
        for domain in [
            "slack.com",
            "slack-gov.com",
            "discord.com",
            "discordapp.com",
            "telegram.org",
        ] {
            assert!(of_origin(&format!("https://{domain}")));
            assert!(of_origin(&format!("https://chat.{domain}")));
            assert!(of_origin(&format!("https://{domain}.")));
            assert!(of_origin(&format!("http://chat.{domain}")));
            assert!(!of_origin(&format!("https://not{domain}")));
            assert!(!of_origin(&format!("https://{domain}.example.org")));
            assert!(!of_origin(&format!("http://{domain}.example.org.")));
            assert!(!of_origin(&format!("https://{domain}:8443")));
        }
    }
}
