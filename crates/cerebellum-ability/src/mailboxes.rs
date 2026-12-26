//! Apple's mailbox URLs. The authority names the account, not its display name.

use std::{collections::BTreeSet, sync::OnceLock};

use crate::ids::MAX_ID_BYTES;

const PREFIX: &str = "account:";
const LOCAL: &str = "local";

pub struct MailboxUrl<'a> {
    pub scheme: &'a str,
    pub authority: &'a str,
    pub path: &'a str,
}

impl MailboxUrl<'_> {
    pub fn account_id(&self) -> Option<String> {
        if self.scheme.eq_ignore_ascii_case(LOCAL) {
            return Some(format!("{PREFIX}{LOCAL}"));
        }
        // The local key is reserved even if a remote index row uses it as
        // its authority. Such a row can still be selected on its own.
        let key = self.authority.to_ascii_lowercase();
        if key == LOCAL || !valid_authority(&key) {
            return None;
        }
        Some(format!("{PREFIX}{key}"))
    }
}

fn valid_authority(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_ID_BYTES - PREFIX.len()
        && key.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

pub fn is_account_id(id: &str) -> bool {
    id.strip_prefix(PREFIX).is_some_and(valid_authority)
}

pub fn parse(url: &str) -> Option<MailboxUrl<'_>> {
    let (scheme, tail) = url.split_once("://")?;
    let mut scheme_bytes = scheme.bytes();
    if !scheme_bytes.next()?.is_ascii_alphabetic()
        || !scheme_bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    let tail = tail.split(['?', '#']).next()?;
    let (authority, path) = tail.split_once('/').unwrap_or((tail, ""));
    Some(MailboxUrl {
        scheme,
        authority,
        path,
    })
}

pub fn percent_decode(text: &str) -> Option<String> {
    let mut input = text.bytes();
    let mut decoded = Vec::with_capacity(text.len());
    while let Some(byte) = input.next() {
        decoded.push(if byte == b'%' {
            let high = char::from(input.next()?).to_digit(16)?;
            let low = char::from(input.next()?).to_digit(16)?;
            (high * 16 + low) as u8
        } else {
            byte
        });
    }
    String::from_utf8(decoded).ok()
}

pub fn account_id(mailbox: &str) -> Option<String> {
    parse(mailbox)?.account_id()
}

pub fn covering_account(mailbox: &str) -> Option<String> {
    let url = parse(mailbox)?;
    let account = url.account_id()?;
    (!stays_out(&url)).then_some(account)
}

fn stays_out(url: &MailboxUrl<'_>) -> bool {
    let Some(path) = percent_decode(url.path) else {
        return true;
    };
    if path.contains('\0') {
        return true;
    }
    let names = excluded_names();
    // This also checks names hidden behind encoded slashes, and excludes
    // subfolders of Junk and Trash along with the parent.
    path.split('/').any(|part| names.contains(&fold(part)))
}

// Folder names used by Mail and servers for junk, spam, and deleted mail.
const EXCLUDED_NAMES: &[&str] = &[
    // English, including Exchange's quarantine.
    "Junk",
    "Junk E-mail",
    "Junk Email",
    "Junk Mail",
    "Spam",
    "Bulk",
    "Bulk Mail",
    "Trash",
    "Bin",
    "Deleted Items",
    "Deleted Messages",
    "Infected Items",
    // Turkish.
    "Gereksiz",
    "Gereksiz E-posta",
    "Önemsiz E-posta",
    "İstenmeyen",
    "Çöp Kutusu",
    "Çöp",
    "Silinmiş Öğeler",
    "Silinmiş Mesajlar",
    // German, French, Spanish, Italian and Dutch.
    "Junk-E-Mail",
    "Papierkorb",
    "Gelöschte Objekte",
    "Gelöschte Elemente",
    "Gelöschte Nachrichten",
    "Courrier indésirable",
    "Indésirables",
    "Pourriel",
    "Corbeille",
    "Éléments supprimés",
    "Messages supprimés",
    "Correo no deseado",
    "No deseado",
    "Correo basura",
    "Papelera",
    "Elementos eliminados",
    "Elementos borrados",
    "Posta indesiderata",
    "Indesiderata",
    "Posta indesiderati",
    "Cestino",
    "Posta eliminata",
    "Elementi eliminati",
    "Ongewenst",
    "Ongewenste e-mail",
    "Ongewenste post",
    "Prullenbak",
    "Verwijderde items",
    // Portuguese and Polish.
    "Lixo",
    "Lixo Eletrônico",
    "Lixo Eletrónico",
    "Lixeira",
    "Itens Excluídos",
    "Itens Eliminados",
    "Mensagens Excluídas",
    "Kosz",
    "Wiadomości-śmieci",
    "Elementy usunięte",
    // Russian.
    "Спам",
    "Нежелательная почта",
    "Корзина",
    "Удаленные",
    // Chinese (simplified and traditional), Japanese and Korean.
    "垃圾邮件",
    "垃圾箱",
    "废纸篓",
    "已删除",
    "已删除邮件",
    "垃圾郵件",
    "垃圾桶",
    "刪除的郵件",
    "迷惑メール",
    "ゴミ箱",
    "削除済みアイテム",
    "스팸함",
    "스팸",
    "휴지통",
    "지운 편지함",
];

