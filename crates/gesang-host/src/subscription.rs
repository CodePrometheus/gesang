//! One-time reverse delivery of a provider challenge for an exact host operation.

use std::{
    collections::{HashMap, hash_map::Entry},
    fmt,
    net::{Ipv4Addr, Ipv6Addr},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::http::Uri;
use gesang_core::{Error, Result, Runtime};
use tokio::time::Instant;
use uuid::Uuid;

/// A browser challenge returned only through the authenticated private callback.
pub struct SubscriptionChallenge {
    /// The first-party authorization URL.
    pub verification_url: String,
    /// The optional short code the owner enters on the provider's page.
    pub display_code: Option<String>,
}

impl fmt::Debug for SubscriptionChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriptionChallenge")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Default)]
pub(crate) struct SubscriptionChallenges(Arc<Mutex<HashMap<Uuid, Pending>>>);

struct Pending {
    runtime: Runtime,
    attempt: Uuid,
    deadline: Instant,
    challenge: Option<SubscriptionChallenge>,
}

pub(crate) struct ChallengeGuard {
    pub(crate) id: Uuid,
    challenges: SubscriptionChallenges,
}

impl Drop for ChallengeGuard {
    fn drop(&mut self) {
        self.challenges
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

impl ChallengeGuard {
    pub(crate) fn take(&self) -> Result<SubscriptionChallenge> {
        self.challenges
            .0
            .lock()
            .map_err(|_| unavailable())?
            .remove(&self.id)
            .filter(|entry| Instant::now() < entry.deadline)
            .and_then(|entry| entry.challenge)
            .ok_or(Error::NotFound)
    }
}

impl SubscriptionChallenges {
    pub(crate) fn reserve(
        &self,
        runtime: Runtime,
        attempt: Uuid,
        lifetime: Duration,
    ) -> Result<ChallengeGuard> {
        let id = Uuid::new_v4();
        let deadline = Instant::now()
            .checked_add(lifetime)
            .ok_or_else(unavailable)?;
        let mut pending = self.0.lock().map_err(|_| unavailable())?;
        let Entry::Vacant(entry) = pending.entry(id) else {
            return Err(unavailable());
        };
        entry.insert(Pending {
            runtime,
            attempt,
            deadline,
            challenge: None,
        });
        Ok(ChallengeGuard {
            id,
            challenges: self.clone(),
        })
    }

    pub(crate) fn deliver(
        &self,
        runtime: &Runtime,
        id: Uuid,
        attempt: Uuid,
        challenge: SubscriptionChallenge,
    ) -> Result<()> {
        validate(&challenge)?;
        let mut pending = self.0.lock().map_err(|_| unavailable())?;
        let entry = pending.get_mut(&id).ok_or(Error::NotFound)?;
        if entry.runtime != *runtime || entry.attempt != attempt {
            return Err(Error::Forbidden);
        }
        if Instant::now() >= entry.deadline {
            return Err(Error::NotFound);
        }
        if entry.challenge.is_some() {
            return Err(Error::RequestConflict);
        }
        entry.challenge = Some(challenge);
        Ok(())
    }
}

const MAX_VERIFICATION_URL_LEN: usize = 2048;
const MAX_HOST_LEN: usize = 253;
const MAX_DISPLAY_CODE_LEN: usize = 64;

fn validate(challenge: &SubscriptionChallenge) -> Result<()> {
    let raw = challenge.verification_url.as_str();
    if raw.is_empty()
        || raw.len() > MAX_VERIFICATION_URL_LEN
        || raw
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || b == b'#' || b == b'\\')
    {
        return Err(Error::Forbidden);
    }

    let url = raw.parse::<Uri>().map_err(|_| Error::Forbidden)?;
    if url.scheme_str() != Some("https") {
        return Err(Error::Forbidden);
    }

    let authority = url.authority().ok_or(Error::Forbidden)?;
    if authority.as_str().contains('@') {
        return Err(Error::Forbidden);
    }
    if authority.as_str().contains(':') && url.port_u16().is_none_or(|port| port == 0) {
        return Err(Error::Forbidden);
    }

    let host = url.host().ok_or(Error::Forbidden)?;
    if !is_valid_public_domain(host) {
        return Err(Error::Forbidden);
    }

    let path = url.path();
    if (!path.is_empty() && !path.starts_with('/'))
        || path.split('/').any(|segment| segment == "..")
    {
        return Err(Error::Forbidden);
    }

    if let Some(code) = &challenge.display_code
        && (code.is_empty()
            || code.len() > MAX_DISPLAY_CODE_LEN
            || !code
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
    {
        return Err(Error::Forbidden);
    }

    Ok(())
}

fn is_valid_public_domain(host: &str) -> bool {
    if host.is_empty()
        || host.len() > MAX_HOST_LEN
        || host.starts_with('[')
        || host.ends_with(']')
        || host.parse::<Ipv4Addr>().is_ok()
        || host.parse::<Ipv6Addr>().is_ok()
    {
        return false;
    }

    let lower = host.to_ascii_lowercase();
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
    {
        return false;
    }

    let labels: Vec<&str> = lower.split('.').collect();
    if labels.len() < 2 {
        return false;
    }

    let all_labels_valid = labels.iter().all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && label
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric())
            && label
                .bytes()
                .last()
                .is_some_and(|b| b.is_ascii_alphanumeric())
    });
    if !all_labels_valid {
        return false;
    }

    labels
        .last()
        .is_some_and(|tld| tld.len() >= 2 && tld.bytes().any(|b| b.is_ascii_alphabetic()))
}

