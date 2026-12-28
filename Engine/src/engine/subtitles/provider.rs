use super::matching::{self, Candidate, Episode, Identity};
use super::{Failure, Http};
use serde_json::{json, Value};
use std::time::Duration;

const API: &str = "https://api.opensubtitles.com/api/v1";
const AGENT: &str = "TBot v1.0.1";
const SIGN_IN_LIFETIME_MS: i64 = 12 * 3600 * 1000;

#[derive(Clone, Default)]
pub struct Account {
    pub api_key: String,
    pub username: String,
    pub password: String,
}
impl Account {
    pub fn read(engine: &super::Shared) -> Self {
        let value = |key| super::super::credentials::value(engine, "opensubtitles", key);
        Self {
            api_key: value("apiKey"),
            username: value("username"),
            password: value("password"),
        }
    }
    fn revision(&self) -> String {
        super::digest(format!("{}\0{}\0{}", self.api_key, self.username, self.password).as_bytes())
    }
}

#[derive(Clone, Default)]
struct Session {
    revision: String,
    token: String,
    base: String,
    expires: i64,
}

#[derive(Default)]
pub struct Provider {
    session: tokio::sync::Mutex<Session>,
    next_request: tokio::sync::Mutex<Option<tokio::time::Instant>>,
}

impl Provider {
    async fn pace(&self) {
        let mut next = self.next_request.lock().await;
        if let Some(deadline) = *next {
            tokio::time::sleep_until(deadline).await;
        }
        *next = Some(tokio::time::Instant::now() + Duration::from_millis(250));
    }
    pub async fn verify(&self, http: &Http, account: &Account, now: i64) -> Result<(), Failure> {
        self.api(
            http,
            account,
            http::Method::GET,
            "/infos/languages",
            None,
            vec![],
            now,
        )
        .await
        .map(|_| ())
    }
    async fn api(
        &self,
        http: &Http,
        account: &Account,
        method: http::Method,
        path: &str,
        body: Option<Value>,
        query: Vec<(String, String)>,
        now: i64,
    ) -> Result<Value, Failure> {
        self.api_checked(http, account, method, path, body, query, now, &|| async {
            Ok(())
        })
        .await
    }

    async fn api_checked<F, Fut>(
        &self,
        http: &Http,
        account: &Account,
        method: http::Method,
        path: &str,
        body: Option<Value>,
        query: Vec<(String, String)>,
        now: i64,
        allowed: &F,
    ) -> Result<Value, Failure>
    where
        F: Fn() -> Fut + Send + Sync,
        Fut: std::future::Future<Output = Result<(), Failure>> + Send,
    {
        let mut renewed = false;
        loop {
            allowed().await?;
            let session = self.session(http, account, now).await?;
            let mut headers = vec![
                ("Api-Key", account.api_key.clone()),
                ("User-Agent", AGENT.into()),
            ];
            if !session.token.is_empty() {
                headers.push(("Authorization", format!("Bearer {}", session.token)));
            }
            self.pace().await;
            allowed().await?;
            let result = http
                .json(
                    method.clone(),
                    &format!("{}{path}", session.base),
                    headers,
                    body.clone(),
                    query.clone(),
                )
                .await;
            if result.as_ref().is_err_and(|e| e.state == "configuration") {
                {
                    let mut current = self.session.lock().await;

                    if current.token == session.token {
                        current.expires = 0;
                    }
                }

                if !session.token.is_empty() && !renewed {
                    renewed = true;
                    continue;
                }
            }
            return result;
        }
    }

