//! Failed-login throttling per source address, plus a short memory of checked
//! credentials so a player's Range requests do not each cost a PBKDF2 run.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use hmac::Mac;
use tokio::time::Instant;

use crate::client::is_private;

/// Keyed digest of one username and password, bound to the current stored credentials.
pub(crate) type Digest = [u8; 32];

/// Rejected credentials remembered per address. A player that keeps retrying one stale
/// password reveals nothing new, so repeats of these are refused without counting again.
const REMEMBERED_REJECTIONS: usize = 8;

/// Limits of a [`Throttle`].
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// Failures after which the address has to wait.
    pub free_failures: u32,
    /// The first wait; it doubles with every further failure.
    pub first_delay: Duration,
    /// Longest wait.
    pub max_delay: Duration,
    /// Longest wait for a loopback or private address. Without `TRUSTED_PROXIES` that is
    /// probably a proxy in front of everybody.
    pub private_max_delay: Duration,
    /// How long verified credentials skip the password hash. Sliding.
    pub verified_ttl: Duration,
    /// Most addresses tracked at once.
    pub capacity: usize,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            free_failures: 5,
            first_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(15 * 60),
            private_max_delay: Duration::from_secs(60),
            verified_ttl: Duration::from_secs(5 * 60),
            capacity: 4096,
        }
    }
}

/// In-memory state; a restart forgets it.
pub struct Throttle {
    policy: Policy,
    /// `None` when the system had no entropy: nothing is remembered then.
    key: Option<[u8; 32]>,
    clients: Mutex<HashMap<Option<IpAddr>, Client>>,
}

struct Client {
    failures: u32,
    blocked_until: Option<Instant>,
    rejected: VecDeque<Digest>,
    verified: Option<(Digest, Instant)>,
    touched: Instant,
}

impl Throttle {
    /// Start empty.
    #[must_use]
    pub fn new(policy: Policy) -> Self {
        let mut key = [0; 32];
        let key = mt_auth::getrandom::fill(&mut key).is_ok().then_some(key);
        Self {
            policy,
            key,
            clients: Mutex::default(),
        }
    }

    /// `stored` is the password hash in force, so a password change forgets everything.
    pub(crate) fn digest(&self, stored: &str, username: &str, password: &str) -> Option<Digest> {
        let mut mac = mt_auth::keyed_mac(&self.key?);
        for part in [stored, username, password] {
            mac.update(&(part.len() as u64).to_le_bytes());
            mac.update(part.as_bytes());
        }
        Some(mac.finalize().into_bytes().into())
    }

    /// The remembered answer for these credentials from this address.
    pub(crate) fn recall(&self, address: Option<IpAddr>, digest: &Digest) -> Option<bool> {
        let now = Instant::now();
        let mut clients = self.lock();
        let client = clients.get_mut(&bucket(address))?;
        if let Some((verified, expires)) = &mut client.verified {
            if *expires > now && verified == digest {
                *expires = now + self.policy.verified_ttl;
                client.touched = now;
                return Some(true);
            }
        }
        client.rejected.contains(digest).then_some(false)
    }

    /// How long this address still has to wait.
    pub(crate) fn blocked(&self, address: Option<IpAddr>) -> Option<Duration> {
        let until = self.lock().get(&bucket(address))?.blocked_until?;
        until
            .checked_duration_since(Instant::now())
            .filter(|wait| !wait.is_zero())
    }

    pub(crate) fn succeeded(&self, address: Option<IpAddr>, digest: Option<Digest>) {
        let now = Instant::now();
        let mut clients = self.lock();
        let client = self.entry(&mut clients, bucket(address), now);
        client.failures = 0;
        client.blocked_until = None;
        client.rejected.clear();
        client.verified = digest.map(|digest| (digest, now + self.policy.verified_ttl));
    }

    /// Requests without a source address (the internal socket) are never counted.
    pub(crate) fn failed(&self, address: Option<IpAddr>, digest: Option<Digest>) {
        let Some(source) = address else {
            return;
        };
        let longest = if is_private(source) {
            self.policy.private_max_delay
        } else {
            self.policy.max_delay
        };
        let now = Instant::now();
        let mut clients = self.lock();
        let client = self.entry(&mut clients, bucket(address), now);
        client.failures = client.failures.saturating_add(1);
        if let Some(over) = client.failures.checked_sub(self.policy.free_failures) {
            let delay = 2u32
                .checked_pow(over)
                .and_then(|factor| self.policy.first_delay.checked_mul(factor))
                .map_or(longest, |delay| delay.min(longest));
            client.blocked_until = Some(now + delay);
        }
        if let Some(digest) = digest.filter(|digest| !client.rejected.contains(digest)) {
            client.rejected.truncate(REMEMBERED_REJECTIONS - 1);
            client.rejected.push_front(digest);
        }
    }

