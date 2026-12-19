//! Check the written authority before a URL parser can normalize it.
//! See vercel-labs/fx@1da8221ca src/core/shared/url_authority.zig:10-64.

pub(crate) struct ParsedUrl<'a> {
    pub(crate) scheme: String,
    pub(crate) has_userinfo: bool,
    pub(crate) host: &'a str,
    pub(crate) has_port: bool,
    pub(crate) path: &'a str,
}

impl<'a> ParsedUrl<'a> {
    pub(crate) fn parse(url: &'a str) -> Option<Self> {
        if url.bytes().any(|b| b <= b' ' || b == 0x7f || b == b'\\') {
            return None;
        }
        let (scheme, rest) = url.split_once("://")?;
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(end);
        let (has_userinfo, host_port) = match authority.rsplit_once('@') {
            Some((_, host_port)) => (true, host_port),
            None => (false, authority),
        };
        // Keep the literal host and the written port. The HTTP parser
        // canonicalizes alternate IPv4 spellings and drops default ports,
        // neither of which may decide the loopback exception.
        let (host, tail) = if let Some(ip) = host_port.strip_prefix('[') {
            let (ip, _) = ip.split_once(']')?;
            ip.parse::<std::net::Ipv6Addr>().ok()?;
            host_port.split_at(ip.len() + 2)
        } else {
            host_port.split_at(host_port.find(':').unwrap_or(host_port.len()))
        };
        if host.is_empty() {
            return None;
        }
        if !tail.is_empty() {
            let digits = tail.strip_prefix(':')?;
            if !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            digits.parse::<u16>().ok()?;
        }
        // The same parser the transport will use must accept the host too.
        let parsed = reqwest::Url::parse(url).ok()?;
        parsed.host_str()?;
        Some(Self {
            scheme: scheme.to_ascii_lowercase(),
            has_userinfo,
            host,
            has_port: !tail.is_empty(),
            path,
        })
    }

    /// The upstream loopback test, plus upstream's requirement that the port be
    /// explicit (`src/gateway/client.zig:1789-1803`).
    ///
    /// Accepts the *name* `localhost` because upstream does. That is fine for
    /// the bearer rule, where loopback is a concession that lets a local test
    /// server receive a token; it is not fine for a rule that is proving
    /// locality, which is why [`Self::is_loopback_literal_with_port`] exists.
    pub(crate) fn is_loopback_with_port(&self) -> bool {
        self.has_port && (self.is_loopback_literal() || self.host.eq_ignore_ascii_case("localhost"))
    }

    /// The same test with the *name* excluded.
    ///
    /// `localhost` is whatever the resolver says it is, and `/etc/hosts` is a
    /// file anything with write access can change. A rule whose entire purpose
    /// is "this keyless request does not leave the machine" cannot take a name
    /// something else controls as evidence of that; the address literal is the
    /// evidence.
    pub(crate) fn is_loopback_literal_with_port(&self) -> bool {
        self.has_port && self.is_loopback_literal()
    }

    fn is_loopback_literal(&self) -> bool {
        self.host == "127.0.0.1" || self.host == "[::1]"
    }
}
