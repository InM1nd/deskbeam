//! A Mac DeskBeam sender we may connect to, and `host[:port]` user input parsing.

use std::time::Duration;

use crate::protocol::DEFAULT_PORT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Mdns,
    Manual,
    Last,
    Pair,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    /// Known from mDNS TXT `id` or a saved pairing; learned from the welcome otherwise.
    pub device_id: Option<String>,
    pub name: Option<String>,
    pub source: Source,
    /// Other addresses the Mac advertised (e.g. Wi-Fi + Thunderbolt Bridge / Ethernet / USB-C link);
    /// the connection probes all of them and dials the fastest. `host` stays the identity (`key()`).
    pub alt_hosts: Vec<String>,
    /// mDNS TXT `v` is not 3: the Mac runs a Cyclop that predates protocol v3.
    pub outdated: bool,
}

impl Endpoint {
    pub fn new(host: &str, port: u16, source: Source) -> Endpoint {
        Endpoint { host: host.to_string(), port, device_id: None, name: None, source, alt_hosts: Vec::new(), outdated: false }
    }

    pub fn key(&self) -> String {
        format!("{}:{}", self.host.to_ascii_lowercase(), self.port)
    }

    pub fn same(&self, host: &str, port: u16) -> bool {
        self.port == port && self.host.eq_ignore_ascii_case(host)
    }

    /// `ws://host:port/` (IPv6 literals bracketed).
    pub fn ws_url(&self) -> String {
        ws_url(&self.host, self.port)
    }

    pub fn label(&self) -> String {
        match &self.name {
            Some(n) if !n.is_empty() => format!("{n} — {}:{}", format_host(&self.host), self.port),
            _ => format!("{}:{}", format_host(&self.host), self.port),
        }
    }
}

pub fn format_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

pub fn ws_url(host: &str, port: u16) -> String {
    format!("ws://{}:{}/", format_host(host), port)
}

/// Lowest round-trip time among probed addresses (`None` = did not answer). Ties keep the earlier one.
pub fn fastest<T: Clone>(probes: &[(T, Option<Duration>)]) -> Option<(T, Duration)> {
    probes.iter().filter_map(|(h, rtt)| rtt.map(|r| (h.clone(), r))).min_by_key(|(_, r)| *r)
}

/// Parses `192.168.1.42:57820`, `my-mac.tailnet.ts.net`, `[fe80::1]:57820`, `ws://host:port/`. Port defaults to 57820.
pub fn parse_host_port(input: &str) -> Option<(String, u16)> {
    let mut s = input.trim();
    if s.len() >= 5 && s[..5].eq_ignore_ascii_case("ws://") {
        s = &s[5..];
    }
    let s = s.trim_end_matches('/');
    if s.is_empty() || s.contains('/') || s.chars().any(char::is_whitespace) {
        return None;
    }
    let (host, port_text) = if let Some(rest) = s.strip_prefix('[') {
        let close = rest.find(']')?;
        let after = &rest[close + 1..];
        let port = if after.is_empty() { None } else { Some(after.strip_prefix(':')?) };
        (&rest[..close], port)
    } else {
        match (s.find(':'), s.rfind(':')) {
            (Some(a), Some(b)) if a == b => (&s[..a], Some(&s[a + 1..])),
            _ => (s, None), // plain host, or bare IPv6 literal without port
        }
    };
    if host.is_empty() {
        return None;
    }
    let port = match port_text {
        None => DEFAULT_PORT,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => p.parse::<u16>().ok().filter(|p| *p > 0)?,
        Some(_) => return None,
    };
    Some((host.to_string(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Option<(String, u16)> {
        parse_host_port(s)
    }

    #[test]
    fn parses_inputs() {
        assert_eq!(p("192.168.1.42:57820"), Some(("192.168.1.42".into(), 57820)));
        assert_eq!(p(" my-mac.tailnet.ts.net "), Some(("my-mac.tailnet.ts.net".into(), 57820)));
        assert_eq!(p("[fe80::1]:6000"), Some(("fe80::1".into(), 6000)));
        assert_eq!(p("[fe80::1]"), Some(("fe80::1".into(), 57820)));
        assert_eq!(p("fe80::1"), Some(("fe80::1".into(), 57820)));
        assert_eq!(p("WS://host:1234/"), Some(("host".into(), 1234)));
        for bad in ["", "   ", "host:", "host:0", "host:70000", "host:12a", "a b", "host/path", ":80", "[::1"] {
            assert_eq!(p(bad), None, "{bad}");
        }
    }

    #[test]
    fn picks_lowest_rtt() {
        let ms = |m| Some(Duration::from_micros(m));
        let probes = [("10.0.0.5", ms(4_800)), ("169.254.10.2", ms(400)), ("10.0.0.9", None), ("192.168.1.3", ms(400))];
        assert_eq!(fastest(&probes), Some(("169.254.10.2", Duration::from_micros(400))));
        assert_eq!(fastest(&[("10.0.0.5", None)]), None);
        assert_eq!(fastest::<&str>(&[]), None);
    }

    #[test]
    fn urls_and_keys() {
        let e = Endpoint::new("FE80::1", 57820, Source::Manual);
        assert_eq!(e.ws_url(), "ws://[FE80::1]:57820/");
        assert_eq!(e.key(), "fe80::1:57820");
        assert!(e.same("fe80::1", 57820));
        assert_eq!(Endpoint::new("10.0.0.2", 1, Source::Mdns).label(), "10.0.0.2:1");
        let mut n = Endpoint::new("10.0.0.2", 1, Source::Mdns);
        n.name = Some("Mac".into());
        assert_eq!(n.label(), "Mac — 10.0.0.2:1");
    }
}
