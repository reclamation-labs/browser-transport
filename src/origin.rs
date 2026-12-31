//! Which web pages may connect.

/// Which web pages may open a session, by their origin.
///
/// Browsers report the origin truthfully. Other programs can claim any, so
/// this keeps out foreign web pages and nothing else.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Origins {
    /// Pages from the host name the session asks for, on any port.
    #[default]
    SameHost,
    /// Pages from this computer: `localhost` and loopback addresses, on any port.
    ThisComputer,
    /// Exactly these origins, such as `https://play.example.com`.
    Only(Vec<String>),
    /// Every page, and programs that name none.
    Any,
}

impl Origins {
    /// Whether a page of this origin may connect to `host`, which is the host
    /// the client asked for, with or without a port.
    #[must_use]
    pub fn allow(&self, origin: Option<&str>, host: &str) -> bool {
        if *self == Self::Any {
            return true;
        }
        let Some(origin) = origin else { return false };
        match self {
            Self::Any => true,
            Self::Only(list) => list.iter().any(|one| one.eq_ignore_ascii_case(origin)),
            Self::SameHost => host_of_origin(origin)
                .is_some_and(|from| from.eq_ignore_ascii_case(without_port(host))),
            Self::ThisComputer => host_of_origin(origin).is_some_and(is_this_computer),
        }
    }
}

/// Whether a host name or address, without a port, means this computer.
pub(crate) fn is_this_computer(host: &str) -> bool {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || bare
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

fn host_of_origin(origin: &str) -> Option<&str> {
    let (scheme, rest) = origin.split_once("://")?;
    let known = scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http");
    let plain = !rest.is_empty() && !rest.contains(['/', '@', '?', '#', ' ']);
    (known && plain).then(|| without_port(rest))
}

pub(crate) fn without_port(host: &str) -> &str {
    if host.starts_with('[') {
        return host.find(']').map_or(host, |end| &host[..=end]);
    }
    host.split_once(':').map_or(host, |(name, _)| name)
}

/// Whether this is an origin as browsers write it: a scheme, a host and
/// perhaps a port, in lower case, and nothing behind it.
#[must_use]
pub fn is_origin(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once("://") else {
        return false;
    };
    let usual = match scheme {
        "https" => 443,
        "http" => 80,
        _ => return false,
    };
    let host = without_port(rest);
    let host_is_right = match host.strip_prefix('[') {
        Some(rest) => rest
            .strip_suffix(']')
            .and_then(|inner| inner.parse::<std::net::Ipv6Addr>().ok())
            .is_some_and(|address| format!("[{address}]") == host),
        None => {
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.'))
        }
    };
    let port_is_right = match &rest[host.len()..] {
        "" => true,
        port => port.strip_prefix(':').is_some_and(|digits| {
            digits
                .parse::<u16>()
                .is_ok_and(|port| port != usual && port.to_string() == digits)
        }),
    };
    host_is_right && port_is_right
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g7_without_a_list_only_the_same_host_is_allowed() {
        let rule = Origins::default();
        assert!(rule.allow(Some("https://play.example.com"), "play.example.com"));
        assert!(rule.allow(
            Some("https://play.example.com:8443"),
            "play.example.com:443"
        ));
        assert!(rule.allow(Some("https://[2001:db8::1]"), "[2001:db8::1]:443"));
        for foreign in [
            "https://example.com",
            "https://play.example.com.evil.test",
            "https://evil.test/play.example.com",
            "https://play.example.com@evil.test",
            "file://play.example.com",
            "play.example.com",
            "null",
            "",
        ] {
            assert!(!rule.allow(Some(foreign), "play.example.com"), "{foreign}");
        }
        assert!(!rule.allow(None, "play.example.com"));
    }

    #[test]
    fn g7_a_list_is_exact_and_everybody_has_to_be_asked_for() {
        let rule = Origins::Only(vec!["https://a.example".into()]);
        assert!(rule.allow(Some("https://a.example"), "b.example"));
        assert!(!rule.allow(Some("https://b.example"), "b.example"));
        assert!(!rule.allow(Some("http://a.example"), "b.example"));
        assert!(!rule.allow(Some("https://a.example:8443"), "b.example"));
        assert!(!rule.allow(None, "a.example"));
        assert!(Origins::Any.allow(None, "a.example"));
    }

    #[test]
    fn g7_an_origin_that_no_browser_writes_is_not_one() {
        for right in [
            "https://play.example.com",
            "http://localhost:5173",
            "https://xn--bcher-kva.example",
            "https://[2001:db8::1]:8443",
            "https://192.0.2.1",
        ] {
            assert!(is_origin(right), "{right}");
        }
        for wrong in [
            "https://*.example.com",
            "https://b\u{fc}cher.example",
            "https://Play.example.com",
            "https://play.example.com:443",
            "http://play.example.com:80",
            "https://play.example.com:",
            "https://play.example.com:0443",
            "https://play.example.com:x",
            "https://play.example.com/",
            "https://[2001:DB8::1]",
            "https://[::1",
            "ftp://play.example.com",
            "https://",
            "*",
        ] {
            assert!(!is_origin(wrong), "{wrong}");
        }
    }

    #[test]
    fn g7_this_computer_means_loopback_only() {
        let rule = Origins::ThisComputer;
        for near in [
            "http://localhost:5173",
            "http://127.0.0.1:80",
            "http://[::1]",
        ] {
            assert!(rule.allow(Some(near), "127.0.0.1"), "{near}");
        }
        for far in ["http://localhost.evil.test", "http://10.0.0.1", "null"] {
            assert!(!rule.allow(Some(far), "127.0.0.1"), "{far}");
        }
    }
}
