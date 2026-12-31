//! The addresses a "Save a login" card shows beside the site: where the person
//! will type the password, and which page is opened as them afterwards. The
//! Fonso chose both, so the person has to see them where the site's name
//! doesn't say it already.

use super::{host_within_domain, CaptureRequest};

const MAX_SHOWN_CHARS: usize = 120;

/// The sign-in page's host, unless it's the site itself or its `www.`.
pub(super) fn sign_in_host(request: &CaptureRequest) -> Option<String> {
    let site = &request.credential_domain;
    host_within_domain(&request.login_url, site)
        .filter(|host| host != site && host.strip_prefix("www.") != Some(site))
}

/// The page the session is tried on, unless it's only a host's start page.
/// Query values are left out: they can hold a token, or words that are meant
/// for the person who reads the card.
pub(super) fn opened_page(request: &CaptureRequest) -> Option<String> {
    let host = host_within_domain(&request.fetch_url, &request.credential_domain)?;
    let address = &request.fetch_url["https://".len() + host.len()..];
    let address = address.split('#').next().unwrap_or_default();
    let (path, query) = address.split_once('?').unwrap_or((address, ""));
    if matches!(path, "" | "/") && query.is_empty() {
        return None;
    }
    let mut shown = visible(path);
    for (index, part) in query.split('&').filter(|part| !part.is_empty()).enumerate() {
        shown.push(if index == 0 { '?' } else { '&' });
        // A part without a name is a value.
        if let Some((name, _)) = part.split_once('=') {
            shown.push_str(&visible(name));
            shown.push('=');
        }
        shown.push('…');
    }
    // The host is never cut, because it says whose page this is.
    let room = MAX_SHOWN_CHARS.saturating_sub(host.len());
    if shown.chars().count() > room {
        if room < 2 {
            return Some(host);
        }
        shown = shown.chars().take(room - 1).collect();
        shown.push('…');
    }
    Some(host + &shown)
}

/// Percent-encoded as a browser would send it, so that no letter can pass for
/// another one or change the direction of the text.
fn visible(text: &str) -> String {
    let mut shown = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_graphic() {
            shown.push(byte.into());
        } else {
            shown.push_str(&format!("%{byte:02X}"));
        }
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(login_url: &str, fetch_url: &str) -> CaptureRequest {
        CaptureRequest {
            credential_domain: "shop.example".into(),
            account: "work".into(),
            fetch_url: fetch_url.into(),
            login_url: login_url.into(),
        }
    }

    #[test]
    fn the_sign_in_host_shows_unless_the_site_says_it() {
        for (login_url, shown) in [
            ("https://shop.example/login", None),
            ("https://www.shop.example/login", None),
            ("https://SHOP.example/login", None),
            (
                "https://accounts.shop.example/login",
                Some("accounts.shop.example"),
            ),
            (
                "https://www.accounts.shop.example/",
                Some("www.accounts.shop.example"),
            ),
            (
                "https://wwwshop.shop.example/",
                Some("wwwshop.shop.example"),
            ),
        ] {
            let request = request(login_url, "https://shop.example/");
            assert_eq!(sign_in_host(&request).as_deref(), shown, "{login_url}");
        }
    }

    #[test]
    fn the_opened_page_shows_its_path_and_no_query_values() {
        for (fetch_url, shown) in [
            ("https://shop.example", None),
            ("https://shop.example/", None),
            ("https://api.shop.example/#top", None),
            ("https://shop.example/?", None),
            ("https://shop.example/orders", Some("shop.example/orders")),
            (
                "https://API.shop.example/orders/cancel?id=1234&all&now=yes#top",
                Some("api.shop.example/orders/cancel?id=…&…&now=…"),
            ),
            (
                "https://shop.example/?next=1234",
                Some("shop.example/?next=…"),
            ),
            ("https://shop.example?1234", Some("shop.example?…")),
            (
                "https://shop.example/\u{202e}ü?é=1",
                Some("shop.example/%E2%80%AE%C3%BC?%C3%A9=…"),
            ),
        ] {
            let request = request("https://shop.example/login", fetch_url);
            assert_eq!(opened_page(&request).as_deref(), shown, "{fetch_url}");
        }
    }

    #[test]
    fn a_long_address_keeps_its_host() {
        let long = |host: &str| {
            let fetch_url = format!("https://{host}/{}", "a".repeat(200));
            opened_page(&request("https://shop.example/login", &fetch_url)).unwrap()
        };
        let shown = long("shop.example");
        assert_eq!(shown.chars().count(), MAX_SHOWN_CHARS);
        assert!(shown.starts_with("shop.example/aaa") && shown.ends_with("a…"));

        let host = format!("{}.{}.shop.example", "b".repeat(63), "c".repeat(63));
        assert_eq!(long(&host), host);
    }
}
