use super::*;
use crate::engine::subtitles::Identity;
use serde_json::json;

// The expression indexes use exactly the same Unicode normalization as the
// matcher. Unowned legacy filename hints are never consulted by a new account.
pub(super) fn prepare(c: &Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags as Flags;
    let flags = Flags::SQLITE_UTF8 | Flags::SQLITE_DETERMINISTIC | Flags::SQLITE_INNOCUOUS;
    c.create_scalar_function("release_key", 1, flags, |args| {
        Ok(release_key(&args.get::<String>(0)?))
    })?;
    c.create_scalar_function("title_key", 1, flags, |args| {
        let value = serde_json::from_str::<Value>(&args.get::<String>(0)?).unwrap_or_default();
        Ok(release_key(value["title"].as_str().unwrap_or_default()))
    })?;
    let tx = c.unchecked_transaction()?;
    let has_age: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('saves') WHERE name='recorded_at')",
        [],
        |r| r.get(0),
    )?;
    if !has_age {
        tx.execute_batch(
            "ALTER TABLE saves ADD COLUMN recorded_at INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE saves ADD COLUMN settled_at INTEGER;
            UPDATE saves SET recorded_at=unixepoch();",
        )?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS saves_hash ON saves(account,lower(hash));
        CREATE INDEX IF NOT EXISTS saves_release ON saves(account,release_key(name));
        CREATE INDEX IF NOT EXISTS items_release ON items(account,release_key(name));
        CREATE INDEX IF NOT EXISTS saves_title ON saves(account,title_key(identity));
        CREATE INDEX IF NOT EXISTS selected_title ON selections(account,title_key(identity));
        CREATE INDEX IF NOT EXISTS posters_title ON posters(title_key(metadata));
        CREATE INDEX IF NOT EXISTS saves_age ON saves(account,settled_at,recorded_at);",
    )?;
    tx.commit()
}

