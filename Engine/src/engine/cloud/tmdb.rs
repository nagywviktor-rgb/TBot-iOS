use super::bitrate::{movie_runtime_lookup_allowed, movie_title_from_iso_name};
use super::{jsv, Cloud};
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::Value;
use std::time::Duration;

const OFFLINE_COOLDOWN: i64 = 10 * 60 * 1000;
const FAILURE_WINDOW: i64 = 2 * 60 * 1000;
const FAILURES_TO_TRIP: u32 = 3;
const RUNTIME_TTL: i64 = 6 * 60 * 60 * 1000;
const RUNTIME_ENTRIES: usize = 500;
const MAX_TMDB_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub struct Runtimes(Mutex<IndexMap<String, (i64, f64)>>);

#[derive(Default)]
pub struct Breaker {
    state: Mutex<Option<(u32, i64, Option<i64>)>>,
}

impl Breaker {
    fn online(&self, now: i64) -> bool {
        let mut s = self.state.lock();
        match *s {
            Some((_, _, Some(tripped))) if now - tripped < OFFLINE_COOLDOWN => false,
            Some((_, _, Some(_))) => {
                *s = None;
                true
            }
            _ => true,
        }
    }
    fn failed(&self, now: i64) {
        let mut s = self.state.lock();
        let (mut count, last, mut tripped) = s.unwrap_or((0, 0, None));
        if s.is_none() || now - last > FAILURE_WINDOW {
            count = 0;
            tripped = None;
        }
        count += 1;
        if tripped.is_none() && count >= FAILURES_TO_TRIP {
            tripped = Some(now);
            crate::log::log(format!("[Circuit Breaker] Trip! Domain api.themoviedb.org is marked offline after {count} recent failures."));
        }
        *s = Some((count, now, tripped));
    }
    fn succeeded(&self) {
        let mut s = self.state.lock();
        if !matches!(*s, Some((_, _, Some(_)))) {
            *s = None;
        }
    }
}

fn pick_tmdb_result<'a>(results: &[&'a Value], title: &str, year: &str) -> Option<&'a Value> {
    static NON_WORD: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^a-z0-9\x{4e00}-\x{9fff}]").unwrap());
    let norm = |s: &str| NON_WORD.replace_all(&s.to_lowercase(), "").into_owned();
    let tn = norm(title);
    let mut best: Option<(&Value, f64, f64)> = None;
    for &it in results {
        let names: Vec<String> = ["title", "name", "original_title", "original_name"]
            .iter()
            .filter_map(|k| it.get(*k))
            .filter(|v| jsv::truthy(Some(v)))
            .map(|v| norm(&jsv::string(Some(v))))
            .collect();
        let ns = if names.contains(&tn) {
            3.0
        } else if names
            .iter()
            .any(|n| !n.is_empty() && (n.contains(&tn) || tn.contains(n.as_str())))
        {
            1.0
        } else {
            0.0
        };
        let date = jsv::string_if_truthy(jsv::first_truthy(&[
            it.get("release_date"),
            it.get("first_air_date"),
        ]));
        let iy: String = date.chars().take(4).collect();
        let ys = if !year.is_empty() && iy == year {
            2.0
        } else {
            0.0
        };
        let pop = jsv::number(it.get("popularity"));
        let score = ns * 3.0
            + ys
            + if jsv::truthy(it.get("popularity")) {
                pop / 1000.0
            } else {
                0.0
            };
        if best.is_none_or(|(_, top, _)| score > top) {
            best = Some((it, score, ns));
        }
    }
    best.filter(|(_, _, names)| *names > 0.0)
        .map(|(it, _, _)| it)
}

