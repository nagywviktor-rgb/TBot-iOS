use super::*;
use crate::engine::subtitles::Identity;
use serde_json::json;

pub(crate) struct Chosen {
    pub identity: Identity,
    pub poster: Option<String>,
}
impl Chosen {
    fn read(raw: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(raw).ok()?;
        let identity = Identity::from_value(Some(&value));
        identity.tmdb_id.filter(|_| !identity.title.is_empty())?;
        Some(Self {
            poster: poster_path(Some(&value)),
            identity,
        })
    }
    pub fn answer(&self) -> Option<Value> {
        let poster = self.poster.as_ref()?;
        let id = self.identity.tmdb_id?;
        Some(
            json!({"posterPath":poster,"title":self.identity.title,"year":self.identity.year.map(|year|year.to_string()),"mediaType":self.identity.media_type,"id":id}),
        )
    }
}
pub(crate) fn poster_path(value: Option<&Value>) -> Option<String> {
    value?
        .get("posterPath")?
        .as_str()
        .filter(|path| crate::re!(r"^/[a-zA-Z0-9_-]+\.(?:jpg|jpeg|png|webp)$").is_match(path))
        .map(str::to_owned)
}

pub(crate) struct Pending {
    pub id: String,
    pub hash: String,
    pub parent: String,
    pub name: String,
    pub before_ids: Vec<String>,
}
impl Cache {
    pub async fn remember(
        &self,
        account: &str,
        id: &str,
        hash: &str,
        parent: &str,
        name: &str,
        before_ids: Vec<String>,
        identity: Option<&Value>,
    ) -> Result<(), String> {
        let poster = poster_path(identity);
        let identity = Identity::from_value(identity);
        if identity.tmdb_id.is_none() || identity.title.is_empty() {
            return Ok(());
        }
        let mut stored = serde_json::to_value(&identity).map_err(|e| e.to_string())?;
        if let Some(poster) = poster {
            stored["posterPath"] = json!(poster);
        }
        let (account, id, hash, parent, name) = (
            account.to_owned(),
            id.to_owned(),
            hash.to_owned(),
            parent.to_owned(),
            name.to_owned(),
        );
        self.run(move |c| {
            let tx = c.transaction()?;
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM saves WHERE account=?1",
                [&account],
                |r| r.get(0),
            )?;
            if count >= 4096 {
                return Err(rusqlite::Error::InvalidQuery);
            }

            if !hash.is_empty() {
                tx.execute(
                    "DELETE FROM saves WHERE account=?1 AND hash=?2",
                    params![account, hash],
                )?;
            }
            tx.execute(
                "INSERT OR IGNORE INTO saves VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![
                    id,
                    account,
                    hash,
                    parent,
                    name,
                    json!(before_ids).to_string(),
                    stored.to_string()
                ],
            )?;
            tx.commit()
        })
        .await
    }
    pub async fn pending(&self, account: &str) -> Result<Vec<Pending>, String> {
        let account = account.to_owned();
        self.run(move |c| {
            c.prepare("SELECT id,hash,parent,name,before_ids FROM saves WHERE account=?1")?
                .query_map([account], |r| {
                    let raw: String = r.get(4)?;
                    Ok(Pending {
                        id: r.get(0)?,
                        hash: r.get(1)?,
                        parent: r.get(2)?,
                        name: r.get(3)?,
                        before_ids: serde_json::from_str(&raw)
                            .map_err(|_| rusqlite::Error::InvalidQuery)?,
                    })
                })?
                .collect()
        })
        .await
    }
    pub async fn bind(
        &self,
        account: &str,
        ticket: i64,
        receipt: &str,
        item: &str,
        name: &str,
        parent: &str,
    ) -> Result<(), String> {
        let (account, receipt, item, name, parent) = (
            account.to_owned(),
            receipt.to_owned(),
            item.to_owned(),
            name.to_owned(),
            parent.to_owned(),
        );
        self.run(move |c|{
            let tx=c.transaction()?;
            let applied:i64=tx.query_row("SELECT applied FROM accounts WHERE account=?1",[&account],|r|r.get(0))?;
            if applied!=ticket {return Ok(());}
            let save:Option<(String,String)>=tx.query_row("SELECT before_ids,identity FROM saves WHERE id=?1 AND account=?2 AND parent=?3",params![receipt,account,parent],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            let Some((before,raw))=save else {return Ok(())};
            let before:Vec<String>=serde_json::from_str(&before).map_err(|_|rusqlite::Error::InvalidQuery)?;
            if before.contains(&item) {return Ok(());}
            let revision:Option<String>=tx.query_row("SELECT revision FROM items WHERE account=?1 AND item=?2 AND name=?3 AND parent=?4",params![account,item,name,parent],|r|r.get(0)).optional()?;
            let Some(revision)=revision else {return Ok(())};
            let identity=Identity::from_value(serde_json::from_str::<Value>(&raw).ok().as_ref());
            let Some(id)=identity.tmdb_id else {return Err(rusqlite::Error::InvalidQuery)};
            let identity_key = format!("{}/{id}", identity.media_type);
            tx.execute("INSERT OR IGNORE INTO selections VALUES(?1,?2,?3,?4,?5)",params![account,item,revision,&identity_key,raw])?;
            tx.execute("DELETE FROM saves WHERE id=?1 AND account=?2",params![receipt,account])?;

            let count: i64 = tx.query_row("SELECT COUNT(*) FROM selections WHERE account=?1 AND item=?2 AND revision=?3", params![account, item, revision], |r| r.get(0))?;
            if count == 1 {
                tx.execute("UPDATE items SET poster=NULL,previous=NULL WHERE account=?1 AND item=?2 AND revision=?3 AND poster IS NOT NULL AND poster!=?4", params![account, item, revision, identity_key])?;
                prune(&tx)?;
            }
            tx.commit()
        }).await
    }
    pub async fn selection(&self, lease: &Lease) -> Result<Option<Identity>, String> {
        Ok(self.chosen(lease).await?.map(|chosen| chosen.identity))
    }
    pub async fn chosen(&self, lease: &Lease) -> Result<Option<Chosen>, String> {
        let lease = lease.clone();
        self.run(move |c|{
            let rows:Vec<String>=c.prepare("SELECT identity FROM selections WHERE account=?1 AND item=?2 AND revision=?3 AND EXISTS(SELECT 1 FROM items WHERE account=?1 AND item=?2 AND revision=?3 AND name=?4)")?
                .query_map(params![lease.account,lease.item,lease.revision,lease.name],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
            if rows.len()!=1 {return Ok(None);}
            serde_json::from_str::<Value>(&rows[0]).map_err(|_|rusqlite::Error::InvalidQuery)?;
            Ok(Chosen::read(&rows[0]))
        }).await
    }
    pub async fn saved(&self, account: &str, hash: &str) -> Result<Option<Chosen>, String> {
        let (account, hash) = (account.to_owned(), hash.to_ascii_lowercase());
        self.run(move |c| {
            let rows: Vec<String> = c
                .prepare("SELECT identity FROM saves WHERE account=?1 AND lower(hash)=?2")?
                .query_map(params![account, hash], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            if rows.len() != 1 {
                return Ok(None);
            }
            Ok(Chosen::read(&rows[0]))
        })
        .await
    }
}

pub(crate) enum Known {
    Chosen(Chosen),
    Pinned(String),
}
impl Known {
    fn key(&self) -> Option<String> {
        match self {
            Known::Chosen(chosen) => chosen
                .identity
                .tmdb_id
                .map(|id| format!("{}/{id}", chosen.identity.media_type)),
            Known::Pinned(key) => Some(key.clone()),
        }
    }
    pub fn identity(self) -> Option<Identity> {
        match self {
            Known::Chosen(chosen) => Some(chosen.identity),
            Known::Pinned(key) => {
                let (kind, id) = key.split_once('/')?;
                Some(Identity::from_value(Some(
                    &json!({"title":"-","mediaType":kind,"tmdbId":id.parse::<u64>().ok()?}),
                )))
            }
        }
    }
}
pub(crate) fn release_key(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    let stem =
        crate::re!(r"\.(?:mkv|mp4|avi|m4v|mov|ts|m2ts|wmv|webm|mpg|mpeg|iso)$").replace(&lower, "");
    stem.chars().filter(|c| c.is_alphanumeric()).collect()
}
fn same_release(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || (a.chars().count().min(b.chars().count()) >= 24 && (a.contains(b) || b.contains(a)))
}
fn single(found: Vec<Known>) -> Option<Known> {
    let keys: HashSet<String> = found.iter().filter_map(Known::key).collect();
    if keys.len() != 1 {
        return None;
    }
    let rank = |known: &Known| match known {
        Known::Pinned(_) => 0,
        Known::Chosen(chosen) if chosen.poster.is_some() => 1,
        Known::Chosen(_) => 2,
    };
    found
        .into_iter()
        .filter(|known| known.key().is_some())
        .min_by_key(rank)
}
impl Cache {
    pub async fn known_release(
        &self,
        hash: Option<String>,
        name: &str,
    ) -> Result<Option<Known>, String> {
        let (hash, key) = (
            hash.map(|hash| hash.to_ascii_lowercase()),
            release_key(name),
        );
        self.run(move |c|{
            if let Some(hash)=&hash {
                let rows:Vec<String>=c.prepare("SELECT identity FROM saves WHERE lower(hash)=?1")?.query_map([hash],|r|r.get(0))?.collect::<rusqlite::Result<_>>()?;
                if let Some(found)=single(rows.iter().filter_map(|raw|Chosen::read(raw)).map(Known::Chosen).collect()) { return Ok(Some(found)); }
            }
            if key.chars().count()<6 { return Ok(None); }
            let mut found=Vec::new();
            let saves:Vec<(String,String)>=c.prepare("SELECT name,identity FROM saves")?.query_map([],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            for (other,raw) in saves {
                if same_release(&release_key(&other),&key) { if let Some(chosen)=Chosen::read(&raw) { found.push(Known::Chosen(chosen)); } }
            }
            let items:Vec<(String,Option<String>,Option<String>)>=c.prepare("SELECT i.name,s.identity,i.poster FROM items i LEFT JOIN selections s ON s.account=i.account AND s.item=i.item AND s.revision=i.revision")?
                .query_map([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
            for (other,raw,poster) in items {
                if !same_release(&release_key(&other),&key) { continue; }
                if let Some(chosen)=raw.as_deref().and_then(Chosen::read) { found.push(Known::Chosen(chosen)); }
                else if let Some(poster)=poster.filter(|poster|crate::re!(r"^(?:movie|tv)/[1-9][0-9]{0,9}$").is_match(poster)) { found.push(Known::Pinned(poster)); }
            }
            Ok(single(found))
        }).await
    }
    pub async fn pinned(&self, key: &str) -> Result<Option<Value>, String> {
        Ok(self
            .artwork(key)
            .await?
            .map(|art| answer(art.metadata, key)))
    }
    pub async fn named(&self, name: &str) -> Result<Option<Value>, String> {
        let key = release_key(name);
        if key.is_empty() {
            return Ok(None);
        }
        let poster: Option<String> = self
            .run(move |c| {
                c.query_row("SELECT poster FROM named WHERE name=?1", [key], |r| {
                    r.get(0)
                })
                .optional()
            })
            .await?;
        match poster {
            Some(poster) => self.pinned(&poster).await,
            None => Ok(None),
        }
    }
    pub async fn keep_named(&self, name: &str, art: Artwork) -> Result<Option<Value>, String> {
        let Some(key) = artwork_key(&art.metadata) else {
            return Ok(None);
        };
        if art.bytes.is_empty()
            || art.bytes.len() > MAX_IMAGE
            || !valid_mime(&art.mime)
            || !valid_path(&art.metadata)
        {
            return Ok(None);
        }
        let name = release_key(name);
        if name.is_empty() {
            return Ok(None);
        }
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        self.run(move |c|{
            let tx=c.transaction()?;
            tx.execute("INSERT INTO posters VALUES(?1,?2,?3,?4,?5) ON CONFLICT(key) DO NOTHING",params![key,art.metadata.to_string(),art.bytes.as_ref(),art.mime,hex::encode(Sha256::digest(&art.bytes))])?;
            let stored:String=tx.query_row("SELECT metadata FROM posters WHERE key=?1",[&key],|r|r.get(0))?;
            tx.execute("INSERT INTO named VALUES(?1,?2,?3) ON CONFLICT(name) DO UPDATE SET poster=excluded.poster,at=excluded.at",params![name,key,at])?;
            tx.execute("DELETE FROM named WHERE name NOT IN (SELECT name FROM named ORDER BY at DESC LIMIT 2000)",[])?;
            prune(&tx)?; tx.commit()?;
            Ok(Some(answer(serde_json::from_str(&stored).map_err(|_|rusqlite::Error::InvalidQuery)?,&key)))
        }).await
    }
    pub async fn known_title(
        &self,
        titles: Vec<String>,
        years: Vec<String>,
    ) -> Result<Option<Known>, String> {
        let titles: HashSet<String> = titles
            .iter()
            .map(|title| release_key(title))
            .filter(|title| !title.is_empty())
            .collect();
        if titles.is_empty() {
            return Ok(None);
        }
        self.run(move |c| {
            let fits = |value: &Value| {
                let title = value["title"].as_str().map(release_key).unwrap_or_default();
                let year = match &value["year"] {
                    Value::Number(n) => n.to_string(),
                    Value::String(s) => s.clone(),
                    _ => String::new(),
                };
                titles.contains(&title) && (years.is_empty() || years.contains(&year))
            };
            let mut found = Vec::new();
            let mut identities: Vec<String> = c
                .prepare("SELECT identity FROM saves")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            identities.extend(
                c.prepare("SELECT identity FROM selections")?
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            );
            for raw in identities {
                let Ok(value) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                if fits(&value) {
                    if let Some(chosen) = Chosen::read(&raw) {
                        found.push(Known::Chosen(chosen));
                    }
                }
            }
            let pinned: Vec<(String, String)> = c
                .prepare("SELECT key,metadata FROM posters")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (key, raw) in pinned {
                let Ok(value) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                if fits(&value) && artwork_key(&value).as_deref() == Some(key.as_str()) {
                    found.push(Known::Pinned(key));
                }
            }
            Ok(single(found))
        })
        .await
    }
}

pub(crate) async fn remember(
    cloud: &Arc<super::super::cloud::Cloud>,
    ctx: &super::super::cloud::Ctx,
    id: &str,
    hash: &str,
    parent: &str,
    name: &str,
    before: Vec<String>,
    identity: Option<&Value>,
) {
    let Some(engine) = cloud.engine.upgrade() else {
        return;
    };
    let Ok(auth) = cloud.read_latest(ctx).await else {
        return;
    };
    let Ok(owner) = super::super::subtitles::account(&auth) else {
        return;
    };
    if cache(&engine)
        .remember(&owner, id, hash, parent, name, before, identity)
        .await
        .is_err()
    {
        crate::log::log("[Cloud posters] The saved search identity could not be retained locally.");
    }
}

pub(crate) async fn save_identity(
    engine: &crate::engine::Shared,
    body: &Value,
    release: &str,
) -> Option<Value> {
    let given = body
        .get("searchIdentity")
        .or_else(|| body.get("subtitleIdentity"))
        .filter(|value| value.is_object());
    let identity = Identity::from_value(given);
    if identity.tmdb_id.is_some() && !identity.title.is_empty() {
        let mut value = serde_json::to_value(&identity).ok()?;
        if let Some(poster) = poster_path(given) {
            value["posterPath"] = json!(poster);
        }
        return Some(value);
    }

    let Some(typed) = body
        .get("searchQuery")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|query| !query.is_empty())
    else {
        return given.cloned();
    };

    let settle = async {
        for (title, year) in typed_titles(typed, release) {
            let found = crate::engine::search::tmdb::resolve_title_identity(
                engine,
                &format!("{title} ({year})"),
                &Value::Null,
            )
            .await;
            let year = found["year"]
                .as_str()
                .and_then(|year| year.parse::<u32>().ok());
            let identity = Identity::from_value(Some(
                &json!({"title":found["title"],"year":year,"mediaType":found["mediaType"],"tmdbId":found["id"]}),
            ));
            if identity.tmdb_id.is_some() && !identity.title.is_empty() {
                return serde_json::to_value(&identity).ok();
            }
        }
        None
    };
    match tokio::time::timeout(std::time::Duration::from_secs(8), settle).await {
        Ok(Some(found)) => Some(found),
        _ => given.cloned(),
    }
}
pub(crate) fn typed_titles(typed: &str, release: &str) -> Vec<(String, String)> {
    let typed: String = typed
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    let typed = typed.trim();
    let mut out = Vec::new();
    if let Some(found) = crate::re!(r"^(.*?\S)\s*\(?((?:19|20)[0-9]{2})\)?$").captures(typed) {
        out.push((found[1].trim().to_owned(), found[2].to_owned()));
    }
    if typed.is_empty() {
        return out;
    }
    let years = release
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| {
            part.len() == 4
                && part
                    .parse::<u32>()
                    .is_ok_and(|year| (1900..=2099).contains(&year))
        });
    for year in years {
        let whole = (typed.to_owned(), year.to_owned());
        if !out.contains(&whole) {
            out.push(whole);
        }
        if out.len() >= 3 {
            break;
        }
    }
    out
}
