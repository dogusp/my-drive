//! `SharePoint`'s own access token for uploads (ARCHITECTURE §5, "A token for `SharePoint`'s upload
//! addresses").
//!
//! The upload addresses of work and school drives open by themselves today, through the `tempauth`
//! in them. Microsoft takes that away from 1 April 2027, and an administrator can already: such
//! an address then opens only with an Entra access token whose audience is the address's own host.
//! This module knows which hosts may be given one, which permission it needs, what a refusal of the
//! token endpoint means, and keeps the tokens. In memory only: nothing here is ever stored.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use tokio::time::Instant;
use url::{Host, Url};

use crate::endpoints::Endpoints;
use crate::error::{
    ADMIN_CONSENT_CODES, CONSENT_MISSING, Error, POLICY_CODES, ProviderDetails,
    refresh_error_is_terminal,
};
use crate::secret::AccessToken;

/// The delegated permission of `SharePoint` an upload needs: writing the user's files. The same one
/// Microsoft's file picker asks for to write to `OneDrive`.
pub(crate) const PERMISSION: &str = "MyFiles.Write";

/// `SharePoint` Online's own application id: how a granted scope may name the resource.
const SHAREPOINT_APP_ID: &str = "00000003-0000-0ff1-ce00-000000000000";

/// How long a refusal is taken for the answer before Microsoft is asked again. Somebody has to do
/// something about it first, and until then every upload would ask in vain.
/// [`Session::refresh_now`](crate::Session::refresh_now) asks again at once.
const REFUSAL_KEPT: Duration = Duration::from_secs(3600);

/// What stands between an account and the `SharePoint` permission its uploads need, and who can
/// change it ([`Error::UploadPermission`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UploadProblem {
    /// The permission was not agreed to, or Microsoft wants to see the user for it. The user agrees
    /// on Microsoft's page, in a sign-in that asks for it. my-drive's sign-in does not ask yet
    /// (ROADMAP, M4), so until then signing in again changes nothing.
    ConsentMissing,
    /// Only an administrator of the organisation can agree to it.
    AdminApproval,
    /// The app registration does not list the permission: whoever owns it adds it. my-drive's
    /// maintainer for the built-in client id, the user for one of their own.
    NotRegistered,
    /// The organisation's rules, or how it set up `SharePoint`, refuse it: its administrator can say
    /// why.
    Blocked,
}

impl UploadProblem {
    /// The error's stable code ([`Error::code`]).
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::ConsentMissing => "upload_consent_missing",
            Self::AdminApproval => "upload_admin_approval_required",
            Self::NotRegistered => "upload_permission_not_registered",
            Self::Blocked => "upload_blocked_by_policy",
        }
    }
}

/// What has to happen, for the error's text.
impl fmt::Display for UploadProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ConsentMissing => "it was not agreed to",
            Self::AdminApproval => "an administrator has to approve it",
            Self::NotRegistered => "the app registration does not list it",
            Self::Blocked => "the organisation does not allow it",
        })
    }
}

/// The `SharePoint` host of `url`, when a token may go there: `https`, its own port, no user name,
/// and exactly one label under `sharepoint.com`, as every organisation's host is
/// (`contoso.sharepoint.com`, `contoso-my.sharepoint.com`). In lower case, as [`Url`] keeps hosts.
///
/// The other clouds' domains (`sharepoint.us`, `sharepoint.cn`, …) are not in it: my-drive signs in
/// to the global cloud alone.
pub(crate) fn token_host(url: &Url, endpoints: &Endpoints) -> Option<String> {
    if let Some((base, host)) = &endpoints.sharepoint
        && endpoints.is_test
        && url.origin() == base.origin()
    {
        return Some(host.clone());
    }
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let Some(Host::Domain(name)) = url.host() else {
        return None;
    };
    let tenant = name.strip_suffix(".sharepoint.com")?;
    let label = !tenant.is_empty()
        && tenant
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    label.then(|| name.to_owned())
}

/// Whether `url` opens by itself.
pub(crate) fn opens_by_itself(url: &Url) -> bool {
    url.query_pairs()
        .any(|(name, value)| name.eq_ignore_ascii_case("tempauth") && !value.is_empty())
}