impl Cloud {
    async fn tmdb_get(&self, path: &str, params: &[(&str, String)]) -> Option<Value> {
        let token = (self.setup.tmdb_token)();
        if token.is_empty() || !self.tmdb.online(self.now()) {
            return None;
        }
        let mut url = url::Url::parse(&format!("https://api.themoviedb.org/3{path}")).ok()?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("language", "en-US");
            for (k, v) in params {
                q.append_pair(k, v);
            }
        }
        if let Some(base) = &self.setup.base {
            url = url::Url::parse(&format!(
                "{}/api.themoviedb.org{}?{}",
                base.trim_end_matches('/'),
                url.path(),
                url.query().unwrap_or("")
            ))
            .ok()?;
        }
        let client = (self.setup.client_for)(url.clone()).await.ok()?;
        let result = client
            .get(url)
            .bearer_auth(token)
            .timeout(Duration::from_millis(8000))
            .send()
            .await;
        let response = match result {
            Ok(r) => r,

            Err(e) if e.is_timeout() => return None,
            Err(_) => {
                self.tmdb.failed(self.now());
                return None;
            }
        };
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            if status >= 500 {
                self.tmdb.failed(self.now());
            }
            return None;
        }
        let bytes = match super::http::read_capped(response, MAX_TMDB_RESPONSE_BYTES, 8000).await {
            Ok(bytes) => bytes,

            Err(e) if e.timed_out() => return None,
            Err(_) => {
                self.tmdb.failed(self.now());
                return None;
            }
        };
        let parsed = match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) => value,
            Err(_) => return None,
        };
        self.tmdb.succeeded();
        Some(parsed)
    }

    async fn resolve_tmdb(
        &self,
        title: &str,
        year: &str,
    ) -> Result<Option<(Value, String, String)>, ()> {
        static TRAILING_YEAR: Lazy<Regex> =
            Lazy::new(|| Regex::new(r"\s*\([0-9]{4}\)\s*$").unwrap());
        let clean = TRAILING_YEAR.replace(title, "").trim().to_string();
        if clean.is_empty() {
            return Ok(None);
        }
        let d = self
            .tmdb_get(
                "/search/multi",
                &[("query", clean.clone()), ("include_adult", "true".into())],
            )
            .await
            .ok_or(())?;
        let results: Vec<&Value> = d
            .get("results")
            .and_then(Value::as_array)
            .ok_or(())?
            .iter()
            .filter(|it| {
                matches!(
                    it.get("media_type").and_then(Value::as_str),
                    Some("movie" | "tv")
                )
            })
            .collect();
        let Some(best) = pick_tmdb_result(&results, &clean, year) else {
            return Ok(None);
        };
        let date = jsv::string_if_truthy(jsv::first_truthy(&[
            best.get("release_date"),
            best.get("first_air_date"),
        ]));
        Ok(Some((
            best.get("id").cloned().unwrap_or(Value::Null),
            jsv::string_or_empty(best.get("media_type")),
            date.chars().take(4).collect(),
        )))
    }

    async fn runtime_from_tmdb(&self, title: &str, year: &str) -> Option<f64> {
        let Some((id, kind, found_year)) = self.resolve_tmdb(title, year).await.ok()? else {
            return Some(0.0);
        };
        if kind != "movie" || found_year != year {
            return Some(0.0);
        }
        let d = self
            .tmdb_get(&format!("/movie/{}", jsv::string(Some(&id))), &[])
            .await?;
        let mins = jsv::int_or_zero(d.get("runtime"));
        Some(if (40..=240).contains(&mins) {
            (mins * 60) as f64
        } else {
            0.0
        })
    }

    pub async fn tmdb_runtime_seconds(&self, name: &str) -> f64 {
        if !movie_runtime_lookup_allowed(name) {
            return 0.0;
        }
        let (title, year) = movie_title_from_iso_name(name);
        if title.is_empty() || year.is_empty() {
            return 0.0;
        }
        let key = format!("{title}\n{year}");
        if let Some(&(at, secs)) = self.runtimes.0.lock().get(&key) {
            if self.now() - at < RUNTIME_TTL {
                return secs;
            }
        }
        let Some(secs) = self.runtime_from_tmdb(&title, &year).await else {
            return 0.0;
        };
        let mut runtimes = self.runtimes.0.lock();
        runtimes.shift_remove(&key);
        runtimes.insert(key, (self.now(), secs));
        while runtimes.len() > RUNTIME_ENTRIES {
            runtimes.shift_remove_index(0);
        }
        secs
    }
}
