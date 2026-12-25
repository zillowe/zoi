//! Taking secrets and personal paths out of error text.
//!
//! An error names what it was about: a registry's URL can hold a password or
//! a token, and a path holds the user's name. Neither may be sent or end up
//! in a crash file someone passes on.

use std::path::PathBuf;

/// `text` without the credentials and the query of every URL in it, and with
/// `~` for the user's home directory.
#[must_use]
pub fn redact(text: &str) -> String {
    let home = std::env::home_dir().map(PathBuf::into_os_string);
    let home = home.as_ref().and_then(|h| h.to_str()).unwrap_or_default();
    redact_home(&redact_urls(text), home)
}

/// Whether `c` cannot be in a URL that is part of a sentence.
fn ends_url(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\'' | '"' | '`' | '<' | '>')
}

/// `text` with every URL in it cut down to its scheme, host and path.
fn redact_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("://") {
        out.push_str(before);
        out.push_str("://");
        let end = after.find(ends_url).unwrap_or(after.len());
        let (url, following) = after.split_at(end);
        out.push_str(without_secrets(url));
        rest = following;
    }
    out.push_str(rest);
    out
}

/// What follows `://` in a URL, without its user, password, query and
/// fragment.
fn without_secrets(url: &str) -> &str {
    let authority = url.split(['/', '?', '#']).next().unwrap_or_default();
    // What follows the last colon is a port, unless a password that holds a
    // slash cut the authority short.
    let is_host = authority.starts_with('[')
        || authority
            .rsplit_once(':')
            .is_none_or(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()));
    let url = if authority.contains('@') {
        let host = authority.rsplit_once('@').map_or(0, |(user, _)| {
            // After the `@`.
            user.len() + 1
        });
        url.get(host..).unwrap_or_default()
    } else if is_host {
        url
    } else {
        url.rsplit_once('@').map_or(url, |(_, host)| host)
    };
    url.split(['?', '#']).next().unwrap_or_default()
}

/// `text` with `~` for the directory `home`.
fn redact_home(text: &str, home: &str) -> String {
    let home = home.trim_end_matches(['/', '\\']);
    if home.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(home) {
        out.push_str(before);
        // `/home/al` is not the home in `/home/alice`.
        let whole = !after
            .starts_with(|c: char| c.is_alphanumeric() || "-_.".contains(c));
        out.push_str(if whole { "~" } else { home });
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::{redact, redact_home, redact_urls};

    #[test]
    fn credentials_and_queries_are_removed() {
        for (text, wanted) in [
            (
                "Failed to clone 'https://user:TOKEN@git.example.com/x.git'",
                "Failed to clone 'https://git.example.com/x.git'"
            ),
            (
                "Cannot sync 'https://h.example:8443/r?token=SECRET': no",
                "Cannot sync 'https://h.example:8443/r': no"
            ),
            ("ssh://TOKEN@h/x and http://a:b@c", "ssh://h/x and http://c"),
            // Not encoded as it should be.
            ("https://user:pa/ss@h.example/x", "https://h.example/x"),
            ("https://h/@scope/pkg@1.2", "https://h/@scope/pkg@1.2"),
            ("http://[::1]:80/x", "http://[::1]:80/x"),
            (
                "#zoidberg@main/btop: no space",
                "#zoidberg@main/btop: no space"
            )
        ] {
            assert_eq!(redact_urls(text), wanted);
        }
    }

    #[test]
    fn the_home_directory_is_shortened() {
        assert_eq!(
            redact_home("/home/al/x: no; /home/alice/y; /home/al", "/home/al/"),
            "~/x: no; /home/alice/y; ~"
        );
        assert_eq!(redact_home("/etc/x", "/"), "/etc/x");
    }

    #[test]
    fn plain_text_is_kept() {
        assert_eq!(redact("no space left"), "no space left");
    }
}
