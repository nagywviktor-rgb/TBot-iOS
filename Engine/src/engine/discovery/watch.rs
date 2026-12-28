use super::*;
use futures::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

const RECHECK: i64 = 6 * 60 * 60 * 1000;
const KEEP_FOR: i64 = 30 * DAY;
const CLOCK_SKEW: i64 = DAY;
const MAX_UPDATES: usize = 60;
const MAX_PER_CHECK: usize = 120;
const PARALLEL: usize = 2;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Episode {
    pub season: i64,
    pub episode: i64,
    pub air_date: String,
    pub finale: bool,
}

impl Episode {
    fn order(&self) -> (i64, i64) {
        (self.season, self.episode)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Season {
    pub number: i64,
    pub air_date: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Facts {
    pub release_date: String,
    pub digital_date: String,
    pub show_status: String,
    pub last_episode: Option<Episode>,
    pub next_episode: Option<Episode>,
    pub next_season: Option<Season>,
    pub checked_at: i64,
    pub checked_on: String,
    pub rating: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Update {
    pub id: String,
    pub key: String,
    pub media_type: String,
    pub title_id: i64,
    pub title: String,
    pub poster_path: Option<String>,
    pub kind: String,
    pub date: String,
    pub previous: String,
    pub season: i64,
    pub episode: i64,
    pub count: i64,
    pub at: i64,
    pub seen: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Change {
    pub kind: &'static str,
    pub date: String,
    pub previous: String,
    pub season: i64,
    pub episode: i64,
    pub count: i64,
}

fn family(kind: &str) -> &'static str {
    match kind {
        "date-set" | "date-moved" => "release",
        "released" | "digital" => "out",
        "season-announced" | "premiere-set" | "premiere-moved" => "season",
        "new-episodes" | "season-premiere" | "season-finale" => "episodes",
        _ => "status",
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    version: u8,
    titles: BTreeMap<String, Facts>,
    updates: Vec<Update>,
}

pub(super) struct Watch {
    file: Option<PathBuf>,
    state: Mutex<Option<Saved>>,
    check: tokio::sync::Mutex<()>,
}

impl Watch {
    pub(super) fn new(file: Option<PathBuf>) -> Self {
        Watch {
            file,
            state: Mutex::new(None),
            check: tokio::sync::Mutex::new(()),
        }
    }

    fn save_locked(&self, saved: &Saved) {
        if let Some(file) = &self.file {
            let text = serde_json::to_string(saved).unwrap_or_default() + "\n";
            let temp = PathBuf::from(format!("{}.{}.tmp", file.display(), std::process::id()));
            let written = (|| {
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&temp, text)?;
                std::fs::rename(&temp, file)
            })();
            if written.is_err() {
                let _ = std::fs::remove_file(&temp);
            }
        }
    }

    fn with<R>(&self, save: bool, work: impl FnOnce(&mut Saved) -> R) -> R {
        let mut state = self.state.lock();
        let saved = state.get_or_insert_with(|| {
            let parsed = self
                .file
                .as_ref()
                .and_then(|file| std::fs::read_to_string(file).ok())
                .and_then(|text| serde_json::from_str::<Saved>(&text).ok());
            parsed.filter(|saved| saved.version == 1).unwrap_or(Saved {
                version: 1,
                ..Default::default()
            })
        });
        let result = work(saved);
        if save {
            self.save_locked(saved);
        }
        result
    }

    fn forget(&self, key: &str) {
        let mut state = self.state.lock();
        let saved = state.get_or_insert_with(|| {
            let parsed = self
                .file
                .as_ref()
                .and_then(|file| std::fs::read_to_string(file).ok())
                .and_then(|text| serde_json::from_str::<Saved>(&text).ok());
            parsed.filter(|saved| saved.version == 1).unwrap_or(Saved {
                version: 1,
                ..Default::default()
            })
        });
        let removed_title = saved.titles.remove(key).is_some();
        let before_updates = saved.updates.len();
        saved.updates.retain(|u| u.key != key);
        if removed_title || saved.updates.len() != before_updates {
            self.save_locked(saved);
        }
    }
}

pub(super) fn detail_query(kind: &str) -> Map<String, Value> {
    let credits = if kind == "tv" {
        "aggregate_credits"
    } else {
        "credits"
    };
    params(&[(
        "append_to_response",
        json!(format!("{credits},recommendations,similar")),
    )])
}

fn episode_of(raw: &Value) -> Option<Episode> {
    let season = raw["season_number"].as_i64().filter(|n| *n > 0)?;
    let episode = raw["episode_number"].as_i64().filter(|n| *n > 0)?;
    Some(Episode {
        season,
        episode,
        air_date: valid_date(raw.get("air_date")),
        finale: raw["episode_type"] == "finale",
    })
}

pub(super) fn digital_date(dates: &Value) -> String {
    dates["results"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|country| {
            country["release_dates"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .filter(|release| release["type"].as_i64() == Some(4))
        .map(|release| valid_date(release.get("release_date")))
        .filter(|date| !date.is_empty())
        .min()
        .unwrap_or_default()
}

pub(super) fn tv_facts(id: i64, raw: &Value, today: &str) -> Facts {
    let show_status = match raw["status"].as_str().unwrap_or("") {
        "Ended" => "ended",
        "Canceled" => "canceled",
        "Returning Series" | "In Production" | "Planned" | "Pilot" => "returning",
        _ => "unknown",
    };
    let mut last = episode_of(&raw["last_episode_to_air"]);
    let mut next = episode_of(&raw["next_episode_to_air"]);

    if let Some(episode) = next
        .clone()
        .filter(|e| !e.air_date.is_empty() && e.air_date.as_str() <= today)
    {
        if last.as_ref().is_none_or(|l| l.order() < episode.order()) {
            last = Some(episode);
        }
        next = None;
    }
    let next_season = super::series::announced_season(id, raw, today)
        .filter(|season| last.as_ref().is_none_or(|l| season.number > l.season));
    Facts {
        release_date: valid_date(raw.get("first_air_date")),
        show_status: show_status.into(),
        last_episode: last,
        next_episode: next,
        next_season,
        ..Default::default()
    }
}

pub(super) fn changes(kind: &str, before: &Facts, after: &Facts, today: &str) -> Vec<Change> {
    let mut out = Vec::new();
    let future = |date: &str| !date.is_empty() && date > today;
    let reached = |date: &str| !date.is_empty() && date <= today;
    let change = |kind: &'static str| Change {
        kind,
        ..Default::default()
    };
    let (old, new) = (before.release_date.as_str(), after.release_date.as_str());

    let unpremiered_tv =
        kind == "tv" && before.last_episode.is_none() && after.last_episode.is_none();
    if kind == "movie" || unpremiered_tv {
        if old.is_empty() && future(new) {
            out.push(Change {
                date: new.into(),
                ..change("date-set")
            });
        } else if !old.is_empty()
            && !new.is_empty()
            && old != new
            && (future(old) || future(new))
            && !reached(new)
        {
            out.push(Change {
                date: new.into(),
                previous: old.into(),
                ..change("date-moved")
            });
        }
    }
    if kind == "movie" {
        let month_ago = days_before(today, 30);
        let recent = |date: &str| reached(date) && date >= month_ago.as_str();
        let was_reached = |date: &str| !date.is_empty() && date <= before.checked_on.as_str();
        if recent(&after.digital_date) && !was_reached(&before.digital_date) {
            out.push(Change {
                date: after.digital_date.clone(),
                ..change("digital")
            });
        } else if recent(new) && !was_reached(old) {
            out.push(Change {
                date: new.into(),
                ..change("released")
            });
        }
        return out;
    }
    match (&before.next_season, &after.next_season) {
        (old, Some(season)) if old.as_ref().is_none_or(|o| o.number < season.number) => {
            if !(unpremiered_tv && season.number == 1) {
                out.push(Change {
                    date: season.air_date.clone(),
                    season: season.number,
                    ..change("season-announced")
                });
            }
        }
        (Some(old), Some(season))
            if old.number == season.number
                && old.air_date != season.air_date
                && future(&season.air_date) =>
        {
            if !(unpremiered_tv && season.number == 1) {
                let kind = if old.air_date.is_empty() {
                    "premiere-set"
                } else {
                    "premiere-moved"
                };
                out.push(Change {
                    date: season.air_date.clone(),
                    previous: old.air_date.clone(),
                    season: season.number,
                    ..change(kind)
                });
            }
        }
        _ => {}
    }
    if let Some(last) = after.last_episode.as_ref().filter(|last| {
        before
            .last_episode
            .as_ref()
            .is_none_or(|b| b.order() < last.order())
    }) {
        let previous = before.last_episode.as_ref();
        let count = match previous {
            Some(b) if b.season == last.season => last.episode - b.episode,
            _ => last.episode,
        };
        let kind = if last.finale {
            "season-finale"
        } else if last.episode == 1 {
            "season-premiere"
        } else {
            "new-episodes"
        };
        out.push(Change {
            date: last.air_date.clone(),
            season: last.season,
            episode: last.episode,
            count: count.max(1),
            ..change(kind)
        });
    }
    if before.show_status == "returning"
        && matches!(after.show_status.as_str(), "ended" | "canceled")
    {
        out.push(change(if after.show_status == "ended" {
            "ended"
        } else {
            "canceled"
        }));
    }
    out
}

fn record(updates: &mut Vec<Update>, title: &Title, found: Vec<Change>, at: i64) {
    let key = key_of(title);
    for change in found {
        let group = family(change.kind);
        let mut update = Update {
            id: format!("{key}:{group}:{at}"),
            key: key.clone(),
            media_type: s(title, "mediaType").into(),
            title_id: title.get("id").and_then(Value::as_i64).unwrap_or(0),
            title: s(title, "title").into(),
            poster_path: title
                .get("posterPath")
                .and_then(Value::as_str)
                .map(str::to_string),
            kind: change.kind.into(),
            date: change.date,
            previous: change.previous,
            season: change.season,
            episode: change.episode,
            count: change.count,
            at,
            seen: false,
        };
        if let Some(at) = updates
            .iter()
            .position(|u| !u.seen && u.key == key && family(&u.kind) == group)
        {
            let old = updates.remove(at);
            if group == "release" {
                if old.kind == "date-set" {
                    update.kind = old.kind.clone();
                    update.previous = String::new();
                } else if !old.previous.is_empty() {
                    update.previous = old.previous.clone();
                }
            }
            if group == "season" && update.season == old.season {
                if matches!(old.kind.as_str(), "season-announced" | "premiere-set") {
                    update.kind = old.kind.clone();
                    update.previous = String::new();
                } else if !old.previous.is_empty() {
                    update.previous = old.previous.clone();
                }
            }
            if matches!(update.kind.as_str(), "date-moved" | "premiere-moved")
                && update.previous == update.date
            {
                continue;
            }
            if group == "episodes"
                && update.kind != "season-premiere"
                && old.season == update.season
            {
                update.count += old.count;
            }
        }
        updates.push(update);
    }
}

fn within_keep_window(at: i64, now: i64) -> bool {
    (-CLOCK_SKEW..KEEP_FOR).contains(&now.saturating_sub(at))
}

fn prune(saved: &mut Saved, liked: &HashSet<String>, now: i64) {
    saved.titles.retain(|key, _| liked.contains(key));
    saved
        .updates
        .retain(|u| liked.contains(&u.key) && within_keep_window(u.at, now));
    saved
        .updates
        .sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.id.cmp(&b.id)));
    saved.updates.truncate(MAX_UPDATES);
}

fn reply(saved: &Saved, liked: &HashSet<String>, now: i64, extra: Value) -> Value {
    let updates: Vec<&Update> = saved
        .updates
        .iter()
        .filter(|u| liked.contains(&u.key) && within_keep_window(u.at, now))
        .collect();
    let facts: BTreeMap<&String, &Facts> = saved
        .titles
        .iter()
        .filter(|(key, _)| liked.contains(*key))
        .collect();
    let mut value = json!({
        "updates": updates,
        "unseen": updates.iter().filter(|u| !u.seen).count(),
        "facts": facts,
        "checkedAt": facts.values().map(|f| f.checked_at).max(),
    });
    if let (Some(value), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
        value.extend(extra.clone());
    }
    value
}

impl Service {
    pub(super) fn with_watch_file(mut service: Arc<Self>, file: PathBuf) -> Arc<Self> {
        if let Some(inner) = Arc::get_mut(&mut service) {
            inner.watch = Watch::new(Some(file));
        }
        service
    }

    pub fn like_updates(&self) -> Result<Value, Failure> {
        let liked = self.store.keys()?;
        let now = self.now_ms();
        Ok(self
            .watch
            .with(false, |saved| reply(saved, &liked, now, json!({}))))
    }

    pub fn mark_like_updates(&self, body: &Value) -> Result<Value, Failure> {
        let action = body["action"].as_str().unwrap_or("");
        if !matches!(action, "seen" | "dismiss") {
            return Err(Failure::new(400, "Unknown Likes update action."));
        }
        let all = body["all"] == true;
        let ids: HashSet<String> = match body["ids"].as_array() {
            Some(ids) if ids.len() <= MAX_UPDATES * 2 => ids
                .iter()
                .filter_map(|id| id.as_str().map(str::to_string))
                .collect(),
            None if all => HashSet::new(),
            _ => return Err(Failure::new(400, "Provide the updates to change.")),
        };
        let liked = self.store.keys()?;
        let now = self.now_ms();
        Ok(self.watch.with(true, |saved| {
            let chosen = |u: &Update| all || ids.contains(&u.id);
            if action == "seen" {
                saved
                    .updates
                    .iter_mut()
                    .filter(|u| chosen(u))
                    .for_each(|u| u.seen = true);
            } else {
                saved.updates.retain(|u| !chosen(u));
            }
            prune(saved, &liked, now);
            reply(saved, &liked, now, json!({}))
        }))
    }

    pub async fn check_like_updates(self: &Arc<Self>) -> Result<Value, Failure> {
        let _one = self.watch.check.lock().await;
        let likes = self.watchlist(self.store.list()?);
        let now = self.now_ms();
        let today = self.today();
        let soon = today_of((self.now)() + chrono::Duration::days(30));
        let year_ago = self.days_ago(365);
        let mut due: Vec<(Title, Option<Facts>)> = self.watch.with(false, |saved| {
            likes
                .iter()
                .filter_map(|title| {
                    let before = saved.titles.get(&key_of(title)).cloned();
                    let fresh = before
                        .as_ref()
                        .is_some_and(|f| (0..RECHECK).contains(&now.saturating_sub(f.checked_at)));
                    (!fresh).then(|| (title.clone(), before))
                })
                .collect()
        });
        due.sort_by_key(|(_, before)| before.as_ref().map_or(0, |f| f.checked_at));
        due.truncate(MAX_PER_CHECK);
        let looked = stream::iter(due)
            .map(|(title, before)| {
                let (this, today, soon, year_ago) =
                    (self.clone(), today.clone(), soon.clone(), year_ago.clone());
                async move {
                    let found = this
                        .title_facts(&title, before.as_ref(), &today, &soon, &year_ago)
                        .await;
                    (title, before, found)
                }
            })
            .buffer_unordered(PARALLEL)
            .collect::<Vec<_>>()
            .await;
        let failed = looked.iter().filter(|(_, _, found)| found.is_err()).count();
        let checked = looked.len() - failed;

        let liked = self.store.keys()?;
        let now = self.now_ms();
        Ok(self.watch.with(true, |saved| {
            for (title, before, found) in looked {
                let (Ok(mut facts), key) = (found, key_of(&title)) else {
                    continue;
                };
                if !liked.contains(&key) {
                    continue;
                }
                facts.checked_at = now;
                facts.checked_on = today.clone();
                if let Some(before) = before.filter(|_| saved.titles.contains_key(&key)) {
                    let kind = s(&title, "mediaType").to_string();
                    record(
                        &mut saved.updates,
                        &title,
                        changes(&kind, &before, &facts, &today),
                        now,
                    );
                }
                saved.titles.insert(key, facts);
            }
            prune(saved, &liked, now);
            reply(
                saved,
                &liked,
                now,
                json!({"checked": checked, "failed": failed}),
            )
        }))
    }

    async fn title_facts(
        self: &Arc<Self>,
        title: &Title,
        before: Option<&Facts>,
        today: &str,
        soon: &str,
        year_ago: &str,
    ) -> Result<Facts, Failure> {
        let kind = s(title, "mediaType");
        let id = title
            .get("id")
            .and_then(Value::as_i64)
            .filter(|id| *id > 0)
            .ok_or_else(|| Failure::new(400, "Invalid title."))?;

        let raw = self
            .get_mode(&format!("/{kind}/{id}"), detail_query(kind), RECHECK, true)
            .await?;

        if truthy(raw.get("stale")) || raw["id"] != id {
            return Err(Failure::new(503, "TMDB could not be reached."));
        }
        let rating = raw["vote_average"]
            .as_f64()
            .filter(|r| r.is_finite() && *r > 0.0)
            .map(|r| r.min(10.0));
        if kind == "tv" {
            return Ok(Facts {
                rating,
                ..tv_facts(id, &raw, today)
            });
        }
        let release_date = valid_date(raw.get("release_date"));
        let mut digital = before.map(|f| f.digital_date.clone()).unwrap_or_default();

        let digital_confirmed =
            before.is_some_and(|f| !f.digital_date.is_empty() && f.digital_date <= f.checked_on);
        let digital_arrived_unconfirmed =
            !digital_confirmed && !digital.is_empty() && digital.as_str() <= today;
        let around = !release_date.is_empty()
            && release_date.as_str() >= year_ago
            && release_date.as_str() <= soon;
        if (around || digital_arrived_unconfirmed) && !digital_confirmed {
            match self
                .get_mode(
                    &format!("/movie/{id}/release_dates"),
                    Map::new(),
                    RECHECK,
                    true,
                )
                .await
            {
                Ok(dates) if !truthy(dates.get("stale")) => {
                    digital = digital_date(&dates);
                }
                _ if digital_arrived_unconfirmed => {
                    return Err(Failure::new(503, "TMDB could not be reached."));
                }
                _ => {}
            }
        }
        Ok(Facts {
            release_date,
            digital_date: digital,
            rating,
            ..Default::default()
        })
    }

    pub(super) fn forget_watched(&self, key: &str) {
        self.watch.forget(key);
    }

    pub(super) fn checked_ratings(&self) -> std::collections::HashMap<String, f64> {
        self.watch.with(false, |saved| {
            saved
                .titles
                .iter()
                .filter_map(|(key, facts)| facts.rating.map(|rating| (key.clone(), rating)))
                .collect()
        })
    }
}

fn today_of(at: DateTime<Local>) -> String {
    today(at)
}

fn days_before(day: &str, days: i64) -> String {
    NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.checked_sub_signed(chrono::Duration::days(days)))
        .map(|d| d.to_string())
        .unwrap_or_default()
}
