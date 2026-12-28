use once_cell::sync::Lazy;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const OFFLINE_COOLDOWN: Duration = Duration::from_secs(10 * 60);
const FAILURE_WINDOW: Duration = Duration::from_secs(2 * 60);
const FAILURES_TO_TRIP: u32 = 3;

struct DomainEntry {
    count: u32,
    last_failure: Instant,
    tripped_at: Option<Instant>,
}

#[derive(Default)]
struct Domains(HashMap<String, DomainEntry>);

static DOMAINS: Lazy<Mutex<Domains>> = Lazy::new(Default::default);

fn breaker_domain(url_or_domain: &str) -> String {
    if url_or_domain.starts_with("http") {
        if let Some(host) = url::Url::parse(url_or_domain)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
        {
            return host;
        }
    }
    url_or_domain.to_string()
}

tokio::task_local! {
    static WARM_UP: ();
}

pub async fn warm_up<F: std::future::Future>(work: F) -> F::Output {
    WARM_UP.scope((), work).await
}

pub fn warming() -> bool {
    WARM_UP.try_with(|_| ()).is_ok()
}

pub fn domain_online(url_or_domain: &str) -> bool {
    DOMAINS
        .lock()
        .online_at(&breaker_domain(url_or_domain), Instant::now())
}

pub fn mark_domain_failed(url_or_domain: &str) {
    if warming() {
        return;
    }
    DOMAINS
        .lock()
        .failed_at(breaker_domain(url_or_domain), Instant::now());
}

impl Domains {
    fn online_at(&mut self, domain: &str, now: Instant) -> bool {
        let Some(tripped) = self.0.get(domain).and_then(|e| e.tripped_at) else {
            return true;
        };
        if now.duration_since(tripped) < OFFLINE_COOLDOWN {
            return false;
        }
        self.0.remove(domain);
        true
    }

    fn failed_at(&mut self, domain: String, now: Instant) {
        let map = &mut self.0;
        let reset = map
            .get(&domain)
            .map(|e| now.duration_since(e.last_failure) > FAILURE_WINDOW)
            .unwrap_or(true);
        if reset {
            map.insert(
                domain.clone(),
                DomainEntry {
                    count: 0,
                    last_failure: now,
                    tripped_at: None,
                },
            );
        }
        let entry = map.get_mut(&domain).expect("entry");
        entry.count += 1;
        entry.last_failure = now;
        if entry.tripped_at.is_none() && entry.count >= FAILURES_TO_TRIP {
            entry.tripped_at = Some(now);
            crate::log::log(format!("[Circuit Breaker] Trip! Domain {domain} is marked offline after {} recent failures.", entry.count));
        }
    }
}

pub mod tmdb {
    use super::*;

    pub const HARD_FAILURES_TO_TRIP: u32 = 3;
    pub const TIMEOUT_FAILURES_TO_TRIP: u32 = 4;
    pub const TIMEOUT_MIN_STREAK: Duration = Duration::from_secs(8);
    pub const FAILURE_WINDOW: Duration = Duration::from_secs(2 * 60);
    pub const OPEN_INITIAL: Duration = Duration::from_secs(30);
    pub const OPEN_MAX: Duration = Duration::from_secs(10 * 60);

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Kind {
        Hard,
        Timeout,
    }

    #[derive(Default)]
    struct State {
        hard: u32,
        timeouts: u32,
        first_failure: Option<Instant>,
        last_failure: Option<Instant>,
        opened_at: Option<Instant>,
        open_for: Duration,
        consecutive_trips: u32,
        half_open: bool,
    }

    static STATE: Lazy<Mutex<State>> = Lazy::new(|| Mutex::new(State::default()));

    pub fn classify(error: &reqwest::Error) -> Option<Kind> {
        if error.is_timeout() {
            return Some(Kind::Timeout);
        }
        match error.status() {
            Some(status) if status.as_u16() >= 500 => Some(Kind::Hard),
            Some(_) => None,
            None => Some(Kind::Hard),
        }
    }

    pub fn is_open() -> bool {
        STATE.lock().is_open_at(Instant::now())
    }

    pub fn online() -> bool {
        STATE.lock().online_at(Instant::now())
    }

    pub fn failed(kind: Option<Kind>) -> bool {
        let Some(kind) = kind.filter(|_| !warming()) else {
            return false;
        };
        STATE.lock().failed_at(kind, Instant::now())
    }

    pub fn succeeded() {
        *STATE.lock() = State::default();
    }

    impl State {
        fn is_open_at(&self, now: Instant) -> bool {
            self.opened_at
                .map(|at| now.duration_since(at) < self.open_for)
                .unwrap_or(false)
        }

        fn online_at(&mut self, now: Instant) -> bool {
            let Some(opened) = self.opened_at else {
                return true;
            };
            if now.duration_since(opened) < self.open_for {
                return false;
            }
            self.opened_at = None;
            self.half_open = true;
            self.hard = 0;
            self.timeouts = 0;
            self.first_failure = None;
            true
        }

        fn failed_at(&mut self, kind: Kind, now: Instant) -> bool {
            if self
                .last_failure
                .map(|at| now.duration_since(at) > FAILURE_WINDOW)
                .unwrap_or(false)
            {
                self.hard = 0;
                self.timeouts = 0;
                self.first_failure = None;
            }
            let first = *self.first_failure.get_or_insert(now);
            self.last_failure = Some(now);
            match kind {
                Kind::Hard => self.hard += 1,
                Kind::Timeout => self.timeouts += 1,
            }
            if self.opened_at.is_some() {
                return false;
            }
            let streak = now.duration_since(first);
            let total = self.hard + self.timeouts;
            let trip = self.half_open
                || self.hard >= HARD_FAILURES_TO_TRIP
                || (total >= TIMEOUT_FAILURES_TO_TRIP && streak >= TIMEOUT_MIN_STREAK);
            if !trip {
                return false;
            }
            self.consecutive_trips += 1;
            let factor = 2u32.saturating_pow(self.consecutive_trips - 1);
            self.open_for = OPEN_INITIAL.saturating_mul(factor).min(OPEN_MAX);
            self.opened_at = Some(now);
            self.half_open = false;
            crate::log::log(format!(
                "[Database Circuit Breaker] Trip! TMDb marked offline for {}s (trip #{}, last failure: {:?}).",
                self.open_for.as_secs(),
                self.consecutive_trips,
                kind
            ));
            true
        }
    }
}
