//! What the content's host says, parsed: the address Graph redirects to, `Content-Range` and
//! `ETag`. Everything here is text from outside.

use std::fmt;

use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE, ETAG, HeaderMap};
use url::{Host, Url};

use crate::error::Error;
use crate::listing::MAX_LINK_LEN;

/// The longest `ETag` kept, in bytes; a longer one counts as none.
const MAX_TAG_LEN: usize = 1024;

/// Names that never leave this machine or its network (RFC 6761, RFC 6762, RFC 8375, ICANN's
/// `.internal`, and `.home`, `.corp` and `.lan`, which are in private use and not delegated): no
/// public host has one.
const LOCAL_NAMES: &[&str] = &[
    "localhost",
    "local",
    "internal",
    "home.arpa",
    "localdomain",
    "lan",
    "home",
    "corp",
    "test",
];

/// A pre-authenticated download address: whoever has it can read the file, so `Debug` prints
/// nothing of it, and it is neither stored nor logged.
#[derive(Clone)]
pub(super) struct ContentAddress(Url);

impl ContentAddress {
    /// The address in a `Location` header of Graph's, checked by the rule of ARCHITECTURE §5
    /// ("Downloads"): absolute, `https` on its own port, a public DNS name (no IP address, no
    /// single label, no local name), no user name, password or fragment, at most 16 KiB of
    /// visible ASCII. With `is_test`, `http` on a loopback address as well.
    pub(super) fn parse(text: &str, is_test: bool) -> Result<Self, Error> {
        let refuse = |reason| Err(Error::InvalidResponse { reason });
        if text.is_empty()
            || text.len() > MAX_LINK_LEN
            || !text.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return refuse("a download address is empty, too long, or not visible ASCII");
        }
        let Ok(url) = Url::parse(text) else {
            return refuse("a download address is not a valid address");
        };
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return refuse("a download address holds a user name or a fragment");
        }
        let public = url.scheme() == "https"
            && url.port().is_none()
            && matches!(url.host(), Some(Host::Domain(name)) if is_public_name(name));
        let fake_host = is_test
            && url.scheme() == "http"
            && matches!(url.host(), Some(Host::Ipv4(address)) if address.is_loopback());
        if public || fake_host {
            Ok(Self(url))
        } else {
            refuse("a download address is not https on a public host")
        }
    }

    /// The address, for the request alone.
    pub(super) fn url(&self) -> Url {
        self.0.clone()
    }
}

impl fmt::Debug for ContentAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ContentAddress([redacted])")
    }
}

/// Whether `name` (lowercase, as `Url` makes it) can be a public DNS name.
fn is_public_name(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name);
    name.contains('.')
        && !name.split('.').any(str::is_empty)
        && !LOCAL_NAMES.iter().any(|local| {
            name.strip_suffix(local)
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
}

/// `Content-Range: bytes first-last/total` of a `206` (RFC 9110 §14.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ContentRange {
    pub(super) first: u64,
    /// The last byte's position, never before `first`.
    pub(super) last: u64,
    /// The whole content's length, or `None` for `*`; always after `last`.
    pub(super) total: Option<u64>,
}

impl ContentRange {
    /// `None` for anything but one satisfied range of bytes.
    pub(super) fn parse(text: &str) -> Option<Self> {
        let (unit, rest) = text.trim().split_once(' ')?;
        if !unit.eq_ignore_ascii_case("bytes") {
            return None;
        }
        let (range, total) = rest.trim_start().split_once('/')?;
        let (first, last) = range.split_once('-')?;
        let (first, last) = (number(first)?, number(last)?);
        let total = match total {
            "*" => None,
            total => Some(number(total)?),
        };
        // `last + 1` must be a length, so the largest position is not one.
        (first <= last && last < u64::MAX && total.is_none_or(|total| last < total))
            .then_some(Self { first, last, total })
    }
}

/// ASCII digits alone (`u64::from_str` takes a `+` too).
fn number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The strong `ETag` of an answer: two answers with the same one are parts of the same bytes
/// (RFC 9110 §8.8.1). A weak, malformed or oversized one is none.
pub(super) fn strong_tag(headers: &HeaderMap) -> Option<String> {
    let tag = headers.get(ETAG)?.to_str().ok()?.trim();
    let inner = tag.strip_prefix('"')?.strip_suffix('"')?;
    (tag.len() <= MAX_TAG_LEN && !inner.is_empty() && !inner.contains('"')).then(|| tag.to_owned())
}

/// Whether the body is the content itself. We never ask for a compressed one, and its length
/// and ranges would count other bytes.
pub(super) fn is_plain(headers: &HeaderMap) -> bool {
    headers
        .get_all(CONTENT_ENCODING)
        .iter()
        .all(|value| value.as_bytes().eq_ignore_ascii_case(b"identity"))
}

/// Whether the body is an HTML page by its headers.
pub(super) fn is_html(headers: &HeaderMap) -> bool {
    headers.get(CONTENT_TYPE).is_some_and(|value| {
        let value = value.as_bytes().trim_ascii_start();
        value
            .get(..9)
            .is_some_and(|start| start.eq_ignore_ascii_case(b"text/html"))
    })
}