/// One acknowledged save, attached to the provider account that submitted it.
pub(crate) struct SavedRelease<'a> {
    pub id: &'a str,
    pub hash: &'a str,
    pub parent: &'a str,
    pub name: &'a str,
    pub before_ids: Vec<String>,
    pub identity: Option<&'a Value>,
}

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
fn prune_hints(tx: &Connection, owner: &str) -> rusqlite::Result<()> {
    tx.execute("DELETE FROM saves WHERE account=?1 AND settled_at IS NOT NULL AND
        (settled_at < unixepoch()-90*86400 OR rowid IN
        (SELECT rowid FROM saves WHERE account=?1 AND settled_at IS NOT NULL ORDER BY settled_at DESC,recorded_at DESC,rowid DESC LIMIT -1 OFFSET 4096))",[owner])?;
    Ok(())
}

impl Cache {
    // Called only for a complete task snapshot. Missing jobs get a grace
    // period. The receipt for a still-running job never expires by age.
    pub async fn reconcile_saves(
        &self,
        owner: &str,
        tasks: HashMap<String, bool>,
        observed: i64,
    ) -> Result<(), String> {
        let owner = owner.to_owned();
        self.run(move|c| {
            let tx=c.transaction()?;
            {
                let mut select=tx.prepare("SELECT rowid,lower(hash),recorded_at,settled_at FROM saves WHERE account=?1 AND recorded_at<?2")?;
            let changes = select.query_map(params![owner,observed], |r| Ok((
                r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,Option<i64>>(3)?
            )))?.filter_map(|row| {
                let (id,hash,at,prior)=match row {Ok(v)=>v,Err(e)=>return Some(Err(e))};
                let settled=tasks.get(&hash).copied().unwrap_or_else(||prior.is_some() || observed.saturating_sub(at)>30*86400);
                (settled!=prior.is_some()).then_some(Ok((id,settled.then_some(observed))))
            }).collect::<rusqlite::Result<Vec<_>>>()?;
            // The age index may also be used by the SELECT. Finish reading it
            // before moving rows between the active and settled sets.
            let mut update=tx.prepare("UPDATE saves SET settled_at=?1 WHERE rowid=?2")?;
            for (id,at) in changes { update.execute(params![at,id])?; }
        }
        prune_hints(&tx,&owner)?;
            tx.commit()
        }).await
    }

    pub(crate) async fn remember(
        &self,
        account: &str,
        receipt: SavedRelease<'_>,
    ) -> Result<(), String> {
        let SavedRelease {
            id,
            hash,
            parent,
            name,
            before_ids,
            identity,
        } = receipt;
        if account.is_empty() || id.is_empty() {
            return Err("Missing poster owner or receipt.".into());
        }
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
            hash.to_ascii_lowercase(),
            parent.to_owned(),
            name.to_owned(),
        );
        self.run(move |c| {
            let tx = c.transaction()?;
            // Replace the same job before considering eviction. The cache
            // budget only applies to settled hints, never to an active job.
            if !hash.is_empty() {
                tx.execute(
                    "DELETE FROM saves WHERE account=?1 AND lower(hash)=?2",
                    params![account, hash],
                )?;
            }
            tx.execute(
                "INSERT INTO saves(id,account,hash,parent,name,before_ids,identity,recorded_at) VALUES(?1,?2,?3,?4,?5,?6,?7,unixepoch()) ON CONFLICT(account,id) DO UPDATE SET hash=excluded.hash,parent=excluded.parent,name=excluded.name,before_ids=excluded.before_ids,identity=excluded.identity,recorded_at=excluded.recorded_at,settled_at=NULL",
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
            tx.execute("DELETE FROM named WHERE name=?1",[format!("{account}:{}", release_key(&name))])?;
            prune_hints(&tx,&account)?;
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
        owner: &str,
        hash: Option<String>,
        name: &str,
    ) -> Result<Option<Known>, String> {
        let owner = owner.to_owned();
        let key = release_key(name);
        self.run(move|c|{
            let mut found=Vec::new();
            if let Some(hash)=hash.filter(|h|!h.is_empty()){
                let mut stmt=c.prepare_cached("SELECT identity FROM saves WHERE account=?1 AND lower(hash)=?2")?;
                for raw in stmt.query_map(params![owner,hash.to_ascii_lowercase()],|r|r.get::<_,String>(0))? {
                    if let Some(chosen)=Chosen::read(&raw?){found.push(Known::Chosen(chosen));}
                }
                if !found.is_empty(){return Ok(single(found));}
            }
            if key.chars().count()<6 {return Ok(None);}
            // Only release names of 24+ characters qualify for containment.
            // Keep all plausible candidates so conflicting titles stay ambiguous.
            for fuzzy in [false,true] {
                if fuzzy && key.chars().count()<24 {break;}
                for (table,column,projection) in [
                    ("saves s","s.name","s.identity,NULL"),
                    ("items s LEFT JOIN selections a ON a.account=s.account AND a.item=s.item AND a.revision=s.revision",
                     "s.name","a.identity,s.poster")
                ] {
                    let test=if fuzzy {
                        format!("length(release_key({column}))>=24 AND release_key({column})!=?2 AND
                         (instr(release_key({column}),?2)>0 OR instr(?2,release_key({column}))>0)")
                    } else {format!("release_key({column})=?2")};
                    let sql=format!("SELECT {projection} FROM {table} WHERE s.account=?1 AND {test}");
                    let mut stmt=c.prepare_cached(&sql)?;
                    let mut rows=stmt.query(params![owner,key])?;
                    while let Some(row)=rows.next()? {
                        if let Some(chosen)=row.get::<_,Option<String>>(0)?.as_deref().and_then(Chosen::read){
                            found.push(Known::Chosen(chosen));
                        } else if let Some(poster)=row.get::<_,Option<String>>(1)?.filter(|s|crate::re!(r"^(?:movie|tv)/[1-9][0-9]{0,9}$").is_match(s)) {
                            found.push(Known::Pinned(poster));
                        }
                    }
                }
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
    pub async fn named(&self, owner: &str, name: &str) -> Result<Option<Value>, String> {
        let key = release_key(name);
        if key.is_empty() {
            return Ok(None);
        }
        let key = format!("{owner}:{key}");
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
    pub async fn keep_named(
        &self,
        owner: &str,
        name: &str,
        art: Artwork,
    ) -> Result<Option<Value>, String> {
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
        let name = format!("{owner}:{name}");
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
        owner: &str,
        titles: Vec<String>,
        years: Vec<String>,
    ) -> Result<Option<Known>, String> {
        let owner = owner.to_owned();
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
            let mut identities=c.prepare_cached("SELECT identity FROM saves WHERE account=?1 AND title_key(identity)=?2
                UNION ALL SELECT identity FROM selections WHERE account=?1 AND title_key(identity)=?2")?;
            let mut posters=c.prepare_cached("SELECT key,metadata FROM posters p WHERE title_key(metadata)=?2 AND
                (EXISTS (SELECT 1 FROM items i WHERE i.account=?1 AND i.poster=p.key) OR
                 EXISTS (SELECT 1 FROM named n WHERE n.poster=p.key AND substr(n.name,1,length(?1)+1)=?1||':'))")?;
            for title in &titles {
                for raw in identities.query_map(params![owner,title],|r|r.get::<_,String>(0))? {
                    let raw=raw?;
                    if serde_json::from_str::<Value>(&raw).is_ok_and(|v| fits(&v)){
                        if let Some(chosen)=Chosen::read(&raw) {found.push(Known::Chosen(chosen));}
                    }
                }
                let mut rows=posters.query(params![owner,title])?;
                while let Some(row)=rows.next()? {
                    let key:String=row.get(0)?;
                    let raw:String=row.get(1)?;
                    if let Ok(value)=serde_json::from_str::<Value>(&raw) {
                        if fits(&value) && artwork_key(&value).as_deref()==Some(key.as_str()) {found.push(Known::Pinned(key));}
                    }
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
    receipt: SavedRelease<'_>,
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
    if cache(&engine).remember(&owner, receipt).await.is_err() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fixture;

    #[tokio::test]
    async fn full_cache_accepts_replacements_and_preserves_running_and_private_receipts() {
        let engine = fixture::engine().await;
        let cache = cache(&engine);
        cache.run(|c| c.execute_batch("WITH RECURSIVE n(i) AS(VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<4096)
            INSERT INTO saves (account,id,name,hash,parent,before_ids,identity,recorded_at,settled_at)
            SELECT 'a','key'||i,'name',printf('%040x',i),'p','[]','{}',unixepoch()-4000,unixepoch()-3000 FROM n")).await.unwrap();
        let hash = format!("{:040x}", 17);
        let name = "An.Example.2000.1080p.BluRay.mkv";
        let identity =
            |id: u64| json!({"tmdbId":id,"title":"An Example","mediaType":"movie","year":2000});
        cache
            .remember(
                "a",
                SavedRelease {
                    id: "replacement",
                    hash: &hash,
                    parent: "p",
                    name,
                    before_ids: vec![],
                    identity: Some(&identity(123)),
                },
            )
            .await
            .unwrap();
        assert_eq!(cache.pending("a").await.unwrap().len(), 4096);
        assert!(cache
            .known_release("b", Some(hash.clone()), name)
            .await
            .unwrap()
            .is_none());
        assert!(cache
            .known_title("b", vec!["An Example".into()], vec![])
            .await
            .unwrap()
            .is_none());
        cache
            .remember(
                "b",
                SavedRelease {
                    id: "other",
                    hash: &hash,
                    parent: "p",
                    name,
                    before_ids: vec![],
                    identity: Some(&identity(456)),
                },
            )
            .await
            .unwrap();
        for (owner, key) in [("a", "movie/123"), ("b", "movie/456")] {
            assert_eq!(
                cache
                    .known_release(owner, None, name)
                    .await
                    .unwrap()
                    .unwrap()
                    .key()
                    .as_deref(),
                Some(key)
            );
            assert_eq!(
                cache
                    .known_title(owner, vec!["An Example".into()], vec!["2000".into()])
                    .await
                    .unwrap()
                    .unwrap()
                    .key()
                    .as_deref(),
                Some(key)
            );
        }
        let at = chrono::Utc::now().timestamp() + 2;
        for i in 7000..7003 {
            let id = format!("gy-{i}");
            cache
                .remember(
                    "a",
                    SavedRelease {
                        id: &id,
                        hash: &format!("{i:040x}"),
                        parent: "p",
                        name,
                        before_ids: vec![],
                        identity: Some(&identity(i)),
                    },
                )
                .await
                .unwrap();
        }
        assert!(
            cache
                .known_release("a", None, name)
                .await
                .unwrap()
                .is_none(),
            "ambiguous filenames must not pick either title"
        );
        assert_eq!(
            cache
                .known_release("a", Some(hash.clone()), name)
                .await
                .unwrap()
                .unwrap()
                .key()
                .as_deref(),
            Some("movie/123")
        );
        let states = HashMap::from([
            (hash.clone(), false),
            (format!("{:040x}", 7000), true),
            (format!("{:040x}", 7001), true),
        ]);
        cache
            .reconcile_saves("a", states.clone(), at)
            .await
            .unwrap();
        assert_eq!(cache.pending("a").await.unwrap().len(), 4096 + 2);
        cache
            .reconcile_saves("a", states, at + 32 * 86400)
            .await
            .unwrap();
        assert_eq!(cache.pending("a").await.unwrap().len(), 4096 + 1);
        assert!(cache.saved("a", &hash).await.unwrap().is_some());
        let ticket = cache.begin("a").await.unwrap();
        assert!(cache
            .reconcile(
                "a",
                ticket,
                vec![json!({"id":"file","parentCid":"p","name":name})],
                vec![("downloads".into(), Some("p".into()))]
            )
            .await
            .unwrap());
        cache
            .bind("a", ticket, "replacement", "file", name, "p")
            .await
            .unwrap();
        let lease = cache.lease("a", "file", name).await.unwrap().unwrap();
        assert_eq!(
            cache
                .chosen(&lease)
                .await
                .unwrap()
                .unwrap()
                .identity
                .tmdb_id,
            Some(123)
        );
        assert!(cache.saved("a", &hash).await.unwrap().is_none());
        assert!(cache.saved("b", &hash).await.unwrap().is_some());
        drop(cache);
        fixture::close(engine).await;
    }
}
