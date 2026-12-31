//! The path check the relay ([`crate::relay`]) applies to every request the
//! guest sends to its host origin.
//!
//! Derived from Fenders' `fenders-node` (Apache-2.0; see NOTICE).

/// A guest path that cannot leave the route's prefix on the peer, however the
/// peer decodes it. Decoded once, it must be rooted and hold no `%` (so no
/// double encoding), `;` (no path parameters), backslash, duplicate slash or
/// control character, and no `.` or `..` segment; an encoded `/` is refused
/// outright.
///
/// Gives `(decoded_path, canonical_path_and_query)` so callers authorize
/// against the decoded path and forward an unambiguously canonical target.
pub fn confined(path_and_query: &str) -> Option<(String, String)> {
    let (path, query) = match path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path_and_query, None),
    };
    if path.to_ascii_lowercase().contains("%2f") {
        return None;
    }
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }
        let hex = [bytes.next(), bytes.next()];
        let [Some(high), Some(low)] = hex else {
            return None;
        };
        let value = std::str::from_utf8(&[high, low])
            .ok()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok())?;
        decoded.push(value);
    }
    if decoded.first() != Some(&b'/')
        || decoded.windows(2).any(|w| w == b"//")
        || decoded
            .iter()
            .any(|b| matches!(b, b'%' | b';' | b'\\') || b.is_ascii_control())
        || decoded
            .split(|b| *b == b'/')
            .any(|segment| segment == b"." || segment == b"..")
    {
        return None;
    }
    let decoded_str = String::from_utf8(decoded).ok()?;
    let mut canonical = String::with_capacity(decoded_str.len());
    for byte in decoded_str.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'/' | b'-'
                    | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b'='
                    | b':'
                    | b'@'
            )
        {
            canonical.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(canonical, "%{byte:02X}");
        }
    }
    if let Some(query) = query {
        canonical.push('?');
        canonical.push_str(query);
    }
    Some((decoded_str, canonical))
}

#[cfg(test)]
mod tests {
    use super::confined;
    #[test]
    fn paths_cannot_leave_their_route() {
        for (good, decoded, canonical) in [
            ("/", "/", "/"),
            ("/v1/run", "/v1/run", "/v1/run"),
            (
                "/v1/run?step=1&next=..%2Fx",
                "/v1/run",
                "/v1/run?step=1&next=..%2Fx",
            ),
            ("/a.b/c..d", "/a.b/c..d", "/a.b/c..d"),
            ("/a%20b", "/a b", "/a%20b"),
            ("/v1/run/%65gress", "/v1/run/egress", "/v1/run/egress"),
        ] {
            let (got_decoded, got_canonical) = confined(good).unwrap();
            assert_eq!(got_decoded, decoded, "{good}");
            assert_eq!(got_canonical, canonical, "{good}");
        }
        for bad in [
            "v1",
            "//v1/run/egress",
            "/v1//run/egress",
            "/..",
            "/v1/../x",
            "/v1/./x",
            "/%2e%2e/x",
            "/.%2E/x",
            "/v1%2fx",
            "/v1%5Cx",
            "/v1\\x",
            "/x%00",
            "/..;/x",
            "/v1/..;jsessionid=1/x",
            "/%252e%252e/x",
            "/%2e%2e%3b/x",
            "/x%2",
            "/x%zz",
            "/x\tx",
        ] {
            assert!(confined(bad).is_none(), "{bad}");
        }
    }
}
