//! TMDB failures are scoped to the service that observed them. A credentials
//! change retires active probes, including completions that arrive afterwards.
use super::Shared;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

tokio::task_local! { static WARM_UP: (); }

pub async fn warm_up<F: std::future::Future>(work: F) -> F::Output {
    WARM_UP.scope((), work).await
}
pub fn warming() -> bool {
    WARM_UP.try_with(|_| ()).is_ok()
}

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
pub enum Scope {
    Suggestions,
    Identity,
    Translation,
    Discovery,
}

#[derive(Clone, Copy, Debug)]
pub enum Outcome {
    Success,
    Timeout,
    Hard,
    RateLimited(Duration),
    Neutral,
}

#[derive(Default)]
struct State {
    credentials: u64,
    generation: u64,
    first: Option<Instant>,
    hard: u32,
    timeouts: u32,
    cooldown: Duration,
    blocked_until: Option<Instant>,
    probing: bool,
    rate_until: Option<Instant>,
}

impl State {
    fn blocked(&self, now: Instant) -> bool {
        self.probing
            || self.blocked_until.is_some_and(|until| until > now)
            || self.rate_until.is_some_and(|until| until > now)
    }

    fn admit(&mut self, now: Instant) -> Option<(u64, bool)> {
        if self.blocked(now) {
            return None;
        }
        let probe = self.blocked_until.is_some();
        if probe && warming() {
            return None;
        }
        self.probing = probe;
        Some((self.generation, probe))
    }

    fn reset(&mut self) {
        *self = Self {
            credentials: self.credentials.wrapping_add(1),
            generation: self.generation.wrapping_add(1),
            rate_until: self.rate_until,
            ..Self::default()
        };
    }

    fn record(&mut self, generation: u64, probe: bool, outcome: Outcome, now: Instant) {
        if self.generation != generation {
            return;
        }
        if probe {
            self.probing = false;
        }
        match outcome {
            Outcome::Neutral => return,
            Outcome::RateLimited(delay) => {
                let until = now + delay.min(Duration::from_secs(365 * 86400));
                self.rate_until = Some(self.rate_until.map_or(until, |t| t.max(until)));
                return;
            }
            Outcome::Success => {
                // Other simultaneous requests remain valid until a trip/reset.
                self.first = None;
                self.hard = 0;
                self.timeouts = 0;
                self.cooldown = Duration::ZERO;
                self.blocked_until = None;
                return;
            }
            _ if warming() => return,
            _ => {}
        }
        if self
            .first
            .is_some_and(|first| now.duration_since(first) > Duration::from_secs(120))
        {
            self.first = None;
            self.hard = 0;
            self.timeouts = 0;
        }
        let first = *self.first.get_or_insert(now);
        if matches!(outcome, Outcome::Timeout) {
            self.timeouts += 1;
        } else {
            self.hard += 1;
        }
        if probe
            || self.hard >= 3
            || (self.hard + self.timeouts >= 4
                && now.duration_since(first) >= Duration::from_secs(8))
        {
            self.cooldown =
                (self.cooldown * 2).clamp(Duration::from_secs(30), Duration::from_secs(600));
            self.blocked_until = Some(now + self.cooldown);
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

#[derive(Default)]
struct Breakers(Mutex<HashMap<Scope, State>>);

pub fn reset(engine: &Shared) {
    if let Some(states) = engine.existing_ext::<Breakers>() {
        for state in states.0.lock().values_mut() {
            state.reset();
        }
    }
}

pub fn available(engine: &Shared, scope: Scope) -> bool {
    engine.existing_ext::<Breakers>().is_none_or(|states| {
        states
            .0
            .lock()
            .get(&scope)
            .is_none_or(|s| !s.blocked(Instant::now()))
    })
}

pub struct Permit {
    owner: Arc<Breakers>,
    scope: Scope,
    credentials: u64,
    generation: u64,
    probe: bool,
}

pub fn begin(engine: &Shared, scope: Scope) -> Option<Permit> {
    let owner = engine.ext(Breakers::default);
    let (credentials, generation, probe) = {
        let mut states = owner.0.lock();
        let state = states.entry(scope).or_default();
        let (generation, probe) = state.admit(Instant::now())?;
        (state.credentials, generation, probe)
    };
    Some(Permit {
        owner,
        scope,
        credentials,
        generation,
        probe,
    })
}

impl Permit {
    pub fn finish(mut self, outcome: Outcome) -> bool {
        let mut states = self.owner.0.lock();
        let state = states.entry(self.scope).or_default();
        // A circuit trip retires failure counters, not usable concurrent responses.
        // Preserve server backoff even if another request tripped the circuit first.
        let current = self.credentials == state.credentials;
        if current {
            if self.generation != state.generation && matches!(outcome, Outcome::RateLimited(_)) {
                state.record(state.generation, false, outcome, Instant::now());
            } else {
                state.record(self.generation, self.probe, outcome, Instant::now());
            }
        }
        self.probe = false;
        current
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        // Dropping a cancelled recovery request releases the single trial slot.
        if self.probe {
            self.owner.0.lock().entry(self.scope).or_default().record(
                self.generation,
                true,
                Outcome::Neutral,
                Instant::now(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn trip_keeps_valid_responses_and_rate_limits_but_retires_old_credentials() {
        use crate::engine::fixture;
        let engine = fixture::engine().await;
        let permit = || begin(&engine, Scope::Identity).unwrap();
        let success = permit();
        let rate = permit();
        let stale = permit();
        for _ in 0..3 {
            assert!(permit().finish(Outcome::Hard));
        }
        assert!(!available(&engine, Scope::Identity));
        assert!(success.finish(Outcome::Success));
        assert!(!available(&engine, Scope::Identity));
        assert!(rate.finish(Outcome::RateLimited(Duration::from_secs(60))));
        reset(&engine);
        assert!(!stale.finish(Outcome::Success));
        assert!(!available(&engine, Scope::Identity));
        assert!(available(&engine, Scope::Discovery));
        fixture::close(engine).await;
    }

    #[test]
    fn consecutive_failures_one_probe_token_reset_and_rate_limits() {
        let mut s = State::default();
        let now = Instant::now();
        let at = |n| now + Duration::from_secs(n);
        for t in [0, 110, 220] {
            s.record(0, false, Outcome::Hard, at(t));
        }
        assert!(!s.blocked(at(220)));
        s.record(0, false, Outcome::Hard, at(221));
        s.record(0, false, Outcome::Success, at(222));
        for t in [223, 224, 225] {
            s.record(0, false, Outcome::Hard, at(t));
        }
        assert!(s.blocked(at(226)));
        let (gen, probe) = s.admit(at(255)).unwrap();
        assert!(probe && s.admit(at(256)).is_none());
        s.record(gen, probe, Outcome::Neutral, at(257));
        assert!(s.admit(at(257)).unwrap().1);
        s.record(gen, true, Outcome::Success, at(258));
        assert!(!s.admit(at(258)).unwrap().1);
        s.record(
            gen,
            false,
            Outcome::RateLimited(Duration::from_secs(90)),
            at(259),
        );
        s.reset();
        for _ in 0..3 {
            s.record(gen, false, Outcome::Hard, at(348));
        }
        assert!(s.blocked(at(348)) && !s.blocked(at(349)));
        assert_eq!(s.hard, 0);
    }
}