fn excluded_names() -> &'static BTreeSet<String> {
    static NAMES: OnceLock<BTreeSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| EXCLUDED_NAMES.iter().map(|name| fold(name)).collect())
}

fn fold(name: &str) -> String {
    let mut folded = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            'İ' | 'ı' => folded.push('i'),
            _ => folded.extend(c.to_lowercase()),
        }
    }
    // Mail often stores decomposed names. Compose the pairs that can match
    // one of the excluded names, including a lowercased Turkish dotted I.
    let mut out = String::with_capacity(folded.len());
    let mut chars = folded.chars().peekable();
    while let Some(base) = chars.next() {
        let composed = match (base, chars.peek()) {
            ('e', Some('\u{301}')) => Some('é'),
            ('i', Some('\u{301}')) => Some('í'),
            ('o', Some('\u{301}')) => Some('ó'),
            ('s', Some('\u{301}')) => Some('ś'),
            ('c', Some('\u{301}')) => Some('ć'),
            ('o', Some('\u{302}')) => Some('ô'),
            ('e', Some('\u{328}')) => Some('ę'),
            ('o', Some('\u{308}')) => Some('ö'),
            ('u', Some('\u{308}')) => Some('ü'),
            ('c', Some('\u{327}')) => Some('ç'),
            ('s', Some('\u{327}')) => Some('ş'),
            ('g', Some('\u{306}')) => Some('ğ'),
            ('i', Some('\u{307}')) => Some('i'),
            _ => None,
        };
        if let Some(letter) = composed {
            chars.next();
            out.push(letter);
        } else {
            out.push(base);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{validate_scope, Token};
    use serde_json::json;

    #[test]
    fn account_and_mailbox_ids_are_disjoint_and_mailbox_ids_keep_their_case() {
        let account = "account:a1-b2";
        let upper = "imap://A1-B2/INBOX";
        let lower = "imap://a1-b2/INBOX";
        assert!(is_account_id(account));
        assert!(!is_account_id(upper));
        assert!(parse(account).is_none());
        assert_eq!(account_id(upper).as_deref(), Some(account));
        assert_eq!(account_id(lower).as_deref(), Some(account));
        assert_eq!(
            account_id("local:///INBOX").as_deref(),
            Some("account:local")
        );
        assert_eq!(account_id("imap://local/INBOX"), None);
        let exact = validate_scope(Token::Mail, &json!({"mailbox":[upper]})).unwrap();
        assert!(exact.contains_container(upper));
        assert!(!exact.contains_container(lower));
        let whole = validate_scope(Token::Mail, &json!({"mailbox":[account]})).unwrap();
        assert!(whole.contains_container(upper));
        assert!(whole.contains_container(lower));
        assert!(!whole.contains_container(account));
    }

    #[test]
    fn excluded_mailboxes_require_their_own_picks() {
        for path in [
            "Junk",
            "JUNK/2026",
            "Inbox%2FJunk",
            "Deleted%20Items",
            "Trash",
            "%5BGmail%5D/Spam",
            "Infected%20Items",
            "C%CC%A7o%CC%88p%20Kutusu",
            "Gereksiz",
            "Papierkorb",
            "Itens%20Exclui%CC%81dos",
            "%E5%9E%83%E5%9C%BE%E9%82%AE%E4%BB%B6",
            "%FF",
        ] {
            let mailbox = format!("imap://a/{path}");
            let whole = validate_scope(Token::Mail, &json!({"mailbox":["account:a"]})).unwrap();
            let both =
                validate_scope(Token::Mail, &json!({"mailbox":["account:a",mailbox]})).unwrap();
            assert!(!whole.contains_container(&mailbox), "{path}");
            assert!(both.contains_container(&mailbox), "{path}");
        }
        for name in EXCLUDED_NAMES {
            assert!(
                excluded_names().contains(&fold(&name.to_uppercase())),
                "{name}"
            );
        }
    }
}