    fn entry<'a>(
        &self,
        clients: &'a mut HashMap<Option<IpAddr>, Client>,
        key: Option<IpAddr>,
        now: Instant,
    ) -> &'a mut Client {
        if !clients.contains_key(&key) && clients.len() >= self.policy.capacity {
            let idle = self.policy.max_delay * 2;
            clients.retain(|_, client| now.duration_since(client.touched) < idle);
            if clients.len() >= self.policy.capacity {
                let oldest = clients.iter().min_by_key(|(_, client)| client.touched);
                if let Some(oldest) = oldest.map(|(key, _)| *key) {
                    clients.remove(&oldest);
                }
            }
        }
        let client = clients.entry(key).or_insert_with(|| Client::new(now));
        if now.duration_since(client.touched) >= self.policy.max_delay * 2 {
            *client = Client::new(now);
        }
        client.touched = now;
        client
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<Option<IpAddr>, Client>> {
        self.clients.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Client {
    fn new(now: Instant) -> Self {
        Self {
            failures: 0,
            blocked_until: None,
            rejected: VecDeque::new(),
            verified: None,
            touched: now,
        }
    }
}

impl std::fmt::Debug for Throttle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Throttle")
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

/// One IPv6 customer usually holds a whole /64, so that is the unit that is counted.
fn bucket(address: Option<IpAddr>) -> Option<IpAddr> {
    address.map(|address| match address.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX))),
        v4 => v4,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> Option<IpAddr> {
        Some(text.parse().unwrap())
    }

    /// DIFF-096
    #[tokio::test(start_paused = true)]
    async fn the_wait_starts_at_the_fifth_failure_doubles_and_is_cleared_by_a_success() {
        let throttle = Throttle::new(Policy::default());
        let client = address("192.0.2.1");
        for _ in 0..4 {
            throttle.failed(client, None);
            assert_eq!(throttle.blocked(client), None);
        }
        for seconds in [1, 2, 4] {
            throttle.failed(client, None);
            assert_eq!(throttle.blocked(client), Some(Duration::from_secs(seconds)));
            assert_eq!(throttle.blocked(address("192.0.2.2")), None);
        }
        tokio::time::advance(Duration::from_secs(4)).await;
        assert_eq!(throttle.blocked(client), None);
        for (address, longest) in [(client, 900), (address("172.18.0.1"), 60)] {
            for _ in 0..40 {
                throttle.failed(address, None);
            }
            let wait = throttle.blocked(address);
            assert_eq!(wait, Some(Duration::from_secs(longest)));
        }
        throttle.succeeded(client, None);
        assert_eq!(throttle.blocked(client), None);
        throttle.failed(client, None);
        assert_eq!(throttle.blocked(client), None, "the count restarted");
    }

    #[tokio::test(start_paused = true)]
    async fn verified_credentials_are_remembered_per_address_and_expire() {
        let throttle = Throttle::new(Policy::default());
        let (here, there) = (address("192.0.2.1"), address("192.0.2.2"));
        let digest = throttle.digest("hash", "admin", "secret").unwrap();
        throttle.succeeded(here, Some(digest));
        assert_eq!(throttle.recall(here, &digest), Some(true));
        assert_eq!(throttle.recall(there, &digest), None);
        let rotated = throttle.digest("other hash", "admin", "secret").unwrap();
        assert_eq!(throttle.recall(here, &rotated), None);
        tokio::time::advance(Duration::from_secs(299)).await;
        assert_eq!(throttle.recall(here, &digest), Some(true), "sliding");
        tokio::time::advance(Duration::from_secs(301)).await;
        assert_eq!(throttle.recall(here, &digest), None);
    }

    #[test]
    fn a_digest_does_not_confuse_field_boundaries() {
        let throttle = Throttle::new(Policy::default());
        assert_ne!(
            throttle.digest("h", "ab", "c"),
            throttle.digest("h", "a", "bc")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn memory_is_bounded_and_the_oldest_address_goes_first() {
        let throttle = Throttle::new(Policy {
            capacity: 3,
            free_failures: 1,
            ..Policy::default()
        });
        for last in 1..=4 {
            throttle.failed(address(&format!("192.0.2.{last}")), None);
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        assert_eq!(throttle.lock().len(), 3);
        assert_eq!(throttle.blocked(address("192.0.2.1")), None);
        assert!(throttle.blocked(address("192.0.2.4")).is_some());
        for number in 0u8..20 {
            throttle.failed(address("192.0.2.4"), Some([number; 32]));
        }
        assert_eq!(
            throttle.lock()[&address("192.0.2.4")].rejected.len(),
            REMEMBERED_REJECTIONS
        );
    }

    #[test]
    fn an_ipv6_customer_is_one_client_and_mapped_ipv4_is_ipv4() {
        assert_eq!(
            bucket(address("2001:db8::1")),
            bucket(address("2001:db8::ffff"))
        );
        assert_ne!(
            bucket(address("2001:db8::1")),
            bucket(address("2001:db8:0:1::1"))
        );
        assert_eq!(bucket(address("::ffff:192.0.2.1")), address("192.0.2.1"));
    }
}