fn unavailable() -> Error {
    Error::Uncertain("subscription challenge delivery is unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn challenge(verification_url: &str, display_code: Option<&str>) -> SubscriptionChallenge {
        SubscriptionChallenge {
            verification_url: verification_url.to_owned(),
            display_code: display_code.map(str::to_owned),
        }
    }

    #[test]
    fn accepts_valid_https_urls_with_or_without_display_code() {
        let valid = [
            challenge("https://issuer.example/device", Some("ABCD-1234")),
            challenge("https://auth.example.com/authorize?user_code=XYZ9", None),
            challenge(
                "https://login.example.org:8443/oauth/device",
                Some("CODE99"),
            ),
            challenge("https://auth.example.com", None),
        ];

        for item in &valid {
            assert!(
                validate(item).is_ok(),
                "expected valid challenge for {}",
                item.verification_url
            );
        }
    }

    #[test]
    fn rejects_non_https_and_malformed_urls() {
        let invalid = [
            challenge("", None),
            challenge("http://auth.example.com/device", Some("ABCD-1234")),
            challenge("javascript:alert(1)", None),
            challenge("https://auth.example.com/device#fragment", None),
            challenge("https://auth.example.com/device with space", None),
            challenge(" https://auth.example.com/device", None),
            challenge("https://auth.example.com/device\n", None),
            challenge("https://auth.example.com\\device", None),
            challenge("https://auth.example.com/../secret", None),
            challenge(
                &format!("https://auth.example.com/{}", "a".repeat(2048)),
                None,
            ),
        ];

        for item in &invalid {
            assert!(
                matches!(validate(item), Err(Error::Forbidden)),
                "expected Forbidden for {}",
                item.verification_url
            );
        }
    }

    #[test]
    fn rejects_userinfo_ip_literals_and_non_public_hosts() {
        let invalid = [
            challenge("https://user:pass@auth.example.com/device", None),
            challenge("https://@auth.example.com/device", None),
            challenge("https://localhost/device", None),
            challenge("https://sub.localhost/device", None),
            challenge("https://service.local/device", None),
            challenge("https://service.internal/device", None),
            challenge("https://127.0.0.1/device", None),
            challenge("https://192.168.1.10/device", None),
            challenge("https://[::1]/device", None),
            challenge("https://127.1/device", None),
            challenge("https://intranet/device", None),
            challenge("https://-bad.example.com/device", None),
            challenge("https://auth..example.com/device", None),
            challenge("https://auth.example.com:/device", None),
            challenge("https://auth.example.com:0/device", None),
        ];

        for item in &invalid {
            assert!(
                matches!(validate(item), Err(Error::Forbidden)),
                "expected Forbidden for {}",
                item.verification_url
            );
        }
    }

    #[test]
    fn rejects_invalid_display_codes() {
        let invalid = [
            challenge("https://issuer.example/device", Some("")),
            challenge("https://issuer.example/device", Some("bad code")),
            challenge("https://issuer.example/device", Some("bad/code")),
            challenge("https://issuer.example/device", Some(&"A".repeat(65))),
        ];

        for item in &invalid {
            assert!(matches!(validate(item), Err(Error::Forbidden)));
        }
    }
}