    async fn session(&self, http: &Http, account: &Account, now: i64) -> Result<Session, Failure> {
        if account.api_key.is_empty() {
            return Err(Failure::new(
                "configuration",
                "Add an OpenSubtitles API key in Settings > Connections.",
                60,
            ));
        }
        let mut session = self.session.lock().await;
        if session.revision != account.revision() || session.expires <= now {
            session.token.clear();
            session.expires = 0;
            session.base = API.into();
            session.revision = account.revision();
            if !account.username.is_empty() {
                self.pace().await;
                let response = http
                    .json(
                        http::Method::POST,
                        &format!("{API}/login"),
                        vec![
                            ("Api-Key", account.api_key.clone()),
                            ("User-Agent", AGENT.into()),
                        ],
                        Some(json!({"username":account.username,"password":account.password})),
                        vec![],
                    )
                    .await?;
                session.token = response["token"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        Failure::new(
                            "configuration",
                            "OpenSubtitles sign-in failed. Check the saved account.",
                            300,
                        )
                    })?
                    .to_string();
                if let Some(host) = response["base_url"].as_str() {
                    let raw = if host.starts_with("https://") {
                        host.to_string()
                    } else {
                        format!("https://{host}")
                    };
                    let url = url::Url::parse(&raw).map_err(|_| {
                        Failure::new("configuration", "Invalid OpenSubtitles API host.", 300)
                    })?;
                    if url.scheme() != "https"
                        || !url.host_str().is_some_and(|h| {
                            h == "opensubtitles.com" || h.ends_with(".opensubtitles.com")
                        })
                        || !url.username().is_empty()
                        || url.password().is_some()
                        || url.port().is_some()
                    {
                        return Err(Failure::new(
                            "configuration",
                            "Invalid OpenSubtitles API host.",
                            300,
                        ));
                    }
                    session.base = format!("https://{}/api/v1", url.host_str().unwrap());
                }
            }
            session.expires = now + SIGN_IN_LIFETIME_MS;
        }
        Ok(session.clone())
    }

    pub async fn search(
        &self,
        http: &Http,
        account: &Account,
        id: &Identity,
        ep: Option<&Episode>,
        filename: &str,
        pack: &str,
        now: i64,
    ) -> Result<Vec<Candidate>, Failure> {
        self.search_checked(http, account, id, ep, filename, pack, now, || async {
            Ok(())
        })
        .await
    }

    pub async fn search_checked<F, Fut>(
        &self,
        http: &Http,
        account: &Account,
        id: &Identity,
        ep: Option<&Episode>,
        filename: &str,
        pack: &str,
        now: i64,
        allowed: F,
    ) -> Result<Vec<Candidate>, Failure>
    where
        F: Fn() -> Fut + Send + Sync,
        Fut: std::future::Future<Output = Result<(), Failure>> + Send,
    {
        allowed().await?;
        let mut target = id.clone();
        let mut query = search_query(&target, ep);
        let mut data = self
            .api_checked(
                http,
                account,
                http::Method::GET,
                "/subtitles",
                None,
                query.clone(),
                now,
                &allowed,
            )
            .await?;
        if !data["data"].is_array() {
            return Err(Failure::new(
                "retry",
                "OpenSubtitles returned an incomplete search response.",
                300,
            ));
        }
        if ep.is_none() && target.tmdb_id.is_none() && data["total_pages"].as_u64().unwrap_or(1) > 1
        {
            if let Some(movie) = matching::movie_id_from_results(&data, &target) {
                target.tmdb_id = Some(movie);
                target.media_type = "movie".into();
                query = search_query(&target, ep);
                crate::log::log(format!(
                    "[Subtitles] Refined {:?} ({:?}) to TMDB {movie} after a broad text search.",
                    target.title, target.year
                ));
                data = self
                    .api_checked(
                        http,
                        account,
                        http::Method::GET,
                        "/subtitles",
                        None,
                        query.clone(),
                        now,
                        &allowed,
                    )
                    .await?;
                if !data["data"].is_array() {
                    return Err(Failure::new(
                        "retry",
                        "OpenSubtitles returned an incomplete refined search response.",
                        300,
                    ));
                }
            }
        }

        let pages = data["total_pages"].as_u64().unwrap_or(1).min(10);
        let mut all = data;

        if pages > 1 {
            allowed().await?;
            let rest = futures::future::try_join_all((2..=pages).map(|page| {
                let mut q = query.clone();
                q.push(("page".into(), page.to_string()));
                q.sort();
                let allowed = &allowed;
                async move {
                    self.api_checked(
                        http,
                        account,
                        http::Method::GET,
                        "/subtitles",
                        None,
                        q,
                        now,
                        allowed,
                    )
                    .await
                }
            }))
            .await?;
            for next in rest {
                let rows = next["data"].as_array().ok_or_else(|| {
                    Failure::new("retry", "Subtitle search pagination was incomplete.", 300)
                })?;
                all["data"]
                    .as_array_mut()
                    .unwrap()
                    .extend(rows.iter().cloned());
            }
        }
        let candidates = matching::candidates_for_pack(&all, &target, ep, filename, pack);

        crate::log::log(format!(
            "[Subtitles] {:?}: {} valid release candidates of {} results from {pages} page(s).",
            target.title,
            candidates.len(),
            all["data"].as_array().map_or(0, Vec::len)
        ));
        Ok(candidates)
    }

    pub async fn download(
        &self,
        http: &Http,
        account: &Account,
        file_id: u64,
        now: i64,
    ) -> Result<String, Failure> {
        let data = self
            .api(
                http,
                account,
                http::Method::POST,
                "/download",
                Some(json!({"file_id":file_id,"sub_format":"srt"})),
                vec![],
                now,
            )
            .await?;
        let link = data["link"].as_str().ok_or_else(|| {
            Failure::new(
                "quota",
                "OpenSubtitles did not supply a download. Check the account allowance.",
                24 * 3600,
            )
        })?;
        let url = url::Url::parse(link)
            .map_err(|_| Failure::new("retry", "Invalid subtitle download link.", 300))?;
        if url.scheme() != "https"
            || !url
                .host_str()
                .is_some_and(|h| h == "opensubtitles.com" || h.ends_with(".opensubtitles.com"))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            return Err(Failure::new(
                "retry",
                "Unrecognized subtitle download host.",
                300,
            ));
        }
        let bytes = http.bytes(link).await?;
        matching::validate_srt(&bytes).map_err(|e| Failure::new("needs_review", &e, 0))
    }
}

fn search_query(id: &Identity, ep: Option<&Episode>) -> Vec<(String, String)> {
    let mut query = vec![
        ("languages".into(), "en".into()),
        ("ai_translated".into(), "exclude".into()),
        ("machine_translated".into(), "exclude".into()),
        ("foreign_parts_only".into(), "exclude".into()),
    ];
    if let Some(ep) = ep {
        if let Some(n) = id.tmdb_id {
            query.push(("parent_tmdb_id".into(), n.to_string()));
        } else {
            query.push(("query".into(), id.title.clone()));
        }
        query.extend([
            ("season_number".into(), ep.season.to_string()),
            ("episode_number".into(), ep.episode.to_string()),
            ("type".into(), "episode".into()),
        ]);
    } else {
        if let Some(n) = id.tmdb_id {
            query.push(("tmdb_id".into(), n.to_string()));
        } else {
            query.push(("query".into(), id.title.clone()));
            if let Some(year) = id.year {
                query.push(("year".into(), year.to_string()));
            }
        }
        query.push(("type".into(), "movie".into()));
    }
    query.sort();
    query
}