/// The fuzz target's entry: every parser here on `text`.
#[cfg(feature = "fuzzing")]
pub(crate) fn fuzz(text: &str) {
    if let Some(range) = ContentRange::parse(text) {
        assert!(range.first <= range.last, "a range that runs backwards");
        assert!(range.last < u64::MAX, "a range without a length");
        assert!(
            range.total.is_none_or(|total| range.last < total),
            "a range past the end"
        );
    }
    if let Ok(address) = ContentAddress::parse(text, false) {
        let url = address.url();
        assert_eq!(url.scheme(), "https", "a scheme");
        assert!(
            matches!(url.host(), Some(Host::Domain(name)) if name.contains('.')),
            "a host"
        );
        assert!(url.port().is_none() && url.username().is_empty(), "a port");
    }
    if let Ok(value) = reqwest::header::HeaderValue::from_str(text) {
        let mut headers = HeaderMap::new();
        headers.insert(ETAG, value);
        if let Some(tag) = strong_tag(&headers) {
            assert!(!tag.starts_with("W/") && tag.len() > 2, "a weak tag");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use reqwest::header::HeaderValue;

    #[test]
    fn addresses_are_https_on_public_names() {
        for good in [
            "https://b0mpua-by3301.files.1drv.com/y23vmagahszhxzlcvhasdhasghasodfi",
            "https://contoso-my.sharepoint.com/personal/x/_layouts/15/download.aspx?UniqueId=1&tempauth=v1.e",
            "https://my.microsoftpersonalcontent.com/personal/x/download.aspx?tempauth=v1.e",
            "https://example.com:443/x",
            "https://corp.example.com/x",
        ] {
            assert!(ContentAddress::parse(good, false).is_ok(), "{good}");
        }
        for bad in [
            "",
            "/relative",
            "//example.com/x",
            "http://example.com/x",
            "ftp://example.com/x",
            "file:///etc/passwd",
            "https://example.com:8443/x",
            "https://user@example.com/x",
            "https://user:pw@example.com/x",
            "https://example.com/x#fragment",
            "https://127.0.0.1/x",
            "https://2130706433/x",
            "https://[::1]/x",
            "https://192.168.1.1/x",
            "https://localhost/x",
            "https://localhost./x",
            "https://a.localhost/x",
            "https://router.local/x",
            "https://vault.internal/x",
            "https://nas.home.arpa/x",
            "https://intranet/x",
            "https://nas.lan/x",
            "https://nas.home/x",
            "https://files.corp/x",
            "https://files.test/x",
            "https://example.com/with space",
            "http://127.0.0.1:80/x",
        ] {
            assert!(ContentAddress::parse(bad, false).is_err(), "{bad}");
        }
        assert!(ContentAddress::parse("http://127.0.0.1:4123/x", true).is_ok());
        assert!(ContentAddress::parse("http://192.168.1.1/x", true).is_err());
        assert!(ContentAddress::parse("http://example.com/x", true).is_err());
        let long = format!("https://example.com/{}", "x".repeat(MAX_LINK_LEN));
        assert!(ContentAddress::parse(&long, false).is_err());
    }

    #[test]
    fn an_address_is_never_printed() {
        let address = ContentAddress::parse("https://files.example.com/SECRET", false).unwrap();
        assert_eq!(format!("{address:?}"), "ContentAddress([redacted])");
    }

    #[test]
    fn content_ranges() {
        let parse = |text| ContentRange::parse(text).map(|r| (r.first, r.last, r.total));
        assert_eq!(parse("bytes 0-1023/2048"), Some((0, 1023, Some(2048))));
        assert_eq!(parse("bytes 5-5/*"), Some((5, 5, None)));
        assert_eq!(parse("Bytes 5-6/7"), Some((5, 6, Some(7))));
        for bad in [
            "",
            "bytes",
            "bytes */2048",
            "bytes 5-4/10",
            "bytes 0-10/10",
            "bytes +0-1/2",
            "bytes 0-1",
            "bytes -1/2",
            "items 0-1/2",
            "bytes 0-1/2, 1-1/2",
            "bytes 0-18446744073709551615/*",
            "bytes 0-99999999999999999999/*",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_strong_tags_count() {
        let tag = |text: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(ETAG, HeaderValue::from_str(text).unwrap());
            strong_tag(&headers)
        };
        assert_eq!(tag("\"{GUID},3\"").as_deref(), Some("\"{GUID},3\""));
        for none in ["W/\"x\"", "x", "\"\"", "\"", "\"a\", \"b\""] {
            assert_eq!(tag(none), None, "{none}");
        }
        assert_eq!(tag(&format!("\"{}\"", "x".repeat(MAX_TAG_LEN))), None);
        assert_eq!(strong_tag(&HeaderMap::new()), None);
    }

    proptest! {
        #[test]
        fn a_range_reads_back(first in 0..1_u64 << 60, more in 0..1_u64 << 60, after in 1..1_u64 << 60) {
            let last = first + more;
            let total = last + after;
            prop_assert_eq!(
                ContentRange::parse(&format!("bytes {first}-{last}/{total}")),
                Some(ContentRange { first, last, total: Some(total) })
            );
        }
    }
}