/// The scopes to ask for: the permission at `host`, and what brings the ID token and the rotated
/// refresh token, as in every other refresh.
pub(crate) fn scopes(host: &str) -> String {
    format!("openid profile offline_access https://{host}/{PERMISSION}")
}

/// Whether a granted scope is the permission at `host`.
pub(crate) fn grants(granted: &str, host: &str) -> bool {
    let (resource, scope) = granted.rsplit_once('/').unwrap_or(("", granted));
    let resource = resource
        .strip_prefix("https://")
        .unwrap_or(resource)
        .trim_end_matches('/');
    scope.eq_ignore_ascii_case(PERMISSION)
        && (resource.is_empty()
            || resource.eq_ignore_ascii_case(host)
            || resource.eq_ignore_ascii_case(SHAREPOINT_APP_ID))
}

/// "The app asks for a resource or permission its registration does not list" (Microsoft's "AADSTS
/// error codes"): 65005 and 650057 the resource, 650056 the permissions (or nobody agreed to them),
/// 28002, 28003 and 70011 a scope that is not one.
const NOT_REGISTERED_CODES: &[u32] = &[65005, 650_056, 650_057, 28002, 28003, 70011];

/// The organisation has no `SharePoint` for the app: 500011 not in the tenant, 500014 switched off,
/// 650052 not subscribed to.
const NO_SHAREPOINT_CODES: &[u32] = &[500_011, 500_014, 650_052];

/// Why the token endpoint gave no `SharePoint` token.
pub(crate) enum Refusal {
    /// It is about `SharePoint` alone.
    Problem(UploadProblem),
    /// It may be the whole sign-in that ended: a refresh for Graph tells.
    PerhapsAll(UploadProblem),
    /// Asking again may help.
    ForNow,
}

pub(crate) fn classify(details: &ProviderDetails) -> Refusal {
    let is = |codes: &[u32]| details.has_code(codes);
    if is(ADMIN_CONSENT_CODES) {
        Refusal::Problem(UploadProblem::AdminApproval)
    } else if is(&[CONSENT_MISSING]) || details.code == "consent_required" {
        Refusal::Problem(UploadProblem::ConsentMissing)
    } else if is(NOT_REGISTERED_CODES)
        || matches!(
            details.code.as_str(),
            "invalid_scope" | "invalid_resource" | "invalid_target"
        )
    {
        Refusal::Problem(UploadProblem::NotRegistered)
    } else if is(NO_SHAREPOINT_CODES) || is(POLICY_CODES) {
        Refusal::Problem(UploadProblem::Blocked)
    } else if matches!(
        details.code.as_str(),
        "invalid_grant" | "interaction_required" | "login_required"
    ) {
        Refusal::PerhapsAll(UploadProblem::ConsentMissing)
    } else if refresh_error_is_terminal(details) {
        Refusal::PerhapsAll(UploadProblem::Blocked)
    } else {
        Refusal::ForNow
    }
}

/// An account's `SharePoint` tokens, each for exactly one host, and the refusals.
#[derive(Default)]
pub(crate) struct HostTokens {
    hosts: HashMap<String, Known>,
    /// Counts tokens, so a `401` for an old one does not throw away its successor.
    generation: u64,
}

enum Known {
    Token {
        token: AccessToken,
        refresh_at: Instant,
        generation: u64,
    },
    Refused {
        error: Error,
        since: Instant,
    },
}

impl HostTokens {
    /// What is known for `host`: a token that is still good, or a refusal that still stands.
    pub(crate) fn get(
        &self,
        host: &str,
        now: Instant,
    ) -> Option<Result<(AccessToken, u64), Error>> {
        match self.hosts.get(host)? {
            Known::Token {
                token,
                refresh_at,
                generation,
            } => (now < *refresh_at).then(|| Ok((token.clone(), *generation))),
            Known::Refused { error, since } => (now.duration_since(*since) < REFUSAL_KEPT)
                .then(|| error.replay())
                .flatten()
                .map(Err),
        }
    }

    pub(crate) fn keep(&mut self, host: &str, token: AccessToken, refresh_at: Instant) -> u64 {
        self.generation += 1;
        let generation = self.generation;
        self.hosts.insert(
            host.to_owned(),
            Known::Token {
                token,
                refresh_at,
                generation,
            },
        );
        generation
    }

    pub(crate) fn refuse(&mut self, host: &str, error: &Error, now: Instant) {
        if let Some(error) = error.replay() {
            let refused = Known::Refused { error, since: now };
            self.hosts.insert(host.to_owned(), refused);
        }
    }

    /// `host` refused the token of `generation`.
    pub(crate) fn rejected(&mut self, host: &str, generation: u64) {
        if matches!(self.hosts.get(host), Some(Known::Token { generation: kept, .. }) if *kept == generation)
        {
            self.hosts.remove(host);
        }
    }

    /// Asks again for what was refused.
    pub(crate) fn forget_refusals(&mut self) {
        self.hosts
            .retain(|_, known| matches!(known, Known::Token { .. }));
    }

    pub(crate) fn clear(&mut self) {
        self.hosts.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const HOST: &str = "contoso-my.sharepoint.com";

    fn host_of(address: &str) -> Option<String> {
        token_host(&Url::parse(address).ok()?, &Endpoints::microsoft().unwrap())
    }

    #[test]
    fn a_token_goes_to_an_organisations_sharepoint_host_only() {
        for (address, host) in [
            ("https://contoso-my.sharepoint.com/personal/x", HOST),
            ("https://CONTOSO-my.SharePoint.com/x", HOST),
            ("https://contoso-my.sharepoint.com:443/x", HOST),
            (
                "https://contoso.sharepoint.com/sites/x?guid=1",
                "contoso.sharepoint.com",
            ),
        ] {
            assert_eq!(host_of(address).as_deref(), Some(host), "{address}");
        }
        for refused in [
            "http://contoso.sharepoint.com/x",
            "https://contoso.sharepoint.com:8443/x",
            "https://user@contoso.sharepoint.com/x",
            "https://:word@contoso.sharepoint.com/x",
            "https://sharepoint.com/x",
            "https://.sharepoint.com/x",
            "https://a.b.sharepoint.com/x",
            "https://contoso.sharepoint.com./x",
            "https://contososharepoint.com/x",
            "https://contoso.sharepoint.com.evil.example/x",
            "https://evil.example/contoso.sharepoint.com",
            "https://evil.example\\@contoso.sharepoint.com/x",
            "https://contoso.sharepoint.us/x",
            "https://contoso.sharepoint.cn/x",
            "https://contoso.sharepoint-df.com/x",
            "https://my.microsoftpersonalcontent.com/personal/x",
            "https://api.onedrive.com/rup/x",
            "https://sn3302.up.1drv.com/up/x",
            "https://graph.microsoft.com/v1.0/x",
            "https://127.0.0.1/x",
        ] {
            assert_eq!(host_of(refused), None, "{refused}");
        }
    }

    #[test]
    fn tempauth_is_read_from_the_query_alone() {
        let opens = |address: &str| opens_by_itself(&Url::parse(address).unwrap());
        assert!(opens("https://c.sharepoint.com/x?guid=1&tempauth=v1.e"));
        assert!(opens("https://c.sharepoint.com/x?TempAuth=v1.e"));
        for closed in [
            "https://c.sharepoint.com/x",
            "https://c.sharepoint.com/tempauth=1",
            "https://c.sharepoint.com/x?tempauth=",
            "https://c.sharepoint.com/x?tempauth",
            "https://c.sharepoint.com/x?a=tempauth%3D1",
        ] {
            assert!(!opens(closed), "{closed}");
        }
    }

    #[test]
    fn a_grant_is_for_this_host() {
        for good in [
            "https://contoso-my.sharepoint.com/MyFiles.Write",
            "https://contoso-my.sharepoint.com//MyFiles.Write",
            "00000003-0000-0ff1-ce00-000000000000/MyFiles.Write",
            "myfiles.write",
        ] {
            assert!(grants(good, HOST), "{good}");
        }
        for bad in [
            "https://contoso-my.sharepoint.com/MyFiles.Read",
            "https://fabrikam-my.sharepoint.com/MyFiles.Write",
            "https://graph.microsoft.com/MyFiles.Write",
            "openid",
            "",
        ] {
            assert!(!grants(bad, HOST), "{bad}");
        }
    }

    #[test]
    fn a_refusal_says_who_can_help() {
        use UploadProblem::{AdminApproval, Blocked, ConsentMissing, NotRegistered};

        let of = |code: &str, number: u32, status: u16| {
            classify(&ProviderDetails {
                code: code.to_owned(),
                error_codes: vec![number],
                http_status: Some(status),
                ..ProviderDetails::default()
            })
        };
        let problem = |refusal| match refusal {
            Refusal::Problem(problem) => Some((problem, true)),
            Refusal::PerhapsAll(problem) => Some((problem, false)),
            Refusal::ForNow => None,
        };
        for (code, number, expected) in [
            ("invalid_grant", 65001, (ConsentMissing, true)),
            ("consent_required", 0, (ConsentMissing, true)),
            ("invalid_grant", 90094, (AdminApproval, true)),
            ("invalid_client", 650_056, (NotRegistered, true)),
            ("invalid_resource", 650_057, (NotRegistered, true)),
            ("invalid_client", 65005, (NotRegistered, true)),
            ("invalid_scope", 70011, (NotRegistered, true)),
            ("invalid_scope", 0, (NotRegistered, true)),
            ("invalid_grant", 53003, (Blocked, true)),
            ("invalid_resource", 500_011, (NotRegistered, true)),
            ("unauthorized_client", 500_014, (Blocked, true)),
            ("invalid_grant", 700_082, (ConsentMissing, false)),
            ("interaction_required", 50076, (ConsentMissing, false)),
            ("invalid_client", 7_000_218, (Blocked, false)),
        ] {
            assert_eq!(
                problem(of(code, number, 400)),
                Some(expected),
                "{code} {number}"
            );
        }
        assert_eq!(problem(of("temporarily_unavailable", 90033, 400)), None);
        assert_eq!(problem(of("server_error", 0, 500)), None);
    }

    #[test]
    fn a_token_is_kept_for_its_host_until_it_ages_or_is_refused() {
        let mut tokens = HostTokens::default();
        let now = Instant::now();
        let later = now + Duration::from_secs(600);
        let token = || AccessToken::new("fake".to_owned());
        let first = tokens.keep(HOST, token(), later);
        assert!(matches!(tokens.get(HOST, now), Some(Ok((_, of))) if of == first));
        assert!(tokens.get("contoso.sharepoint.com", now).is_none());
        assert!(tokens.get(HOST, later).is_none());
        // A `401` for an older token leaves the newer one.
        let second = tokens.keep(HOST, token(), later);
        tokens.rejected(HOST, first);
        assert!(tokens.get(HOST, now).is_some());
        tokens.rejected(HOST, second);
        assert!(tokens.get(HOST, now).is_none());

        let refused = Error::UploadPermission {
            problem: UploadProblem::AdminApproval,
            details: None,
        };
        tokens.refuse(HOST, &refused, now);
        tokens.keep("contoso.sharepoint.com", token(), later);
        let still = now + REFUSAL_KEPT.saturating_sub(Duration::from_secs(1));
        assert!(matches!(tokens.get(HOST, still), Some(Err(_))));
        assert!(tokens.get(HOST, now + REFUSAL_KEPT).is_none());
        tokens.forget_refusals();
        assert!(tokens.get(HOST, now).is_none());
        assert!(tokens.get("contoso.sharepoint.com", now).is_some());
        tokens.clear();
        assert!(tokens.get("contoso.sharepoint.com", now).is_none());
    }

    proptest! {
        /// Whatever an address looks like, the host a token is got for is the one it goes to.
        #[test]
        fn a_host_with_a_token_is_the_addresss_own(
            before in "(https?://)?[a-zA-Z0-9.@:/\\\\%?#-]{0,20}",
            after in "[a-zA-Z0-9.@:/\\\\%?#-]{0,20}",
        ) {
            let address = format!("{before}.sharepoint.com{after}");
            if let Some(host) = host_of(&address) {
                let url = Url::parse(&address).unwrap();
                prop_assert_eq!(url.scheme(), "https");
                prop_assert_eq!(url.host_str(), Some(host.as_str()));
                let start = format!("https://{host}/");
                prop_assert!(url.as_str().starts_with(&start));
                prop_assert_eq!(host.split('.').count(), 3);
                prop_assert!(host.ends_with(".sharepoint.com"));
            }
        }
    }
}
